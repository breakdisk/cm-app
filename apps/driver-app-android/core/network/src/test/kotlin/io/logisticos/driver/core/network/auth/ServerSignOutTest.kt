package io.logisticos.driver.core.network.auth

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import okhttp3.Authenticator
import okhttp3.Interceptor
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import java.util.concurrent.atomic.AtomicInteger

class ServerSignOutTest {

    private val server = MockWebServer()
    private val authenticatorCalls = AtomicInteger()

    /** Stands in for the app's client: adds a header and answers a 401. */
    private val sharedClient = OkHttpClient.Builder()
        .addInterceptor(Interceptor { chain ->
            chain.proceed(chain.request().newBuilder().addHeader("Authorization", "Bearer jwt").build())
        })
        .authenticator(Authenticator { _, _ -> authenticatorCalls.incrementAndGet(); null })
        .build()

    /** Unconfined runs the send on the calling thread, so it has finished on return. */
    private fun subject(baseUrl: String = server.url("/").toString()) =
        ServerSignOut(sharedClient, baseUrl, CoroutineScope(Dispatchers.Unconfined))

    @BeforeEach fun setUp() { server.start() }
    @AfterEach fun tearDown() { server.shutdown() }

    @Test
    fun `posts the refresh token to the logout route with no Authorization`() {
        server.enqueue(MockResponse().setResponseCode(204))

        subject().send("refresh-1")

        val request = server.takeRequest()
        assertEquals("POST", request.method)
        assertEquals("/v1/auth/logout", request.path)
        assertEquals("""{"refresh_token":"refresh-1"}""", request.body.readUtf8())
        assertNull(request.getHeader("Authorization"))
    }

    @Test
    fun `a 401 or a missing route is left alone`() {
        server.enqueue(MockResponse().setResponseCode(401))
        server.enqueue(MockResponse().setResponseCode(404))
        val signOut = subject()

        signOut.send("refresh-1")
        signOut.send("refresh-2")

        assertEquals(2, server.requestCount)
        assertEquals(0, authenticatorCalls.get())
    }

    @Test
    fun `sends nothing without a token`() {
        val signOut = subject()

        signOut.send(null)
        signOut.send("")

        assertEquals(0, server.requestCount)
    }

    @Test
    fun `an unreachable server is not an error`() {
        // Nothing listens on port 1.
        subject("http://127.0.0.1:1/").send("refresh-1")
    }
}
