package net.cargomarket.omnideliv.courier.ui

import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.mockk
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import net.cargomarket.omnideliv.courier.data.ClaimDto
import net.cargomarket.omnideliv.courier.data.ClaimedDto
import net.cargomarket.omnideliv.courier.data.DismissedJobs
import net.cargomarket.omnideliv.courier.data.OutboundRepository
import net.cargomarket.omnideliv.courier.domain.MilestoneKind
import java.io.IOException
import kotlinx.coroutines.test.TestScope
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import net.cargomarket.omnideliv.courier.data.CourierApi
import net.cargomarket.omnideliv.courier.data.MyOffersDto
import net.cargomarket.omnideliv.courier.data.OfferDto
import net.cargomarket.omnideliv.courier.data.SetStatusRequest
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertInstanceOf
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import retrofit2.Response

/**
 * Going on duty is a claim about the *server's* state, not the phone's.
 *
 * The app shipped with a toggle that changed a local flag and nothing else: the
 * courier read "On duty - Watching for offers" while field-ops still had them
 * `offline`, so the proximity search skipped them and no order could ever
 * arrive. A toggle that lies about this is worse than no toggle, because the
 * courier waits on it.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class ShiftViewModelTest {

    private val api = mockk<CourierApi>()
    private val dispatcher = StandardTestDispatcher()

    // Two rules, both learned the same way — the worker dies of
    // OutOfMemoryError rather than hanging or failing, and the report names no
    // test at all:
    //
    // 1. `runCurrent`, never `advanceUntilIdle`. Going on duty starts a poller
    //    that loops forever on `delay(POLL_MS)`; advancing until idle against
    //    an unbounded loop advances virtual time forever, allocating one
    //    recorded mock call per iteration.
    // 2. Every test that leaves the courier on duty must end by taking them off
    //    it. `runTest` drains the scheduler after the body returns, and it
    //    meets the same unbounded loop there.

    private val outbound = mockk<OutboundRepository>()
    private val dismissed = DismissedJobs()

    @BeforeEach fun setUp() {
        Dispatchers.setMain(dispatcher)
        coEvery { outbound.isWaiting(any(), any()) } returns false
    }

    /** A view model that has finished asking whether a job is already held. */
    private fun TestScope.opened(): ShiftViewModel =
        ShiftViewModel(api, outbound, dismissed).also { runCurrent() }

    @AfterEach fun tearDown() = Dispatchers.resetMain()

    private fun noOffers() = Response.success(MyOffersDto(offers = emptyList()))

    private fun held(product: String = "omnideliv") = Response.success(
        MyOffersDto(offers = emptyList(), claimed = ClaimedDto("assignment-1", "order-1", product)),
    )

    private fun offline() = Response.error<MyOffersDto>(500, "".toResponseBody())

    private fun offer() = Response.success(
        MyOffersDto(
            offers = listOf(
                OfferDto(
                    assignmentId = "assignment-1",
                    product = "omnideliv",
                    externalRef = "order-1",
                    tripCents = 3_500L,
                    tipCents = 0L,
                    codAmountCents = 0L,
                    offerCard = null,
                    offeredAt = "2026-08-19T10:00:00Z",
                ),
            ),
        ),
    )

    @Test
    fun `going on duty tells the server before listening for offers`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns noOffers()
        val vm = opened()

        vm.goOnline()
        runCurrent()

        coVerify(exactly = 1) { api.setStatus(SetStatusRequest(available = true)) }
        assertInstanceOf(ShiftState.Online::class.java, vm.state.value)

        vm.goOffline() // Cancels the poller. See the note above; not optional.
    }

    /**
     * The failure that matters. If the server did not agree, the courier is not
     * on duty and must not be told they are — they would sit watching a list
     * that can never fill.
     */
    @Test
    fun `a courier is not shown as on duty when the server refuses`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.error(500, "".toResponseBody())
        coEvery { api.myOffers() } returns noOffers()
        val vm = opened()

        vm.goOnline()
        runCurrent()

        val state = vm.state.value
        assertInstanceOf(ShiftState.Offline::class.java, state)
        assertNotNull((state as ShiftState.Offline).notice, "the courier must be told why")
        // Only the check made when the screen opened; no offer poll.
        coVerify(exactly = 1) { api.myOffers() }
    }

    @Test
    fun `going off duty tells the server`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns noOffers()
        val vm = opened()
        vm.goOnline()
        runCurrent()

        vm.goOffline()
        runCurrent()

        coVerify(exactly = 1) { api.setStatus(SetStatusRequest(available = false)) }
        assertInstanceOf(ShiftState.Offline::class.java, vm.state.value)
    }

    private fun blocked(reason: String?) =
        Response.success(MyOffersDto(offers = emptyList(), blockReason = reason))

    @Test
    fun `a courier not yet approved is told so on and off duty, until they are`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns blocked("awaiting_approval")
        val vm = opened()
        val told = (vm.state.value as ShiftState.Offline).notice
        assertNotNull(told)

        vm.goOnline()
        runCurrent()
        assertEquals(told, (vm.state.value as ShiftState.Online).blocked)

        coEvery { api.myOffers() } returns blocked(null)
        testScheduler.advanceTimeBy(60_000)
        runCurrent()
        assertNull((vm.state.value as ShiftState.Online).blocked)

        vm.goOffline()
        runCurrent()
        assertNull((vm.state.value as ShiftState.Offline).notice)
    }

    @Test
    fun `a suspended courier is told something else, and an unknown reason nothing`() = runTest {
        coEvery { api.myOffers() } returns blocked("suspended")
        assertTrue((opened().state.value as ShiftState.Offline).notice!!.contains("suspended"))
        coEvery { api.myOffers() } returns blocked("something_new")
        assertNull((opened().state.value as ShiftState.Offline).notice)
    }

    @Test
    fun `opening the shift screen reopens a job already held`() = runTest {
        coEvery { api.myOffers() } returns held()
        val vm = ShiftViewModel(api, outbound, dismissed)
        assertEquals(ShiftState.Checking, vm.state.value, "loading, not off duty")

        runCurrent()

        assertEquals(ShiftState.Claimed("order-1", "assignment-1"), vm.state.value)
    }

    @Test
    fun `a failed check says so and can be retried`() = runTest {
        coEvery { api.myOffers() } throws IOException("no signal")
        val vm = opened()
        assertTrue((vm.state.value as ShiftState.Offline).checkFailed)
        assertNotNull((vm.state.value as ShiftState.Offline).notice)

        coEvery { api.myOffers() } returns held()
        vm.checkForHeldJob()
        runCurrent()

        assertInstanceOf(ShiftState.Claimed::class.java, vm.state.value)
    }

    @Test
    fun `a job found by the offer poll is opened`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns noOffers()
        val vm = opened()
        coEvery { api.myOffers() } returns held()

        vm.goOnline()
        runCurrent()

        assertInstanceOf(ShiftState.Claimed::class.java, vm.state.value)
    }

    /** Finished without signal: the server still says claimed. */
    @Test
    fun `a job whose delivery is still queued is not reopened`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns held()
        coEvery { outbound.isWaiting("assignment-1", MilestoneKind.DELIVERED) } returns true
        val vm = opened()
        assertTrue((vm.state.value as ShiftState.Offline).notice!!.contains("still being sent"))

        vm.goOnline()
        runCurrent()

        val online = vm.state.value as ShiftState.Online
        assertTrue(online.heldNotice!!.contains("still being sent"))
        vm.goOffline()
    }

    @Test
    fun `a called-off job the courier left is not reopened`() = runTest {
        coEvery { api.myOffers() } returns held()
        dismissed.add("assignment-1")

        val vm = opened()

        assertNotNull((vm.state.value as ShiftState.Offline).notice)
    }

    @Test
    fun `another product's job is not opened here`() = runTest {
        coEvery { api.myOffers() } returns held(product = "logistics")

        assertInstanceOf(ShiftState.Offline::class.java, opened().state.value)
    }

    @Test
    fun `a claim whose answer was lost is looked up before it is called not taken`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns offer()
        coEvery { api.claim(any()) } throws IOException("answer lost")
        val vm = opened()
        vm.goOnline()
        runCurrent()
        coEvery { api.myOffers() } returns held()

        vm.claim("assignment-1")
        runCurrent()

        assertInstanceOf(ShiftState.Claimed::class.java, vm.state.value)
    }

    @Test
    fun `a claim that failed and is not held says so`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns offer()
        coEvery { api.claim(any()) } throws IOException("no signal")
        val vm = opened()
        vm.goOnline()
        runCurrent()
        coEvery { api.myOffers() } returns offline()

        vm.claim("assignment-1")
        runCurrent()

        val online = vm.state.value as ShiftState.Online
        assertEquals("No signal. Could not take that job.", online.notice)
        assertNull(online.claiming)
        vm.goOffline()
    }

    /**
     * Claiming stops the offer poll — the courier has a job and is not shopping
     * for another — but it must not report them off duty. They are working, and
     * the supply query already excludes a courier holding a live claim by
     * asking the claim index directly. Saying it again here would leave them
     * offline the moment the job ended.
     */
    @Test
    fun `claiming a job does not report the courier off duty`() = runTest {
        coEvery { api.setStatus(any()) } returns Response.success(Unit)
        coEvery { api.myOffers() } returns offer()
        coEvery { api.claim(any()) } returns Response.success(ClaimDto(won = true))
        val vm = opened()
        vm.goOnline()
        runCurrent()

        vm.claim("assignment-1")
        runCurrent()

        assertInstanceOf(ShiftState.Claimed::class.java, vm.state.value)
        coVerify(exactly = 0) { api.setStatus(SetStatusRequest(available = false)) }
    }
}
