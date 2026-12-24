package io.logisticos.driver.feature.pickup.presentation

import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.feature.pickup.data.PickupRepository
import io.mockk.coEvery
import io.mockk.every
import io.mockk.just
import io.mockk.mockk
import io.mockk.runs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

/** Typing the AWB checks it as soon as it is complete — no tap needed. */
@OptIn(ExperimentalCoroutinesApi::class)
class PickupManualAwbTest {
    private val repo: PickupRepository = mockk()
    private val location: LocationRepository = mockk(relaxed = true)
    private val home: HomeMoveApiService = mockk(relaxed = true)

    private val task = TaskEntity(
        id = "t1", shipmentId = "s1", taskType = TaskType.PICKUP, awb = "CM-CAR-B0000022H", recipientName = "Ana",
        recipientPhone = "", address = "12 Acacia St", status = TaskStatus.ASSIGNED, stopOrder = 1, syncedAt = null,
    )

    private lateinit var vm: PickupViewModel

    @BeforeEach fun setUp() {
        Dispatchers.setMain(UnconfinedTestDispatcher())
        every { repo.observeTask("t1") } returns flowOf(task)
        coEvery { repo.transitionToInProgress("t1") } just runs
        coEvery { repo.refreshPickupPayment("t1") } returns true
        vm = PickupViewModel(repo, location, home)
        vm.load("t1")
    }

    @AfterEach fun tearDown() { Dispatchers.resetMain() }

    @Test
    fun `a partial entry is not judged`() = runTest {
        vm.onManualAwbTyped("CM-CAR-B00")
        assertEquals("", vm.uiState.value.scannedAwb)
        assertFalse(vm.uiState.value.awbScanned)
        assertFalse(vm.uiState.value.awbMismatch)
    }

    @Test
    fun `the full AWB matches by itself, in any case`() = runTest {
        vm.onManualAwbTyped("CM-CAR-B0000022h")
        assertTrue(vm.uiState.value.awbScanned)
        assertFalse(vm.uiState.value.awbMismatch)
    }

    @Test
    fun `a wrong AWB of the right length is a mismatch at once`() = runTest {
        vm.onManualAwbTyped("CM-CAR-B0000023H")
        assertFalse(vm.uiState.value.awbScanned)
        assertTrue(vm.uiState.value.awbMismatch)
    }

    @Test
    fun `deleting a character clears the typed verdict`() = runTest {
        vm.onManualAwbTyped("CM-CAR-B0000023H")
        vm.onManualAwbTyped("CM-CAR-B0000023")
        assertEquals("", vm.uiState.value.scannedAwb)
        assertFalse(vm.uiState.value.awbMismatch)
        assertFalse(vm.uiState.value.awbScanned)
    }
}
