package io.logisticos.driver.core.network.auth

import io.logisticos.driver.core.network.model.RefreshRequest
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import okhttp3.Authenticator
import okhttp3.Dispatcher
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.util.concurrent.TimeUnit
import javax.inject.Inject
import javax.inject.Named
import javax.inject.Singleton

/**
 * Tells identity to end a sign-in the driver has just left (`POST /v1/auth/logout`).
 *
 * Best effort and never waited for: the phone is signed out already, and an
 * offline driver, or a server without the route yet, changes nothing.
 *
 * Its client keeps the shared one's certificate pins and drops the rest:
 *  - no authenticator, so a 401 can neither refresh nor clear a session;
 *  - no interceptors, so the refresh token in the body is never logged;
 *  - its own dispatcher, so a `cancelAll()` on the shared one does not cancel it.
 *
 * Runs in the application scope because the screen that asked is going away.
 */
@Singleton
class ServerSignOut @Inject constructor(
    okHttpClient: OkHttpClient,
    @Named("base_url") private val baseUrl: String,
    @Named("application_scope") private val scope: CoroutineScope,
) {
    private val client: OkHttpClient by lazy {
        okHttpClient.newBuilder()
            .apply {
                interceptors().clear()
                networkInterceptors().clear()
            }
            .authenticator(Authenticator.NONE)
            .dispatcher(Dispatcher())
            .callTimeout(TIMEOUT_SECONDS, TimeUnit.SECONDS)
            .build()
    }

    /** Returns at once. Does nothing without a token. */
    fun send(refreshToken: String?) {
        if (refreshToken.isNullOrBlank()) return
        scope.launch {
            runCatching {
                val request = Request.Builder()
                    .url(baseUrl.toHttpUrl().newBuilder().addPathSegments("v1/auth/logout").build())
                    .post(
                        Json.encodeToString(RefreshRequest(refreshToken))
                            .toRequestBody("application/json".toMediaType())
                    )
                    .build()
                client.newCall(request).execute().close()
            }
        }
    }

    private companion object {
        const val TIMEOUT_SECONDS = 5L
    }
}
