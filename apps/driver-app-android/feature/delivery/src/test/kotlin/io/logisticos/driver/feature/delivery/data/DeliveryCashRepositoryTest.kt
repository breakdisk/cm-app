package io.logisticos.driver.feature.delivery.data

import android.content.Context
import io.logisticos.driver.core.database.dao.PodDao
import io.logisticos.driver.core.database.dao.ShiftDao
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.InitiatePodData
import io.logisticos.driver.core.network.service.InitiatePodResponse
import io.logisticos.driver.core.network.service.PodApiService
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
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.OkHttpClient
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import java.io.IOException

/** The driver's cash confirmation has to outlive a send that does not happen. */
class DeliveryCashRepositoryTest {
    private val context: Context = mockk(relaxed = true)
    private val podDao: PodDao = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val driverOpsApi: DriverOpsApiService = mockk(relaxed = true)
    private val session: SessionManager = mockk { every { getDriverId() } returns "A" }
    private val queued = slot<SyncQueueEntity>()
    private val queue: SyncQueueDao = mockk(relaxed = true) { coEvery { enqueue(capture(queued)) } returns 1L }
    private val repo = DeliveryRepository(
        context, mockk<TaskDao>(relaxed = true), podDao, mockk<ShiftDao>(relaxed = true),
        queue, session, driverOpsApi, podApi,
        mockk<OkHttpClient>(),
    )

    @BeforeEach fun setUp() {
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
    }

    @AfterEach fun tearDown() = unmockkAll()

    private suspend fun deliver() = runCatching {
        repo.submitPod(
            taskId = "t1", shipmentId = "s1", recipientName = "R",
            captureLat = 1.0, captureLng = 2.0, deliveryLat = 3.0, deliveryLng = 4.0,
            photoPath = null, signaturePath = null, otpCode = null,
            codCollectedCents = 50_000L, deviceTimestamp = "2026-12-24T00:00:00Z",
        )
    }

    private fun queuedValue(key: String) =
        Json.parseToJsonElement(queued.captured.payloadJson).jsonObject.getValue(key).jsonPrimitive.content

    private fun accepted() {
        coEvery { podApi.initiate(any()) } returns InitiatePodResponse(
            InitiatePodData(podId = "pod1", geofenceVerified = true, status = "draft")
        )
    }

    private fun assertKept(action: SyncAction) {
        assertEquals(action, queued.captured.action)
        assertEquals("50000", queuedValue("cashCollectedCents"))
        assertEquals("A", queuedValue("driverId"))
    }

    @Test fun `offline, the queued delivery keeps the cash, the driver and the address`() = runTest {
        coEvery { podApi.initiate(any()) } throws IOException("offline")

        deliver()

        assertKept(SyncAction.POD_SUBMIT)
        assertEquals("s1", queuedValue("shipmentId"))
        assertEquals("R", queuedValue("recipientName"))
        assertEquals("3.0", queuedValue("deliveryLat"))
        assertEquals("4.0", queuedValue("deliveryLng"))
    }

    @Test fun `a failed first upload keeps the confirmed cash`() = runTest {
        accepted()
        coEvery { podApi.submit(any(), any()) } throws IOException("dropped")

        deliver()

        assertKept(SyncAction.POD_SUBMIT)
    }

    @Test fun `a failed completion keeps the confirmed cash`() = runTest {
        accepted()
        coEvery { driverOpsApi.completeTask(any(), any()) } throws IOException("dropped")

        deliver()

        assertKept(SyncAction.TASK_COMPLETE)
        assertEquals("pod1", queuedValue("podId"))
    }

    @Test fun `cash is not taken without a signed-in driver`() = runTest {
        every { session.getDriverId() } returns null

        assertTrue(deliver().isFailure)

        coVerify(exactly = 0) { podDao.insert(any()) }
        coVerify(exactly = 0) { podApi.initiate(any()) }
    }
}
