package net.cargomarket.omnideliv.courier.ui

import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import io.mockk.slot
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import net.cargomarket.omnideliv.courier.data.CourierApi
import net.cargomarket.omnideliv.courier.data.DismissedJobs
import net.cargomarket.omnideliv.courier.data.OutboundRepository
import net.cargomarket.omnideliv.courier.data.ProofEncoder
import net.cargomarket.omnideliv.courier.data.location.CourierLocationSource
import net.cargomarket.omnideliv.courier.domain.ExceptionDraft
import net.cargomarket.omnideliv.courier.domain.ExceptionReason
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

/**
 * "Report an issue" must carry the courier's position, and must stamp the
 * moment of the tap rather than the moment the fix arrived.
 *
 * `start()` is never called: it begins an unbounded poll loop (see
 * [ShiftViewModelTest] for why that matters under a test dispatcher).
 */
@OptIn(ExperimentalCoroutinesApi::class)
class ReportIssueFixTest {

    private val dispatcher = StandardTestDispatcher()
    private val outbound = mockk<OutboundRepository>()

    @BeforeEach fun setUp() {
        Dispatchers.setMain(dispatcher)
        every { outbound.pendingCount } returns flowOf(0)
        coEvery { outbound.drain() } returns true
    }

    @AfterEach fun tearDown() = Dispatchers.resetMain()

    private fun vm(source: CourierLocationSource) =
        ManifestViewModel(mockk<CourierApi>(), outbound, mockk<ProofEncoder>(), source, DismissedJobs())

    private val draft = ExceptionDraft.of(ExceptionReason.CUSTOMER_UNREACHABLE, "no answer", "")

    @Test
    fun `the fix is passed through to the queued report`() = runTest(dispatcher) {
        val fix = mutableListOf<Pair<Double, Double>?>()
        coEvery { outbound.recordException(any(), any(), captureNullable(fix), any(), any()) } returns 1L

        vm(object : CourierLocationSource {
            override suspend fun currentFix() = 14.5995 to 120.9842
        }).reportIssue("assignment-1", draft)
        runCurrent()

        assertEquals(14.5995 to 120.9842, fix.single())
    }

    @Test
    fun `no fix still sends the report`() = runTest(dispatcher) {
        val fix = mutableListOf<Pair<Double, Double>?>()
        coEvery { outbound.recordException(any(), any(), captureNullable(fix), any(), any()) } returns 1L

        vm(object : CourierLocationSource {
            override suspend fun currentFix(): Pair<Double, Double>? = null
        }).reportIssue("assignment-1", draft)
        runCurrent()

        assertNull(fix.single())
        coVerify(exactly = 1) { outbound.recordException(any(), any(), any(), any(), any()) }
    }

    @Test
    fun `a throwing source still sends the report`() = runTest(dispatcher) {
        coEvery { outbound.recordException(any(), any(), any(), any(), any()) } returns 1L

        vm(object : CourierLocationSource {
            override suspend fun currentFix(): Pair<Double, Double>? = error("boom")
        }).reportIssue("assignment-1", draft)
        runCurrent()

        coVerify(exactly = 1) { outbound.recordException(any(), any(), any(), any(), any()) }
    }

    @Test
    fun `the timestamp is taken before the fix is awaited`() = runTest(dispatcher) {
        val atMillis = slot<Long>()
        coEvery { outbound.recordException(any(), any(), any(), capture(atMillis), any()) } returns 1L
        var fixRequestedAt = 0L

        val before = System.currentTimeMillis()
        vm(object : CourierLocationSource {
            override suspend fun currentFix(): Pair<Double, Double>? {
                fixRequestedAt = System.currentTimeMillis()
                Thread.sleep(20) // a slow fix
                return 1.0 to 2.0
            }
        }).reportIssue("assignment-1", draft)
        runCurrent()

        assertTrue(atMillis.captured >= before)
        assertTrue(atMillis.captured <= fixRequestedAt)
    }
}
