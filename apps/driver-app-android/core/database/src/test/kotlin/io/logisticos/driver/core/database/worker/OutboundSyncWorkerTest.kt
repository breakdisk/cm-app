package io.logisticos.driver.core.database.worker

import android.content.Context
import androidx.work.ListenableWorker.Result
import androidx.work.WorkerParameters
import io.logisticos.driver.core.database.dao.LocationBreadcrumbDao
import io.logisticos.driver.core.database.dao.PodDao
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.network.service.InitiatePopData
import io.logisticos.driver.core.network.service.InitiatePopResponse
import io.logisticos.driver.core.network.service.SubmitPopRequest
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.FailTaskRequest
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.HubOpsApiService
import io.logisticos.driver.core.network.service.PodApiService
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import io.mockk.slot
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.BeforeEach
import io.logisticos.driver.core.database.entity.PodEntity
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.network.service.InitiatePodResponse
import io.logisticos.driver.core.network.service.InitiatePodData
import io.logisticos.driver.core.network.service.SubmitPodRequest
import io.logisticos.driver.core.network.service.CompleteTaskRequest
import io.mockk.mockkObject
import io.mockk.unmockkAll
import io.mockk.just
import io.mockk.runs
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test
import retrofit2.HttpException
import retrofit2.Response

class OutboundSyncWorkerTest {

    private val context: Context = mockk(relaxed = true)
    private val workerParams: WorkerParameters = mockk(relaxed = true)
    private val syncQueueDao: SyncQueueDao = mockk(relaxed = true)
    private val podDao: PodDao = mockk(relaxed = true)
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val locationDao: LocationBreadcrumbDao = mockk(relaxed = true)
    private val driverOpsApi: DriverOpsApiService = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val hubOpsApi: HubOpsApiService = mockk(relaxed = true)
    private val okHttpClient: OkHttpClient = mockk(relaxed = true)
    private val sessionManager: SessionManager = mockk(relaxed = true)

    @BeforeEach
    fun setUp() {
        // Every test below assumes an authenticated driver; doWork() short-circuits
        // to success without one.
        every { sessionManager.isLoggedIn() } returns true
    }

    private fun buildWorker() = OutboundSyncWorker(
        context = context,
        workerParams = workerParams,
        syncQueueDao = syncQueueDao,
        podDao = podDao,
        taskDao = taskDao,
        locationDao = locationDao,
        driverOpsApi = driverOpsApi,
        podApi = podApi,
        hubOpsApi = hubOpsApi,
        okHttpClient = okHttpClient,
        sessionManager = sessionManager,
    )

    private fun item(
        id: Long,
        action: SyncAction,
        payloadJson: String,
        createdAt: Long = System.currentTimeMillis(),
    ) = SyncQueueEntity(id = id, action = action, payloadJson = payloadJson, createdAt = createdAt)

    @Test
    fun `doWork short-circuits to success when logged out`() = runTest {
        every { sessionManager.isLoggedIn() } returns false

        assertEquals(Result.success(), buildWorker().doWork())

        // Queued items must survive logout rather than being drained against a
        // session that would 401.
        coVerify(exactly = 0) { syncQueueDao.getPendingItems(any()) }
    }

    @Test
    fun `doWork returns success when queue is empty`() = runTest {
        coEvery { syncQueueDao.getPendingItems(any()) } returns emptyList()

        assertEquals(Result.success(), buildWorker().doWork())
    }

    @Test
    fun `doWork removes item from queue after successful processing`() = runTest {
        val queued = item(1L, SyncAction.SHIFT_START, "{}")
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(queued)
        coEvery { driverOpsApi.goOnline() } returns Unit

        buildWorker().doWork()

        coVerify(exactly = 1) { syncQueueDao.remove(1L) }
    }

    @Test
    fun `doWork marks item failed and requests retry when the API throws`() = runTest {
        val queued = item(2L, SyncAction.SHIFT_START, "{}")
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(queued)
        coEvery { driverOpsApi.goOnline() } throws RuntimeException("network error")

        val result = buildWorker().doWork()

        coVerify(exactly = 1) { syncQueueDao.markFailed(eq(2L), eq("network error"), any()) }
        coVerify(exactly = 0) { syncQueueDao.remove(2L) }
        // Regression guard: this used to return success unconditionally, which
        // meant WorkManager never applied the one-shot exponential backoff and
        // recovery silently fell through to the 15-minute periodic tick.
        assertEquals(Result.retry(), result)
    }

    @Test
    fun `a queued failure sends the position and time stored with it`() = runTest {
        val payload = """{"taskId":"t1","status":"FAILED","reason":"REFUSED","lat":"14.5","lng":"121.0",""" +
            """"deviceTimestamp":"2026-12-22T08:00:00Z"}"""
        coEvery { syncQueueDao.getPendingItems(any()) } returns
            listOf(item(9L, SyncAction.TASK_STATUS_UPDATE, payload))

        buildWorker().doWork()

        coVerify {
            driverOpsApi.failTask("t1", FailTaskRequest("REFUSED", 14.5, 121.0, "2026-12-22T08:00:00Z"))
        }
        coVerify { syncQueueDao.remove(9L) }
    }

    /** Written by the app before positions: no lat, lng or time in the payload. */
    @Test
    fun `an older queued failure still syncs, dated when it was queued`() = runTest {
        val payload = """{"taskId":"t1","status":"FAILED","reason":"REFUSED"}"""
        coEvery { syncQueueDao.getPendingItems(any()) } returns
            listOf(item(10L, SyncAction.TASK_STATUS_UPDATE, payload, createdAt = 0L))

        buildWorker().doWork()

        coVerify {
            driverOpsApi.failTask("t1", FailTaskRequest("REFUSED", null, null, "1970-01-01T00:00:00Z"))
        }
        coVerify { syncQueueDao.remove(10L) }
    }

    @Test
    fun `malformed payload is discarded permanently`() = runTest {
        val queued = item(3L, SyncAction.TASK_COMPLETE, "not-json")
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(queued)

        val result = buildWorker().doWork()

        coVerify(atLeast = 1) { syncQueueDao.remove(3L) }
        // A permanently-undeliverable item is not a retryable failure.
        assertEquals(Result.success(), result)
    }

    @Test
    fun `POD_SUBMIT past the retry window is abandoned and flagged locally`() = runTest {
        val stale = item(
            id = 4L,
            action = SyncAction.POD_SUBMIT,
            payloadJson = """{"taskId":"t-old"}""",
            createdAt = System.currentTimeMillis() - OutboundSyncWorker.EXPIRY_MS - 1_000,
        )
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(stale)

        buildWorker().doWork()

        // Surfaced to the driver rather than retried every 5 minutes forever.
        coVerify(exactly = 1) { taskDao.markSyncFailed("t-old") }
        coVerify(atLeast = 1) { syncQueueDao.remove(4L) }
        coVerify(exactly = 0) { podDao.getForTask(any()) }
    }

    @Test
    fun `POP_SUBMIT past the retry window is abandoned and flagged locally`() = runTest {
        val stale = item(
            id = 5L,
            action = SyncAction.POP_SUBMIT,
            payloadJson = """{"taskId":"t-old","shipmentId":"s-old"}""",
            createdAt = System.currentTimeMillis() - OutboundSyncWorker.EXPIRY_MS - 1_000,
        )
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(stale)

        buildWorker().doWork()

        coVerify(exactly = 1) { taskDao.markSyncFailed("t-old") }
        coVerify(atLeast = 1) { syncQueueDao.remove(5L) }
        coVerify(exactly = 0) { podApi.initiatePop(any()) }
    }

    @Test
    fun `POD_SUBMIT is dropped when no local POD row exists`() = runTest {
        val queued = item(6L, SyncAction.POD_SUBMIT, """{"taskId":"missing-task"}""")
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(queued)
        coEvery { podDao.getForTask("missing-task") } returns null

        buildWorker().doWork()

        coVerify(atLeast = 1) { syncQueueDao.remove(6L) }
        coVerify(exactly = 0) { podApi.initiate(any()) }
    }

    // ── Cash collected at pickup ────────────────────────────────────────────

    private fun queuedPickup(extra: String = ""","cashCollectedCents":"50000"""") {
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(
            item(9L, SyncAction.POP_SUBMIT, """{"taskId":"t1","shipmentId":"s1"$extra}""")
        )
        coEvery { podApi.initiatePop(any()) } returns InitiatePopResponse(
            InitiatePopData(popId = "p1", geofenceVerified = true, status = "draft")
        )
    }

    private fun refusal(body: String) = HttpException(Response.error<Any>(422, body.toResponseBody()))

    @Test
    fun `a queued pickup sends the amount confirmed at that moment`() = runTest {
        queuedPickup()
        val sent = slot<SubmitPopRequest>()
        coEvery { podApi.submitPop("p1", capture(sent)) } returns Unit

        buildWorker().doWork()

        assertEquals(50_000L, sent.captured.cashCollectedCents)
    }

    @Test
    fun `a refused queued pickup is reopened with the reason, not retried`() = runTest {
        queuedPickup()
        coEvery { podApi.submitPop(any(), any()) } throws
            refusal("""{"error":{"code":"BOX_NOT_PAID","message":"Box is not paid"}}""")

        assertEquals(Result.success(), buildWorker().doWork())

        coVerify { taskDao.updateStatus("t1", TaskStatus.IN_PROGRESS) }
        coVerify { taskDao.setPickupRefusal("t1", "Box is not paid") }
        coVerify(atLeast = 1) { syncQueueDao.remove(9L) }
        coVerify(exactly = 0) { driverOpsApi.completeTask(any(), any()) }
        coVerify(exactly = 0) { syncQueueDao.markFailed(any(), any(), any()) }
    }

    @Test
    fun `an already submitted pickup still completes the task`() = runTest {
        queuedPickup()
        coEvery { podApi.submitPop(any(), any()) } throws
            refusal("""{"error":{"code":"BUSINESS_RULE_VIOLATION","message":"Business rule violation: POP has already been submitted"}}""")

        buildWorker().doWork()

        coVerify { driverOpsApi.completeTask("t1", any()) }
        coVerify(exactly = 0) { taskDao.setPickupRefusal(any(), any()) }
    }

    @Test
    fun `a queued pickup holding cash never expires`() = runTest {
        val old = item(
            11L, SyncAction.POP_SUBMIT,
            """{"taskId":"t1","shipmentId":"s1","cashCollectedCents":"50000"}""",
            createdAt = System.currentTimeMillis() - 10 * OutboundSyncWorker.EXPIRY_MS,
        )
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(old)
        coEvery { podApi.initiatePop(any()) } throws java.io.IOException("offline")

        buildWorker().doWork()

        coVerify(exactly = 0) { syncQueueDao.remove(11L) }
        coVerify(exactly = 0) { taskDao.markSyncFailed(any()) }
        coVerify { syncQueueDao.markFailed(eq(11L), any(), any()) }
    }

    @Test
    fun `another driver's queued pickup is left alone, and goes out under its own`() = runTest {
        queuedPickup(""","driverId":"A","cashCollectedCents":"50000"""")
        every { sessionManager.getDriverId() } returns "B"

        assertEquals(Result.success(), buildWorker().doWork())

        coVerify(exactly = 0) { podApi.initiatePop(any()) }
        coVerify(exactly = 0) { syncQueueDao.remove(any()) }
        coVerify(exactly = 0) { syncQueueDao.markFailed(any(), any(), any()) }
        coVerify { syncQueueDao.defer(9L, match { it > System.currentTimeMillis() }) }

        every { sessionManager.getDriverId() } returns "A"
        buildWorker().doWork()

        coVerify(exactly = 1) { podApi.submitPop("p1", any()) }
        coVerify { syncQueueDao.remove(9L) }
    }

    @Test
    fun `another driver's old row holding cash is not expired`() = runTest {
        every { sessionManager.getDriverId() } returns null
        coEvery { syncQueueDao.getPendingItems(any()) } returns listOf(
            item(
                12L, SyncAction.POP_SUBMIT,
                """{"taskId":"t1","shipmentId":"s1","driverId":"A","cashCollectedCents":"50000"}""",
                createdAt = System.currentTimeMillis() - 10 * OutboundSyncWorker.EXPIRY_MS,
            )
        )

        buildWorker().doWork()

        coVerify(exactly = 0) { syncQueueDao.remove(any()) }
        coVerify(exactly = 0) { taskDao.markSyncFailed(any()) }
    }

    // -- Cash collected at delivery, sent later --

    private val cash = ""","driverId":"A","cashCollectedCents":"50000","shipmentId":"s1""""

    private fun queuedDelivery(
        action: SyncAction,
        extra: String = cash,
        createdAt: Long = System.currentTimeMillis(),
    ) {
        every { sessionManager.getDriverId() } returns "A"
        coEvery { syncQueueDao.getPendingItems(any()) } returns
            listOf(item(20L, action, """{"taskId":"t1","podId":"pod1"$extra}""", createdAt))
        coEvery { podDao.getForTask("t1") } returns PodEntity(
            taskId = "t1", photoPath = null, signaturePath = null, otpToken = null, capturedAt = 0L,
        )
        coEvery { taskDao.getById("t1") } returns TaskEntity(
            id = "t1", shiftId = "sh", shipmentId = "s1", awb = "A", recipientName = "R",
            recipientPhone = "1", address = "x", lat = 1.0, lng = 2.0,
            status = TaskStatus.IN_PROGRESS, stopOrder = 1, requiresPhoto = false,
            requiresSignature = false, requiresOtp = false, isCod = true, codAmount = 900.0,
            notes = null, syncedAt = null,
        )
        coEvery { podApi.initiate(any()) } returns InitiatePodResponse(
            InitiatePodData(podId = "pod1", geofenceVerified = true, status = "draft")
        )
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
    }

    private suspend fun submittedByWorker(): SubmitPodRequest {
        val sent = slot<SubmitPodRequest>()
        coEvery { podApi.submit("pod1", capture(sent)) } returns mockk(relaxed = true)
        buildWorker().doWork()
        return sent.captured
    }

    @AfterEach fun tearDown() = unmockkAll()

    @Test
    fun `a queued delivery sends the confirmed cash, and hands it to completion`() = runTest {
        queuedDelivery(SyncAction.POD_SUBMIT)

        assertEquals(50_000L, submittedByWorker().codCollectedCents)
        coVerify {
            syncQueueDao.enqueue(match {
                it.action == SyncAction.TASK_COMPLETE && "\"driverId\":\"A\"" in it.payloadJson &&
                    "\"cashCollectedCents\":\"50000\"" in it.payloadJson
            })
        }
    }

    @Test
    fun `an entry without a confirmed amount sends none, not the task's`() = runTest {
        queuedDelivery(SyncAction.POD_SUBMIT, extra = "")

        assertNull(submittedByWorker().codCollectedCents)
    }

    @Test
    fun `a queued delivery is sent after its task row is gone`() = runTest {
        queuedDelivery(
            SyncAction.POD_SUBMIT,
            """$cash,"recipientName":"R","deliveryLat":"1.5","deliveryLng":"2.5","customerPhone":"9"""",
        )
        coEvery { taskDao.getById("t1") } returns null

        val sent = submittedByWorker()

        assertEquals(50_000L, sent.codCollectedCents)
        assertEquals("9", sent.customerPhone)
        coVerify {
            podApi.initiate(match {
                it.shipmentId == "s1" && it.recipientName == "R" && it.deliveryLat == 1.5 && it.deliveryLng == 2.5
            })
        }
    }

    @Test
    fun `a queued completion sends the confirmed cash`() = runTest {
        queuedDelivery(SyncAction.TASK_COMPLETE)

        buildWorker().doWork()

        coVerify {
            driverOpsApi.completeTask("t1", CompleteTaskRequest(podId = "pod1", codCollectedCents = 50_000L))
        }
    }

    @Test
    fun `another driver's queued delivery is left alone, and goes out under its own`() = runTest {
        for (action in listOf(SyncAction.POD_SUBMIT, SyncAction.TASK_COMPLETE)) {
            queuedDelivery(action)
            every { sessionManager.getDriverId() } returns "B"

            assertEquals(Result.success(), buildWorker().doWork())
        }

        coVerify(exactly = 0) { podApi.initiate(any()) }
        coVerify(exactly = 0) { driverOpsApi.completeTask(any(), any()) }
        coVerify(exactly = 0) { syncQueueDao.remove(any()) }
        coVerify(exactly = 2) { syncQueueDao.defer(20L, match { it > System.currentTimeMillis() }) }

        queuedDelivery(SyncAction.POD_SUBMIT)
        assertEquals(50_000L, submittedByWorker().codCollectedCents)
    }

    @Test
    fun `a queued delivery holding cash never expires, whoever is signed in`() = runTest {
        for (driver in listOf("A", "B")) {
            queuedDelivery(SyncAction.POD_SUBMIT, createdAt = System.currentTimeMillis() - 10 * OutboundSyncWorker.EXPIRY_MS)
            every { sessionManager.getDriverId() } returns driver
            coEvery { podApi.initiate(any()) } throws java.io.IOException("offline")

            buildWorker().doWork()
        }

        coVerify(exactly = 0) { syncQueueDao.remove(any()) }
        coVerify(exactly = 0) { taskDao.markSyncFailed(any()) }
        coVerify(exactly = 1) { syncQueueDao.markFailed(20L, any(), any()) }
        coVerify(exactly = 1) { syncQueueDao.defer(20L, any()) }
    }

    @Test
    fun `an already submitted delivery still completes the task`() = runTest {
        queuedDelivery(SyncAction.POD_SUBMIT)
        coEvery { podApi.submit(any(), any()) } throws
            refusal("""{"error":{"code":"BUSINESS_RULE_VIOLATION","message":"Business rule violation: POD has already been submitted"}}""")

        assertEquals(Result.success(), buildWorker().doWork())

        coVerify { syncQueueDao.enqueue(match { it.action == SyncAction.TASK_COMPLETE }) }
        coVerify { syncQueueDao.remove(20L) }
    }

    @Test
    fun `a delivery refused for another reason stays queued`() = runTest {
        queuedDelivery(SyncAction.POD_SUBMIT)
        coEvery { podApi.submit(any(), any()) } throws
            refusal("""{"error":{"code":"BUSINESS_RULE_VIOLATION","message":"POD incomplete"}}""")

        assertEquals(Result.retry(), buildWorker().doWork())

        coVerify(exactly = 0) { syncQueueDao.enqueue(any()) }
        coVerify(exactly = 0) { syncQueueDao.remove(any()) }
    }
}
