package net.cargomarket.omnideliv.courier.ui

import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import net.cargomarket.omnideliv.courier.data.ClaimedDto
import net.cargomarket.omnideliv.courier.data.CourierApi
import net.cargomarket.omnideliv.courier.data.DismissedJobs
import net.cargomarket.omnideliv.courier.data.DropoffDto
import net.cargomarket.omnideliv.courier.data.ManifestDto
import net.cargomarket.omnideliv.courier.data.MyOffersDto
import net.cargomarket.omnideliv.courier.data.OutboundRepository
import net.cargomarket.omnideliv.courier.data.ProofEncoder
import net.cargomarket.omnideliv.courier.data.StopDto
import net.cargomarket.omnideliv.courier.data.location.CourierLocationSource
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import retrofit2.Response
import java.io.IOException

/**
 * A job that ended under the courier says so and offers nothing to tap, and
 * nothing short of the server saying so may look like that.
 *
 * `start()` is never called: its poll loop is unbounded.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class CalledOffTest {

    private val dispatcher = StandardTestDispatcher()
    private val api = mockk<CourierApi>()
    private val outbound = mockk<OutboundRepository>()
    private val dismissed = DismissedJobs()

    @BeforeEach fun setUp() {
        Dispatchers.setMain(dispatcher)
        every { outbound.pendingCount } returns flowOf(0)
    }

    @AfterEach fun tearDown() = Dispatchers.resetMain()

    private fun manifest(status: String, pickedUp: Boolean = false) = Response.success(
        ManifestDto(
            orderId = "order-1", status = status, codAmountCents = 0, tripCents = 3_500, tipCents = 0,
            stops = listOf(
                StopDto("vendor-1", 1, "Kuya's", "12 Mabini St", 14.6, 120.9, "food", 10, pickedUp, emptyList()),
            ),
            dropoff = DropoffDto("order-1", 14.61, 120.99),
        ),
    )

    private fun notFound() = Response.error<ManifestDto>(404, "".toResponseBody())

    private fun mine(assignmentId: String?) = Response.success(
        MyOffersDto(emptyList(), assignmentId?.let { ClaimedDto(it, "order-1", "omnideliv") }),
    )

    private fun vm() = ManifestViewModel(
        api, outbound, mockk<ProofEncoder>(), mockk<CourierLocationSource>(), dismissed,
    )

    private suspend fun TestScope.poll(vm: ManifestViewModel): ManifestUiState {
        vm.refresh("order-1", "assignment-1")
        val job = backgroundScope.launch { vm.state.collect {} }
        runCurrent()
        return vm.state.first().also { job.cancel() }
    }

    @Test
    fun `a cancelled or failed order is called off`() = runTest(dispatcher) {
        listOf("cancelled", "failed").forEach { status ->
            coEvery { api.manifest("order-1") } returns manifest(status)

            val state = poll(vm())

            assertTrue(state.calledOff, status)
            assertFalse(state.collectedGoods)
        }
    }

    @Test
    fun `a called-off courier who collected a stop is told about the goods`() = runTest(dispatcher) {
        val vm = vm()
        coEvery { api.manifest("order-1") } returns manifest("collecting", pickedUp = true)
        assertFalse(poll(vm).calledOff)
        coEvery { api.manifest("order-1") } returns manifest("cancelled")

        assertTrue(poll(vm).collectedGoods)
    }

    @Test
    fun `nothing is recorded once the job is called off`() = runTest(dispatcher) {
        val vm = vm()
        coEvery { api.manifest("order-1") } returns manifest("cancelled")
        poll(vm)

        vm.advance("assignment-1")
        vm.arrived("assignment-1")
        runCurrent()

        coVerify(exactly = 0) { outbound.record(any(), any(), any(), any(), any()) }
    }

    @Test
    fun `a lost connection or a server fault is not a called-off job`() = runTest(dispatcher) {
        val vm = vm()
        coEvery { api.manifest("order-1") } returns manifest("collecting")
        poll(vm)

        coEvery { api.manifest("order-1") } throws IOException("no signal")
        assertFalse(poll(vm).calledOff)
        coEvery { api.manifest("order-1") } returns Response.error(503, "".toResponseBody())
        assertFalse(poll(vm).calledOff)
    }

    @Test
    fun `a job the server no longer gives this courier is called off`() = runTest(dispatcher) {
        val vm = vm()
        coEvery { api.manifest("order-1") } returns manifest("collecting")
        poll(vm)
        coEvery { api.manifest("order-1") } returns notFound()
        coEvery { api.myOffers() } returns mine(null)

        assertTrue(poll(vm).calledOff)
    }

    @Test
    fun `a 404 the job list does not confirm is not a called-off job`() = runTest(dispatcher) {
        val vm = vm()
        coEvery { api.manifest("order-1") } returns manifest("collecting")
        poll(vm)
        coEvery { api.manifest("order-1") } returns notFound()

        coEvery { api.myOffers() } returns mine("assignment-1")
        assertFalse(poll(vm).calledOff)
        coEvery { api.myOffers() } throws IOException("no signal")
        assertFalse(poll(vm).calledOff)
    }

    /** Right after a claim the order does not know its courier yet. */
    @Test
    fun `a 404 before the manifest ever loaded is not a called-off job`() = runTest(dispatcher) {
        coEvery { api.manifest("order-1") } returns notFound()
        coEvery { api.myOffers() } returns mine(null)

        assertFalse(poll(vm()).calledOff)
    }

    @Test
    fun `leaving a called-off job remembers it`() = runTest(dispatcher) {
        vm().dismiss("assignment-1")

        assertTrue("assignment-1" in dismissed)
    }
}
