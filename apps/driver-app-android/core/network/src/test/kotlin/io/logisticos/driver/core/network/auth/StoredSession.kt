package io.logisticos.driver.core.network.auth

import io.mockk.every
import io.mockk.mockk

/** A [TokenStorage] that remembers the two tokens. */
class StoredSession(var jwt: String? = null, var refresh: String? = null) {

    /** Runs on the next read of the refresh token, after its value is taken. */
    var onRefreshRead: (() -> Unit)? = null

    val storage: TokenStorage = mockk(relaxed = true) {
        every { getJwt() } answers { jwt }
        every { getRefreshToken() } answers {
            val held = refresh
            onRefreshRead?.also { onRefreshRead = null }?.invoke()
            held
        }
        every { saveJwt(any()) } answers { jwt = firstArg() }
        every { saveRefreshToken(any()) } answers { refresh = firstArg() }
        every { clearAll() } answers { jwt = null; refresh = null }
    }
}
