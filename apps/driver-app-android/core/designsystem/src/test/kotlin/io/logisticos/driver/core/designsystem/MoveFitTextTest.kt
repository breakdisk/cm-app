package io.logisticos.driver.core.designsystem

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test

class MoveFitTextTest {

    @Test
    fun `a line that fits keeps its size`() {
        assertNull(nextFitSize(16f, 11f, overflowed = false))
    }

    @Test
    fun `an overflowing line steps down one sp at a time`() {
        assertEquals(15f, nextFitSize(16f, 11f, overflowed = true))
    }

    @Test
    fun `a step never goes below the floor`() {
        assertEquals(11f, nextFitSize(11.5f, 11f, overflowed = true))
    }

    @Test
    fun `the floor is final even if it still overflows`() {
        assertNull(nextFitSize(11f, 11f, overflowed = true))
    }
}
