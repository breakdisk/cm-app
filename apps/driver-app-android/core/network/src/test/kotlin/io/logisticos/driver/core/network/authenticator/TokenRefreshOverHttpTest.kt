package io.logisticos.driver.core.network.authenticator

import com.jakewharton.retrofit2.converter.kotlinx.serialization.asConverterFactory
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.auth.StoredSession
import io.logisticos.driver.core.network.interceptor.AuthInterceptor
import io.logisticos.driver.core.network.service.IdentityApiService
import kotlinx.serialization.json.Json
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.Timeout
import retrofit2.Retrofit
import java.util.concurrent.TimeUnit

/**
 * The refresh goes through the same client as every other call, so these run the
 * real client against a server rather than a mocked identity service.
 */
@Timeout(value = 30, unit = TimeUnit.SECONDS, threadMode = Timeout.ThreadMode.SEPARATE_THREAD)
class TokenRefreshOverHttpTest {

    private val held = StoredSession(jwt = "old.jwt", refresh = "old.refresh")
    private val sessionManager = SessionManager(held.storage)
    private val server = MockWebServer()

    private val rotated = MockResponse()
        .setBody("""{"data":{"access_token":"new.jwt","refresh_token":"new.refresh"}}""")

    @Volatile private var onRefresh: MockResponse = rotated

    private lateinit var client: OkHttpClient

    @BeforeEach
    fun start() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when {
                request.path == "/v1/auth/refresh" -> onRefresh
                request.getHeader("Authorization") == "Bearer new.jwt" -> MockResponse()
                else -> MockResponse().setResponseCode(401)
            }
        }
        server.start()
        lateinit var identity: IdentityApiService
        client = OkHttpClient.Builder()
            .readTimeout(1, TimeUnit.SECONDS)
            .addInterceptor(AuthInterceptor(sessionManager))
            .authenticator(TokenAuthenticator(sessionManager) { identity })
            .build()
        identity = Retrofit.Builder()
            .baseUrl(server.url("/"))
            .client(client)
            .addConverterFactory(Json.asConverterFactory("application/json".toMediaType()))
            .build()
            .create(IdentityApiService::class.java)
    }

    @AfterEach
    fun stop() {
        client.dispatcher.executorService.shutdownNow()
        runCatching { server.shutdown() }
    }

    private fun call(): Int =
        client.newCall(Request.Builder().url(server.url("/v1/tasks")).build())
            .execute().use { it.code }

    private fun assertRefusalEndsSession(code: Int) {
        onRefresh = MockResponse().setResponseCode(code)

        assertEquals(401, call())

        assertNull(held.refresh)
        assertFalse(sessionManager.isLoggedIn())
    }

    private fun assertSessionSurvives(failure: MockResponse) {
        onRefresh = failure

        assertEquals(401, call())
        assertEquals("old.refresh", held.refresh)
        assertEquals("old.jwt", sessionManager.getJwt())

        onRefresh = rotated
        assertEquals(200, call())
        assertEquals("new.refresh", held.refresh)
    }

    @Test
    fun `a refresh answered 401 ends the session`() = assertRefusalEndsSession(401)

    @Test
    fun `a refresh answered 403 ends the session`() = assertRefusalEndsSession(403)

    @Test
    fun `a refresh that times out keeps the session`() =
        assertSessionSurvives(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))

    @Test
    fun `a refresh answered 500 keeps the session`() =
        assertSessionSurvives(MockResponse().setResponseCode(500))

    @Test
    fun `a dropped connection keeps the session`() =
        assertSessionSurvives(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AFTER_REQUEST))
}
