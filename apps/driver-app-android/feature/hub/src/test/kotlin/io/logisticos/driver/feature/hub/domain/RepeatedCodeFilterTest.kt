package io.logisticos.driver.feature.hub.domain

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

class RepeatedCodeFilterTest {
    private val filter = RepeatedCodeFilter(goneAfterMillis = 1_500)

    @Test
    fun `a label held in view counts once, however long it is held`() {
        val counted = (0L..10_000L step 100).count { filter.isNew("CM-CAR-S0000019F", it) }
        assertEquals(1, counted)
    }

    @Test
    fun `another label counts at once`() {
        assertTrue(filter.isNew("CM-CAR-S0000019F", 0))
        assertTrue(filter.isNew("CM-CAR-S0000020A", 100))
    }

    @Test
    fun `the same label counts again after it left the view`() {
        assertTrue(filter.isNew("CM-CAR-S0000019F", 0))
        assertFalse(filter.isNew("CM-CAR-S0000019F", 1_500))
        assertTrue(filter.isNew("CM-CAR-S0000019F", 3_100))
    }
}
