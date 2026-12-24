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
import io.mockk.unmockkAll
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flowOf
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
    private val queue = FakeQueue()
    private val repo = DeliveryRepository(
        context, mockk<TaskDao>(relaxed = true), podDao, mockk<ShiftDao>(relaxed = true),
        queue, session, driverOpsApi, podApi,
        mockk<OkHttpClient>(), mockk(relaxed = true),
    )

    @BeforeEach fun setUp() {
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
    }

    @AfterEach fun tearDown() = unmockkAll()

    private suspend fun deliver(cents: Long = 50_000L) = runCatching {
        repo.submitPod(
            taskId = "t1", shipmentId = "s1", recipientName = "R",
            captureLat = 1.0, captureLng = 2.0, deliveryLat = 3.0, deliveryLng = 4.0,
            photoPath = null, signaturePath = null, otpCode = null,
            codCollectedCents = cents, deviceTimestamp = "2026-12-24T00:00:00Z",
        )
    }

    private fun queuedValue(key: String, row: SyncQueueEntity = queue.rows.single()) =
        Json.parseToJsonElement(row.payloadJson).jsonObject.getValue(key).jsonPrimitive.content

    private fun accepted() {
        coEvery { podApi.initiate(any()) } returns InitiatePodResponse(
            InitiatePodData(podId = "pod1", geofenceVerified = true, status = "draft")
        )
    }

    private fun assertKept(action: SyncAction) {
        assertEquals(action, queue.rows.single().action)
        assertEquals(0L, queue.rows.single().nextRetryAt) // due now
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

    @Test fun `the entry is there, held back, while the first attempt runs`() = runTest {
        accepted()
        coEvery { podApi.submit(any(), any()) } answers {
            assertEquals("50000", queuedValue("cashCollectedCents"))
            assertTrue(queue.rows.single().nextRetryAt > System.currentTimeMillis())
            mockk(relaxed = true)
        }

        assertTrue(deliver().isSuccess)

        coVerify(exactly = 1) { podApi.submit(any(), any()) }
        assertTrue(queue.rows.isEmpty())
    }

    @Test fun `confirming again replaces the amount, and only this driver's`() = runTest {
        coEvery { podApi.initiate(any()) } throws IOException("offline")
        every { session.getDriverId() } returns "B"
        deliver(10_000L)
        every { session.getDriverId() } returns "A"
        queue.enqueue(SyncQueueEntity(action = SyncAction.POD_SUBMIT, payloadJson = """{"taskId":"t1"}""", createdAt = 0L))
        queue.enqueue(SyncQueueEntity(action = SyncAction.POD_SUBMIT, payloadJson = """{"taskId":"t2"}""", createdAt = 0L))

        deliver(50_000L)
        deliver(30_000L)

        val amounts = queue.rows.filter { queuedValue("taskId", it) == "t1" }
            .associate { queuedValue("driverId", it) to queuedValue("cashCollectedCents", it) }
        assertEquals(mapOf("B" to "10000", "A" to "30000"), amounts)
        assertEquals(3, queue.rows.size)
    }

    @Test fun `cash is not taken without a signed-in driver`() = runTest {
        every { session.getDriverId() } returns null

        assertTrue(deliver().isFailure)

        assertTrue(queue.rows.isEmpty())
        coVerify(exactly = 0) { podDao.insert(any()) }
        coVerify(exactly = 0) { podApi.initiate(any()) }
    }
}

/** The queue table; [replaceDelivery] is the real one. */
private class FakeQueue : SyncQueueDao {
    val rows = mutableListOf<SyncQueueEntity>()
    private var lastId = 0L
    private fun update(id: Long, change: (SyncQueueEntity) -> SyncQueueEntity) =
        rows.replaceAll { if (it.id == id) change(it) else it }

    override suspend fun enqueue(item: SyncQueueEntity) = (++lastId).also { rows += item.copy(id = it) }
    override suspend fun getPendingItems(now: Long) = rows.filter { it.nextRetryAt <= now }
    override suspend fun payloadsFor(action: SyncAction) = itemsFor(action).map { it.payloadJson }
    override suspend fun itemsFor(action: SyncAction) = rows.filter { it.action == action }
    override suspend fun release(id: Long) = update(id) { it.copy(nextRetryAt = 0) }
    override suspend fun defer(id: Long, until: Long) = update(id) { it.copy(nextRetryAt = until) }
    override suspend fun remove(id: Long) { rows.removeAll { it.id == id } }
    override suspend fun markFailed(id: Long, error: String, nextRetry: Long) = update(id) { it.copy(nextRetryAt = nextRetry) }
    override fun getPendingCount(): Flow<Int> = flowOf(rows.size)
    override fun observeItems(): Flow<List<SyncQueueEntity>> = flowOf(rows)
    override suspend fun resetAllBackoff() = rows.replaceAll { it.copy(nextRetryAt = 0) }
}
