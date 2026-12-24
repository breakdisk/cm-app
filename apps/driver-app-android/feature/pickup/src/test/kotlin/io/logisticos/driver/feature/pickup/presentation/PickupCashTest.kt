package io.logisticos.driver.feature.pickup.presentation

import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.feature.pickup.data.PickupBlockedException
import io.logisticos.driver.feature.pickup.data.PickupRepository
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
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

/** A box paid in cash at pickup: no completing without the driver saying so. */
@OptIn(ExperimentalCoroutinesApi::class)
class PickupCashTest {
    private val repo: PickupRepository = mockk()
    private val location: LocationRepository = mockk(relaxed = true)
    private val home: HomeMoveApiService = mockk(relaxed = true)

    private val task = MutableStateFlow(
        TaskEntity(
            id = "t1", shipmentId = "s1", taskType = TaskType.PICKUP, awb = "", recipientName = "Ana",
            recipientPhone = "", address = "12 Acacia St", status = TaskStatus.ASSIGNED, stopOrder = 1, syncedAt = null,
        )
    )
    private val box = "CM-PHL-B0000001X"

    @BeforeEach fun setUp() {
        Dispatchers.setMain(UnconfinedTestDispatcher())
        every { repo.observeTask("t1") } returns task
        coEvery { repo.transitionToInProgress("t1") } just runs
        coEvery { repo.refreshPickupPayment("t1") } returns false
        coEvery { location.getCurrentOrLastKnownLocation() } returns null
        coEvery {
            repo.confirmPickup(any(), any(), any(), any(), any(), any(), any(), any(), any(),
                any(), any(), any(), any(), any(), any(), any(), any())
        } just runs
    }

    @AfterEach fun tearDown() { Dispatchers.resetMain() }

    private fun opened(awb: String = "", due: Long? = null, paid: Boolean = false, type: TaskType = TaskType.PICKUP): PickupViewModel {
        task.value = task.value.copy(awb = awb, taskType = type, pickupDueCents = due, pickupCurrency = "PHP", pickupPaidOnline = paid)
        val vm = PickupViewModel(repo, location, home)
        vm.load("t1")
        if (awb.isNotEmpty()) vm.onAwbScanned(awb)
        return vm
    }

    private fun verifyConfirmed(times: Int, cash: Long?) = coVerify(exactly = times) {
        repo.confirmPickup(any(), any(), any(), any(), any(), any(), any(), any(), any(),
            any(), any(), any(), any(), any(), any(), any(), cash?.let { eq(it) } ?: isNull())
    }

    @Test
    fun `cents are shown in the server's currency`() {
        assertEquals("PHP 1,500.05", io.logisticos.driver.feature.pickup.ui.formatCents(150_005, "PHP"))
    }

    @Test
    fun `opening the screen reads what is due`() = runTest {
        opened()
        coVerify { repo.refreshPickupPayment("t1") }
    }

    @Test
    fun `money due blocks until the driver ticks it`() = runTest {
        val vm = opened(due = 50_000)
        assertEquals(PickupPayment.Collect(50_000, "PHP"), vm.uiState.value.payment)
        assertFalse(vm.uiState.value.canConfirm)
        vm.confirmPickup("t1")
        verifyConfirmed(0, null)

        vm.onCashReceived(true)
        assertTrue(vm.uiState.value.canConfirm)
        vm.confirmPickup("t1")
        verifyConfirmed(1, 50_000)
    }

    @Test
    fun `a changed amount clears the tick, even if it changes back`() = runTest {
        val vm = opened(due = 50_000)
        vm.onCashReceived(true)
        task.value = task.value.copy(pickupDueCents = 60_000)
        assertFalse(vm.uiState.value.cashReceived)
        assertFalse(vm.uiState.value.canConfirm)
        task.value = task.value.copy(pickupDueCents = 50_000)
        assertFalse(vm.uiState.value.cashReceived)
    }

    @Test
    fun `paid online collects nothing`() = runTest {
        val vm = opened(due = 0, paid = true)
        assertEquals(PickupPayment.PaidOnline, vm.uiState.value.payment)
        vm.confirmPickup("t1")
        verifyConfirmed(1, null)
    }

    @Test
    fun `nothing due is as before`() = runTest {
        val vm = opened(awb = box, due = 0)
        assertEquals(PickupPayment.None, vm.uiState.value.payment)
        assertTrue(vm.uiState.value.canConfirm)
    }

    @Test
    fun `an unknown amount holds a balikbayan box until a retry answers`() = runTest {
        val vm = opened(awb = box)
        assertEquals(PickupPayment.Unknown, vm.uiState.value.payment)
        assertFalse(vm.uiState.value.canConfirm)

        coEvery { repo.refreshPickupPayment("t1") } coAnswers {
            task.value = task.value.copy(pickupDueCents = 0); true
        }
        vm.refreshPayment()
        assertTrue(vm.uiState.value.canConfirm)
    }

    @Test
    fun `an unknown amount does not hold other parcels or returns`() = runTest {
        assertTrue(opened(awb = "CM-PHL-S0000001X").uiState.value.canConfirm)
        assertTrue(opened(awb = box, type = TaskType.RETURN).uiState.value.canConfirm)
    }

    @Test
    fun `a refused pickup is not shown as taken`() = runTest {
        val vm = opened(due = 50_000)
        coEvery {
            repo.confirmPickup(any(), any(), any(), any(), any(), any(), any(), any(), any(),
                any(), any(), any(), any(), any(), any(), any(), any())
        } throws PickupBlockedException("Box is not paid")
        vm.onCashReceived(true)
        vm.confirmPickup("t1")
        assertFalse(vm.uiState.value.isCompleted)
        assertNotNull(vm.uiState.value.error)
    }
}
