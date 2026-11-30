package io.logisticos.driver.feature.route.ui

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test

class RouteSwipeLabelTest {
    @Test
    fun `fresh route offers to start`() {
        assertEquals("SWIPE TO START THE ROUTE", routeSwipeLabel(started = false))
    }

    @Test
    fun `a started route offers the next stop`() {
        assertEquals("SWIPE TO THE NEXT STOP", routeSwipeLabel(started = true))
    }
}
