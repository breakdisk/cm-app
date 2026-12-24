package io.logisticos.driver.feature.pickup.data

import android.content.Context
import io.logisticos.driver.core.database.PickupPaymentSync
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.InitiatePopData
import io.logisticos.driver.core.network.service.InitiatePopResponse
import io.logisticos.driver.core.network.service.PodApiService
import io.logisticos.driver.core.network.service.SubmitPopRequest
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.just
import io.mockk.mockk
import io.mockk.mockkObject
import io.mockk.runs
import io.mockk.slot
import io.mockk.unmockkAll
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import retrofit2.HttpException
import retrofit2.Response

@OptIn(ExperimentalCoroutinesApi::class)
class PickupCashRepositoryTest {
    private val context: Context = mockk(relaxed = true)
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val queue: SyncQueueDao = mockk(relaxed = true)
    private val driverOps: DriverOpsApiService = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val session: SessionManager = mockk { every { getDriverId() } returns "A" }
    private val repo = PickupRepository(
        context, taskDao, queue, driverOps, podApi, mockk<OkHttpClient>(),
        mockk<PickupPaymentSync>(relaxed = true), session,
    )

    /** The queue as Room would hold it; a cancelled caller cannot write. */
    private val rows = mutableListOf<SyncQueueEntity>()
    private var nextId = 0L

    @BeforeEach fun setUp() {
        coEvery { queue.enqueue(any()) } coAnswers {
            currentCoroutineContext().ensureActive()
            val id = ++nextId
            rows += firstArg<SyncQueueEntity>().copy(id = id)
            id
        }
        coEvery { queue.remove(any()) } coAnswers {
            currentCoroutineContext().ensureActive()
            rows.removeAll { it.id == firstArg<Long>() }
        }
        coEvery { queue.release(any()) } coAnswers {
            currentCoroutineContext().ensureActive()
            rows.replaceAll { if (it.id == firstArg<Long>()) it.copy(nextRetryAt = 0) else it }
        }
        coEvery { queue.payloadsFor(any()) } coAnswers {
            rows.filter { it.action == firstArg<SyncAction>() }.map { it.payloadJson }
        }
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
        coEvery { podApi.initiatePop(any()) } returns InitiatePopResponse(
            InitiatePopData(popId = "p1", geofenceVerified = true, status = "draft")
        )
    }

    @AfterEach fun tearDown() = unmockkAll()

    private fun stored(due: Long?, awb: String = "CM-PHL-B0000001X", type: TaskType = TaskType.PICKUP) {
        coEvery { taskDao.getById("t1") } returns TaskEntity(
            id = "t1", shipmentId = "s1", taskType = type, awb = awb, recipientName = "Ana",
            recipientPhone = "", address = "", status = TaskStatus.IN_PROGRESS, stopOrder = 1,
            syncedAt = null, pickupDueCents = due,
        )
    }

    private suspend fun confirm(cash: Long?, photo: String? = null) = repo.confirmPickup(
        taskId = "t1", shipmentId = "s1", scannedAwb = "x", captureLat = 1.0, captureLng = 1.0,
        pickupLat = 1.0, pickupLng = 1.0, photoPath = photo, deviceTimestamp = "2026-12-24T00:00:00Z",
        cashCollectedCents = cash,
    )

    private fun refuses(cash: Long?) {
        assertThrows(PickupBlockedException::class.java) { kotlinx.coroutines.runBlocking { confirm(cash) } }
        coVerify(exactly = 0) { taskDao.updateStatusWithSync(any(), any(), any()) }
        coVerify(exactly = 0) { podApi.initiatePop(any()) }
        coVerify(exactly = 0) { driverOps.completeTask(any(), any()) }
    }

    @Test fun `an unpaid box cannot be completed`() { stored(50_000); refuses(null) }

    @Test fun `nor with a different amount`() { stored(50_000); refuses(40_000) }

    @Test fun `nor a balikbayan box whose amount is unknown`() { stored(null); refuses(null) }

    @Test
    fun `cash cannot be confirmed when the session has ended`() {
        every { session.getDriverId() } returns null
        stored(50_000)
        refuses(50_000)
        assertEquals(emptyList<SyncQueueEntity>(), rows)
    }

    @Test
    fun `the confirmed amount is submitted`() = runTest {
        stored(50_000)
        val sent = slot<SubmitPopRequest>()
        coEvery { podApi.submitPop("p1", capture(sent)) } returns Unit
        confirm(50_000)
        assertEquals(50_000L, sent.captured.cashCollectedCents)
        coVerify { driverOps.completeTask("t1", any()) }
        coVerify { taskDao.markSynced("t1") }
    }

    private val cashInRow = "\"cashCollectedCents\":\"50000\""

    private fun rejected(code: String, message: String) = HttpException(
        Response.error<Any>(422, """{"error":{"code":"$code","message":"$message"}}""".toResponseBody())
    )

    @Test
    fun `success leaves no row`() = runTest {
        stored(50_000)
        confirm(50_000)
        assertEquals(emptyList<SyncQueueEntity>(), rows)
    }

    @Test
    fun `offline the row is left for the worker, due at once`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } throws java.io.IOException("offline")
        confirm(50_000)
        coVerify { taskDao.updateStatusWithSync("t1", TaskStatus.COMPLETED, false) }
        coVerify(exactly = 0) { taskDao.markSynced(any()) }
        coVerify(exactly = 0) { driverOps.completeTask(any(), any()) }
        assertTrue(rows.single().payloadJson.contains(cashInRow))
        assertEquals(0L, rows.single().nextRetryAt)
        coVerify { OutboundSyncWorker.kickOnce(any()) }
    }

    @Test
    fun `the row is written first, held back from the worker, and blocks a second confirm`() = runTest {
        stored(50_000)
        var checked = false
        coEvery { podApi.initiatePop(any()) } coAnswers {
            val row = rows.single()
            assertEquals(SyncAction.POP_SUBMIT, row.action)
            assertTrue(row.payloadJson.contains(cashInRow))
            assertTrue(row.payloadJson.contains("\"driverId\":\"A\""))
            assertTrue(row.payloadJson.contains("\"photoPath\":\"/no/such.jpg\""))
            assertTrue(row.nextRetryAt > System.currentTimeMillis())
            assertThrows(PickupBlockedException::class.java) {
                kotlinx.coroutines.runBlocking { confirm(50_000) }
            }
            checked = true
            InitiatePopResponse(InitiatePopData(popId = "p1", geofenceVerified = true, status = "draft"))
        }
        confirm(50_000, photo = "/no/such.jpg")
        assertTrue(checked)
    }

    @Test
    fun `leaving mid-submit keeps the cash on the queue and the task done`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } coAnswers { awaitCancellation() }
        val job = launch { confirm(50_000) }
        runCurrent()
        job.cancel()
        job.join()
        assertTrue(job.isCancelled)
        assertTrue(rows.single().payloadJson.contains(cashInRow))
        assertEquals(0L, rows.single().nextRetryAt)
        coVerify { taskDao.updateStatusWithSync("t1", TaskStatus.COMPLETED, false) }
        coVerify { OutboundSyncWorker.kickOnce(any()) }
    }

    @Test
    fun `leaving while the task is being completed keeps the row`() = runTest {
        stored(50_000)
        coEvery { driverOps.completeTask(any(), any()) } coAnswers { awaitCancellation() }
        val job = launch { confirm(50_000) }
        runCurrent()
        job.cancel()
        job.join()
        assertEquals(SyncAction.POP_SUBMIT, rows.single().action)
        assertEquals(0L, rows.single().nextRetryAt)
    }

    @Test
    fun `already submitted and completed by the worker is a success`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } throws
            rejected("BUSINESS_RULE_VIOLATION", "POP has already been submitted")
        coEvery { driverOps.completeTask(any(), any()) } throws
            rejected("BUSINESS_RULE_VIOLATION", "Can only complete an in-progress task")
        confirm(50_000)
        // TASK_COMPLETE reads that 422 as done.
        assertEquals(SyncAction.TASK_COMPLETE, rows.single().action)
    }

    @Test
    fun `a refusal leaves no row, reopens the task and completes nothing`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } throws rejected("BOX_NOT_PAID", "Box is not paid")
        assertThrows(PickupBlockedException::class.java) { kotlinx.coroutines.runBlocking { confirm(50_000) } }
        coVerify { taskDao.updateStatus("t1", TaskStatus.IN_PROGRESS) }
        coVerify { taskDao.setPickupRefusal("t1", "Box is not paid") }
        coVerify(exactly = 0) { driverOps.completeTask(any(), any()) }
        assertEquals(emptyList<SyncQueueEntity>(), rows)
    }
}
