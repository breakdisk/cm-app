package io.logisticos.driver.core.designsystem

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

class MoveSwipeTest {

    @Test
    fun `progress clamps below zero and above one`() {
        assertEquals(0f, swipeProgress(-40f, 200f))
        assertEquals(1f, swipeProgress(260f, 200f))
        assertEquals(0.5f, swipeProgress(100f, 200f))
    }

    @Test
    fun `zero travel does not divide by zero`() {
        assertEquals(0f, swipeProgress(50f, 0f))
        assertEquals(0f, swipeProgress(50f, -10f))
    }

    @Test
    fun `exactly the threshold does not commit`() {
        assertFalse(swipeCommits(0.72f))
        assertFalse(swipeCommits(SWIPE_COMMIT_THRESHOLD))
    }

    @Test
    fun `just past the threshold commits`() {
        assertTrue(swipeCommits(0.73f))
        assertTrue(swipeCommits(1f))
    }
}
