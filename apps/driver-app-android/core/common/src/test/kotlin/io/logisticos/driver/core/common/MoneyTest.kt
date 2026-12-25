package io.logisticos.driver.core.common

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test

class MoneyTest {
    @Test
    fun `each currency is shown as its own`() {
        assertEquals("AED 1,500.05", formatMoney(150_005, "AED"))
        assertEquals("\u20b11,500.00", formatMoney(150_000, "PHP"))
        assertEquals("\u20b11,500", formatMoney(150_000, "PHP", trimWhole = true))
        assertEquals("1,500.00", formatMoney(150_000, null))
    }
}
