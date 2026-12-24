package io.logisticos.driver.feature.delivery.data

import android.content.Context
import io.logisticos.driver.core.database.dao.PodDao
import io.logisticos.driver.core.database.dao.ShiftDao
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.PodEntity
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.InitiatePodData
import io.logisticos.driver.core.network.service.InitiatePodResponse
import io.logisticos.driver.core.network.service.PodApiService
import io.mockk.coEvery
import io.mockk.coVerifyOrder
import io.mockk.every
import io.mockk.just
import io.mockk.mockk
import io.mockk.mockkObject
import io.mockk.runs
import io.mockk.slot
import io.mockk.unmockkAll
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import java.io.IOException

/** The driver's cash confirmation has to outlive a send that does not happen. */
class DeliveryCashRepositoryTest {
    private val context: Context = mockk(relaxed = true)
    private val podDao: PodDao = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val repo = DeliveryRepository(
        context, mockk<TaskDao>(relaxed = true), podDao, mockk<ShiftDao>(relaxed = true),
        mockk<SyncQueueDao>(relaxed = true), mockk<DriverOpsApiService>(relaxed = true), podApi,
        mockk<OkHttpClient>(),
    )
    private val stored = slot<PodEntity>()

    @BeforeEach fun setUp() {
        coEvery { podDao.insert(capture(stored)) } returns Unit
        mockkObject(OutboundSyncWorker.Companion)
        every { OutboundSyncWorker.kickOnce(any()) } just runs
    }

    @AfterEach fun tearDown() = unmockkAll()

    private suspend fun deliver() = runCatching {
        repo.submitPod(
            taskId = "t1", shipmentId = "s1", recipientName = "R",
            captureLat = 1.0, captureLng = 2.0, deliveryLat = 1.0, deliveryLng = 2.0,
            photoPath = null, signaturePath = null, otpCode = null,
            codCollectedCents = 50_000L, deviceTimestamp = "2026-12-24T00:00:00Z",
        )
    }

    @Test fun `offline, the confirmed cash is stored before anything is sent`() = runTest {
        coEvery { podApi.initiate(any()) } throws IOException("offline")

        deliver()

        assertEquals(50_000L, stored.captured.codCollectedCents)
        coVerifyOrder {
            podDao.insert(any())
            podApi.initiate(any())
        }
    }

    @Test fun `a failed first upload keeps the confirmed cash`() = runTest {
        coEvery { podApi.initiate(any()) } returns InitiatePodResponse(
            InitiatePodData(podId = "pod1", geofenceVerified = true, status = "draft")
        )
        coEvery { podApi.submit(any(), any()) } throws IOException("dropped")

        deliver()

        assertEquals(50_000L, stored.captured.codCollectedCents)
    }
}
