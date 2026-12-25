package io.logisticos.driver.core.network.auth

import java.util.Base64
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test

class SessionCurrencyTest {
    private fun jwt(payload: String) =
        "h." + Base64.getUrlEncoder().withoutPadding().encodeToString(payload.toByteArray()) + ".s"

    @Test
    fun `the currency claim is read`() {
        assertEquals("AED", currencyOf(jwt("""{"sub":"d","currency":"AED"}""")))
    }

    @Test
    fun `no claim, a null claim or a broken token is no currency`() {
        assertNull(currencyOf(jwt("""{"sub":"d"}""")))
        assertNull(currencyOf(jwt("""{"currency":null}""")))
        assertNull(currencyOf("not-a-token"))
        assertNull(currencyOf(null))
    }
}
