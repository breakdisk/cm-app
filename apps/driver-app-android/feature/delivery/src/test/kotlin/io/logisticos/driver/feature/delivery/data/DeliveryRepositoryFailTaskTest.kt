package io.logisticos.driver.feature.delivery.data

import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.location.LatLng
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.FailTaskRequest
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.just
import io.mockk.mockk
import io.mockk.mockkObject
import io.mockk.runs
import io.mockk.slot
import io.mockk.unmockkAll
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import java.io.IOException
import java.time.Instant

class DeliveryRepositoryFailTaskTest {

    private val taskDao: TaskDao = mockk(relaxed = true)
    private val syncQueueDao: SyncQueueDao = mockk(relaxed = true)
    private val api: DriverOpsApiService = mockk(relaxed = true)
    private val location: LocationRepository = mockk()

    private val repo = DeliveryRepository(
        context = mockk(relaxed = true),
        taskDao = taskDao,
        podDao = mockk(relaxed = true),
        shiftDao = mockk(relaxed = true),
        syncQueueDao = syncQueueDao,
        sessionManager = mockk(relaxed = true),
        driverOpsApi = api,
        podApi = mockk(relaxed = true),
        r2HttpClient = mockk(relaxed = true),
        locationRepo = location,
    )

    @BeforeEach
    fun setUp() {
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
        val task: TaskEntity = mockk(relaxed = true)
        every { task.status } returns TaskStatus.IN_PROGRESS
        coEvery { taskDao.getById("t1") } returns task
    }

    @AfterEach
    fun tearDown() = unmockkAll()

    private fun sent(): FailTaskRequest {
        val bodies = mutableListOf<FailTaskRequest>()
        coVerify { api.failTask("t1", capture(bodies)) }
        return bodies.last()
    }

    private fun offline() = slot<SyncQueueEntity>().also { queued ->
        coEvery { api.failTask(any(), any()) } throws IOException("offline")
        coEvery { syncQueueDao.enqueue(capture(queued)) } returns 1L
    }

    private fun payload(item: SyncQueueEntity) = Json.parseToJsonElement(item.payloadJson).jsonObject

    @Test
    fun `sends the position and the time of confirming`() = runTest {
        coEvery { location.getFixNow() } returns LatLng(14.5, 121.0)
        val before = System.currentTimeMillis()

        repo.failTask("t1", "REFUSED")

        val body = sent()
        assertEquals(14.5, body.lat)
        assertEquals(121.0, body.lng)
        val at = Instant.parse(body.deviceTimestamp).toEpochMilli()
        assertTrue(at in before..System.currentTimeMillis())
    }

    @Test
    fun `an offline report queues the values it first sent`() = runTest {
        coEvery { location.getFixNow() } returns LatLng(14.5, 121.0)
        val queued = offline()

        repo.failTask("t1", "REFUSED")

        val stored = payload(queued.captured)
        assertEquals("14.5", stored["lat"]?.jsonPrimitive?.content)
        assertEquals("121.0", stored["lng"]?.jsonPrimitive?.content)
        assertEquals(sent().deviceTimestamp, stored["deviceTimestamp"]?.jsonPrimitive?.content)
        coVerify(exactly = 1) { location.getFixNow() }
    }

    @Test
    fun `no position never stops the report`() = runTest {
        val answers: List<suspend () -> LatLng?> = listOf(
            { null },
            { throw SecurityException("no permission") },
            { awaitCancellation() },
        )
        for (answer in answers) {
            coEvery { location.getFixNow() } coAnswers { answer() }
            val queued = offline()

            repo.failTask("t1", "REFUSED")

            val stored = payload(queued.captured)
            assertFalse("lat" in stored)
            assertTrue("deviceTimestamp" in stored)
            assertNull(sent().lat)
        }
    }

    @Test
    fun `leaving the screen while waiting for a position still sends the report`() = runTest {
        coEvery { location.getFixNow() } coAnswers { awaitCancellation() }

        val screen = launch { repo.failTask("t1", "REFUSED") }
        runCurrent()
        screen.cancelAndJoin()

        assertNull(sent().lat)
        coVerify(exactly = 1) { taskDao.updateStatus("t1", TaskStatus.FAILED) }
    }
}
