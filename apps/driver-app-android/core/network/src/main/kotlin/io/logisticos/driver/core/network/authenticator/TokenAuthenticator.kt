package io.logisticos.driver.core.network.authenticator

import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.model.RefreshRequest
import io.logisticos.driver.core.network.service.IdentityApiService
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import okhttp3.Authenticator
import okhttp3.Request
import okhttp3.Response
import okhttp3.Route
import retrofit2.HttpException
import javax.inject.Inject
import javax.inject.Provider

class TokenAuthenticator @Inject constructor(
    private val sessionManager: SessionManager,
    // Provider<> breaks circular dependency between NetworkModule and Authenticator
    private val identityApiServiceProvider: Provider<IdentityApiService>
) : Authenticator {

    private val refreshMutex = Mutex()

    override fun authenticate(route: Route?, response: Response): Request? {
        // Only retry once — prevent infinite 401 loop
        if (response.request.header("Authorization-Retry") != null) return null
        // The refresh goes through this client too. Refreshing for its own 401
        // would wait forever on the lock the outer refresh holds.
        if (response.request.url.encodedPath.endsWith("/v1/auth/refresh")) return null

        if (sessionManager.getRefreshToken() == null) {
            sessionManager.clearSession()
            return null
        }

        return runBlocking {
            refreshMutex.withLock {
                // Re-check after acquiring the mutex: a concurrent logout may have cleared
                // the session while we were waiting for the lock. Proceeding with a null
                // refresh token would trigger another network call that would itself receive
                // a 401, re-enter authenticate(), and deadlock the OkHttp dispatcher.
                val refreshToken = sessionManager.getRefreshToken() ?: run {
                    sessionManager.clearSession()
                    return@runBlocking null
                }

                // Check if another coroutine already refreshed the token while we waited
                val currentJwt = sessionManager.getJwt()
                val requestJwt = response.request.header("Authorization")
                    ?.removePrefix("Bearer ")
                if (currentJwt != null && currentJwt != requestJwt) {
                    // Token was already rotated by a concurrent request — retry with new token
                    return@runBlocking response.request.newBuilder()
                        .header("Authorization", "Bearer $currentJwt")
                        .header("Authorization-Retry", "true")
                        .build()
                }

                try {
                    val tokenResponse = identityApiServiceProvider.get()
                        .refreshToken(RefreshRequest(refreshToken = refreshToken)).data
                    // Token rotation: save new JWT and new Refresh Token
                    val saved = sessionManager.saveRefreshedTokens(
                        spent = refreshToken,
                        jwt = tokenResponse.jwt,
                        refreshToken = tokenResponse.refreshToken
                    )
                    // Signed out while the refresh was in flight.
                    if (!saved) return@runBlocking null
                    response.request.newBuilder()
                        .header("Authorization", "Bearer ${tokenResponse.jwt}")
                        .header("Authorization-Retry", "true")
                        .build()
                } catch (e: Exception) {
                    // Only a refusal ends the session. With no signal or a broken
                    // server this request fails and a later one tries again.
                    val code = (e as? HttpException)?.code()
                    if (code == 401 || code == 403) {
                        sessionManager.clearSessionIfUnchanged(spent = refreshToken)
                    }
                    null
                }
            }
        }
    }
}
