package io.logisticos.driver.feature.pickup.presentation

import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.core.network.service.BoxPriceData
import io.logisticos.driver.core.network.service.BoxSize
import io.logisticos.driver.core.network.service.BoxSizesData
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.feature.pickup.data.BoxChoices
import io.logisticos.driver.feature.pickup.data.BoxPricing
import io.logisticos.driver.feature.pickup.data.PickupRepository
import io.logisticos.driver.feature.pickup.ui.priceLine
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.just
import io.mockk.mockk
import io.mockk.runs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PickupRepriceTest {
    private val repo: PickupRepository = mockk()
    private val location: LocationRepository = mockk(relaxed = true)
    private val home: HomeMoveApiService = mockk(relaxed = true)
    private val task = MutableStateFlow(
        TaskEntity(
            id = "t1", shipmentId = "s1", taskType = TaskType.PICKUP, awb = "", recipientName = "Ana",
            recipientPhone = "", address = "12 Acacia St", status = TaskStatus.ASSIGNED, stopOrder = 1,
            syncedAt = null, pickupDueCents = 50_000, pickupCurrency = "AED",
        )
    )
    private val sizes = BoxSizesData(listOf(BoxSize("xl", "XL")), boxes = 2, currency = "AED", totalCents = 50_000)
    private fun quote(total: Long) = BoxPriceData(total, "AED")

    @BeforeEach fun setUp() {
        Dispatchers.setMain(UnconfinedTestDispatcher())
        every { repo.observeTask("t1") } returns task
        coEvery { repo.transitionToInProgress("t1") } just runs
        coEvery { repo.refreshPickupPayment("t1") } returns true
        coEvery { location.getCurrentOrLastKnownLocation() } returns null
        coEvery { repo.boxSizes("t1", any(), any(), any()) } returns BoxPricing.Ok(BoxChoices("pop-1", sizes))
        coEvery { repo.quoteBoxPrice("pop-1", any()) } returns BoxPricing.Ok(quote(70_000))
    }

    @AfterEach fun tearDown() { Dispatchers.resetMain() }

    private fun quoted(): PickupViewModel {
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        vm.openReprice()
        vm.selectBoxSize(0, "xl")
        vm.showNewPrice()
        // Not asked until every box has a size.
        assertNull(vm.uiState.value.reprice!!.quote)
        vm.selectBoxSize(1, "xl")
        vm.showNewPrice()
        return vm
    }

    @Test
    fun `agreeing makes the new total the amount to collect and clears the old tick`() = runTest {
        coEvery { repo.agreeBoxPrice("t1", "pop-1", listOf("xl", "xl"), 70_000) } coAnswers {
            task.value = task.value.copy(pickupDueCents = 70_000)
            BoxPricing.Ok(quote(70_000))
        }
        val vm = quoted()
        vm.onCashReceived(true)
        assertEquals(70_000L, vm.uiState.value.reprice!!.quote!!.totalCents)

        vm.agreeNewPrice()

        assertNull(vm.uiState.value.reprice)
        assertEquals(PickupPayment.Collect(70_000, "AED"), vm.uiState.value.payment)
        assertFalse(vm.uiState.value.cashReceived)
    }

    @Test
    fun `not agreeing stores nothing`() = runTest {
        val vm = quoted()
        vm.declineNewPrice()
        assertNull(vm.uiState.value.reprice)
        assertEquals(DECLINED, vm.uiState.value.repriceNote)
        assertEquals(PickupPayment.Collect(50_000, "AED"), vm.uiState.value.payment)
        coVerify(exactly = 0) { repo.agreeBoxPrice(any(), any(), any(), any()) }
    }

    @Test
    fun `a moved price is shown again, not agreed`() = runTest {
        coEvery { repo.agreeBoxPrice(any(), any(), any(), 70_000) } returns BoxPricing.PriceChanged
        val vm = quoted()
        coEvery { repo.quoteBoxPrice("pop-1", any()) } returns BoxPricing.Ok(quote(72_000))
        vm.agreeNewPrice()
        assertEquals(72_000L, vm.uiState.value.reprice!!.quote!!.totalCents)
        assertTrue(vm.uiState.value.reprice!!.error!!.contains("newest"))
    }

    @Test
    fun `a box that cannot be priced again says so, and an old server hides the action`() = runTest {
        coEvery { repo.boxSizes("t1", any(), any(), any()) } returns BoxPricing.NotRepriceable
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        vm.openReprice()
        assertEquals(KEEPS_PRICE, vm.uiState.value.repriceNote)

        coEvery { repo.boxSizes("t1", any(), any(), any()) } returns BoxPricing.Unsupported
        vm.openReprice()
        assertFalse(vm.uiState.value.canReprice)
    }

    @Test
    fun `offline says a connection is needed`() = runTest {
        coEvery { repo.boxSizes("t1", any(), any(), any()) } returns BoxPricing.Offline
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        vm.openReprice()
        assertEquals(NEEDS_CONNECTION, vm.uiState.value.repriceNote)
    }

    @Test
    fun `nothing to collect, nothing to reprice`() = runTest {
        task.value = task.value.copy(pickupDueCents = 0)
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        assertFalse(vm.uiState.value.canReprice)
    }

    @Test
    fun `a box paid online can be given another size`() = runTest {
        task.value = task.value.copy(pickupDueCents = 0, pickupPaidOnline = true)
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        assertTrue(vm.uiState.value.canReprice)
        vm.openReprice()
        assertEquals("pop-1", vm.uiState.value.reprice!!.popId)
    }

    private fun line(total: Long, due: Long? = null, paid: Long? = null) =
        priceLine(BoxPriceData(total, "AED", dueCents = due, paidCents = paid))

    @Test
    fun `the new price says what is collected or goes back to the card`() {
        assertEquals(
            "New price AED 600.00 · paid by card AED 485.00 · collect AED 115.00",
            line(60_000, due = 11_500, paid = 48_500),
        )
        assertEquals("AED 85.00 goes back to the customer's card", line(40_000, due = 0, paid = 48_500))
        assertEquals("New price AED 485.00 · paid by card AED 485.00 · collect nothing", line(48_500, due = 0, paid = 48_500))
        assertEquals("New price AED 600.00 · collect AED 600.00", line(60_000, due = 60_000, paid = 0))
        assertEquals("New price AED 600.00 · nothing to collect", line(60_000, due = 0))
        // An older server sends neither: nothing is added.
        assertNull(line(60_000))
    }
}
