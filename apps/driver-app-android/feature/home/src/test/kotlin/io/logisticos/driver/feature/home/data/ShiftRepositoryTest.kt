package io.logisticos.driver.feature.home.data

import io.logisticos.driver.core.database.PickupPaymentSync
import io.logisticos.driver.core.database.dao.ShiftDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.TaskItem
import io.logisticos.driver.core.network.service.TaskListResponse
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import io.mockk.slot
import kotlinx.coroutines.test.runTest
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test

class ShiftRepositoryTest {
    private val api: DriverOpsApiService = mockk()
    private val shiftDao: ShiftDao = mockk(relaxed = true)
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val sessionManager: SessionManager = mockk(relaxed = true)
    private val paymentSync: PickupPaymentSync = mockk(relaxed = true)
    private val repo = ShiftRepository(api, shiftDao, taskDao, sessionManager, paymentSync)

    @Test
    fun `syncShift fetches from api and writes to room`() = runTest {
        every { sessionManager.getDriverId() } returns "d-1"
        every { sessionManager.getTenantId() } returns "t-1"
        coEvery { api.listMyTasks() } returns TaskListResponse(
            data = listOf(
                TaskItem(
                    taskId = "task-1",
                    shipmentId = "ship-1",
                    sequence = 1,
                    status = "pending",
                    taskType = "delivery",
                    customerName = "Alice",
                    address = "123 Main St",
                )
            )
        )
        coEvery { shiftDao.getShiftById(any()) } returns null
        coEvery { taskDao.getTasksForShiftOnce(any()) } returns emptyList()
        repo.syncShift()
        coVerify { shiftDao.insert(any()) }
        coVerify { taskDao.insertAll(any()) }
    }

    @Test
    fun `syncShift stores the job's delivery category`() = runTest {
        coEvery { api.listMyTasks() } returns TaskListResponse(
            data = listOf(
                TaskItem(
                    taskId = "k", shipmentId = "s", sequence = 1, status = "pending", taskType = "delivery",
                    customerName = "Alice", address = "123 Main St", deliveryCategory = "packing",
                )
            )
        )
        coEvery { shiftDao.getShiftById(any()) } returns null
        coEvery { taskDao.getTasksForShiftOnce(any()) } returns emptyList()
        coEvery { taskDao.getById(any()) } returns null
        val written = slot<List<TaskEntity>>()
        coEvery { taskDao.insertAll(capture(written)) } returns Unit

        repo.syncShift()

        assertEquals("packing", written.captured.single().deliveryCategory)
    }

    @Test
    fun `syncShift keeps the stored payment and reads it for pickups only`() = runTest {
        fun item(id: String, type: String) = TaskItem(
            taskId = id, shipmentId = "ship-$id", sequence = 1, status = "pending",
            taskType = type, customerName = "Alice", address = "123 Main St",
        )
        coEvery { api.listMyTasks() } returns TaskListResponse(
            data = listOf(item("p", "pickup"), item("d", "delivery"), item("r", "return"))
        )
        coEvery { shiftDao.getShiftById(any()) } returns null
        coEvery { taskDao.getTasksForShiftOnce(any()) } returns emptyList()
        coEvery { taskDao.getById(any()) } returns null
        // Stored yesterday, under yesterday's shift.
        coEvery { taskDao.getById("p") } returns TaskEntity(
            id = "p", awb = "", recipientName = "", recipientPhone = "", address = "",
            status = TaskStatus.IN_PROGRESS, stopOrder = 1, syncedAt = null,
            pickupDueCents = 50_000, pickupCurrency = "PHP", pickupRefusal = "Box is not paid",
        )
        val written = slot<List<TaskEntity>>()
        coEvery { taskDao.insertAll(capture(written)) } returns Unit

        repo.syncShift()

        val pickup = written.captured.single { it.id == "p" }
        assertEquals(50_000L, pickup.pickupDueCents)
        assertEquals("Box is not paid", pickup.pickupRefusal)
        coVerify(exactly = 1) { paymentSync.refresh(any(), any()) }
        coVerify { paymentSync.refresh("p", "ship-p") }
    }

    @Test
    fun `a completion still waiting to sync never comes back as a new task`() = runTest {
        coEvery { api.listMyTasks() } returns TaskListResponse(
            data = listOf("yesterday", "today").map {
                TaskItem(
                    taskId = it, shipmentId = "ship-$it", sequence = 1, status = "pending",
                    taskType = "pickup", customerName = "Alice", address = "123 Main St",
                )
            }
        )
        fun done(id: String) = TaskEntity(
            id = id, awb = "", recipientName = "", recipientPhone = "", address = "",
            status = TaskStatus.COMPLETED, stopOrder = 1, syncedAt = null, isSynced = false,
        )
        coEvery { shiftDao.getShiftById(any()) } returns null
        coEvery { taskDao.getTasksForShiftOnce(any()) } returns listOf(done("today"))
        coEvery { taskDao.getById("yesterday") } returns done("yesterday")
        val written = slot<List<TaskEntity>>()
        coEvery { taskDao.insertAll(capture(written)) } returns Unit

        repo.syncShift()

        written.captured.forEach {
            assertEquals(TaskStatus.COMPLETED, it.status)
            assertEquals(false, it.isSynced)
        }
        coVerify(exactly = 0) { paymentSync.refresh(any(), any()) }
    }
}

