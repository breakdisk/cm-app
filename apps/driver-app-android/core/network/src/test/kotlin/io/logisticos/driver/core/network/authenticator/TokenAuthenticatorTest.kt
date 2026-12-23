package io.logisticos.driver.core.network.authenticator

import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.auth.StoredSession
import io.logisticos.driver.core.network.service.IdentityApiService
import io.mockk.coEvery
import io.mockk.mockk
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import java.io.IOException

class TokenAuthenticatorTest {

    private val held = StoredSession(jwt = "old.jwt", refresh = "old.refresh")
    private val sessionManager = SessionManager(held.storage)
    private val identity: IdentityApiService = mockk()
    private val authenticator = TokenAuthenticator(sessionManager) { identity }

    private val refused: Response = Response.Builder()
        .request(
            Request.Builder().url("http://localhost/v1/tasks")
                .header("Authorization", "Bearer old.jwt").build()
        )
        .protocol(Protocol.HTTP_1_1)
        .code(401)
        .message("Unauthorized")
        .build()

    @Test
    fun `a refresh that fails ends the session`() {
        coEvery { identity.refreshToken(any()) } throws IOException("refused")

        assertNull(authenticator.authenticate(null, refused))

        assertNull(held.refresh)
        assertFalse(sessionManager.isLoggedIn())
    }

    @Test
    fun `a late failure leaves the session signed in since alone`() {
        coEvery { identity.refreshToken(any()) } coAnswers {
            // Signed out and in again while the request was out.
            sessionManager.clearSession()
            sessionManager.saveTokens(jwt = "new.jwt", refreshToken = "new.refresh")
            throw IOException("refused")
        }

        assertNull(authenticator.authenticate(null, refused))

        assertEquals("new.refresh", held.refresh)
        assertEquals("new.jwt", sessionManager.getJwt())
    }
}
