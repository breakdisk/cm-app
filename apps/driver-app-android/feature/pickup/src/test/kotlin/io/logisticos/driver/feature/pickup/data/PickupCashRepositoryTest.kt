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

class PickupCashRepositoryTest {
    private val context: Context = mockk(relaxed = true)
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val queue: SyncQueueDao = mockk(relaxed = true)
    private val driverOps: DriverOpsApiService = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val repo = PickupRepository(
        context, taskDao, queue, driverOps, podApi, mockk<OkHttpClient>(),
        mockk<PickupPaymentSync>(relaxed = true),
    )

    @BeforeEach fun setUp() {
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

    private suspend fun confirm(cash: Long?) = repo.confirmPickup(
        taskId = "t1", shipmentId = "s1", scannedAwb = "x", captureLat = 1.0, captureLng = 1.0,
        pickupLat = 1.0, pickupLng = 1.0, photoPath = null, deviceTimestamp = "2026-12-24T00:00:00Z",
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
    fun `no second confirmation while the first is still queued`() {
        stored(50_000)
        coEvery { queue.payloadsFor(SyncAction.POP_SUBMIT) } returns listOf("""{"taskId":"t1"}""")
        refuses(50_000)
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

    @Test
    fun `offline the amount is queued and the task is left to the worker`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } throws java.io.IOException("offline")
        val queued = slot<SyncQueueEntity>()
        coEvery { queue.enqueue(capture(queued)) } returns 1L
        confirm(50_000)
        coVerify { taskDao.updateStatusWithSync("t1", TaskStatus.COMPLETED, false) }
        coVerify(exactly = 0) { taskDao.markSynced(any()) }
        assertTrue(queued.captured.payloadJson.contains("\"cashCollectedCents\":\"50000\""))
        coVerify(exactly = 0) { driverOps.completeTask(any(), any()) }
    }

    @Test
    fun `a refusal reopens the task and completes nothing`() = runTest {
        stored(50_000)
        coEvery { podApi.submitPop(any(), any()) } throws HttpException(
            Response.error<Any>(422, """{"error":{"code":"BOX_NOT_PAID","message":"Box is not paid"}}""".toResponseBody())
        )
        assertThrows(PickupBlockedException::class.java) { kotlinx.coroutines.runBlocking { confirm(50_000) } }
        coVerify { taskDao.updateStatus("t1", TaskStatus.IN_PROGRESS) }
        coVerify { taskDao.setPickupRefusal("t1", "Box is not paid") }
        coVerify(exactly = 0) { driverOps.completeTask(any(), any()) }
        coVerify(exactly = 0) { queue.enqueue(any()) }
    }
}
