package io.logisticos.driver.core.database

import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.network.service.PickupPaymentData
import io.logisticos.driver.core.network.service.PickupPaymentResponse
import io.logisticos.driver.core.network.service.PodApiService
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.mockk
import kotlinx.coroutines.test.runTest
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import retrofit2.HttpException
import retrofit2.Response

class PickupPaymentSyncTest {
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val podApi: PodApiService = mockk()
    private val sync = PickupPaymentSync(taskDao, podApi)

    private fun stored(due: Long?) {
        coEvery { taskDao.getById("t1") } returns TaskEntity(
            id = "t1", awb = "", recipientName = "", recipientPhone = "", address = "",
            status = TaskStatus.ASSIGNED, stopOrder = 1, syncedAt = null, pickupDueCents = due,
        )
    }

    private fun answers(data: PickupPaymentData) {
        coEvery { podApi.getPickupPayment("s1") } returns PickupPaymentResponse(data)
    }

    private fun fails(code: Int) {
        coEvery { podApi.getPickupPayment("s1") } throws
            HttpException(Response.error<Any>(code, "{}".toResponseBody()))
    }

    @Test
    fun `an amount due is kept for offline use`() = runTest {
        stored(null)
        answers(PickupPaymentData(dueCents = 50_000, currency = "AED"))
        assertTrue(sync.refresh("t1", "s1"))
        coVerify { taskDao.setPickupPayment("t1", 50_000, "AED", false) }
    }

    @Test
    fun `paid online is kept`() = runTest {
        stored(50_000)
        answers(PickupPaymentData(dueCents = 0, paidOnline = true))
        assertTrue(sync.refresh("t1", "s1"))
        coVerify { taskDao.setPickupPayment("t1", 0, "PHP", true) }
    }

    @Test
    fun `an older server means nothing to collect`() = runTest {
        stored(null)
        fails(404)
        assertTrue(sync.refresh("t1", "s1"))
        coVerify { taskDao.setPickupPayment("t1", 0, null, false) }
        answers(PickupPaymentData(dueCents = null))
        assertTrue(sync.refresh("t1", "s1"))
    }

    @Test
    fun `a later real amount replaces a stored nothing-to-collect`() = runTest {
        stored(0)
        answers(PickupPaymentData(dueCents = 50_000))
        sync.refresh("t1", "s1")
        coVerify { taskDao.setPickupPayment("t1", 50_000, "PHP", false) }
    }

    @Test
    fun `404 or null never wipes an amount already known`() = runTest {
        stored(50_000)
        fails(404)
        sync.refresh("t1", "s1")
        answers(PickupPaymentData(dueCents = null))
        sync.refresh("t1", "s1")
        coVerify(exactly = 0) { taskDao.setPickupPayment(any(), any(), any(), any()) }
    }

    @Test
    fun `an outage leaves the answer unknown`() = runTest {
        stored(null)
        fails(503)
        assertFalse(sync.refresh("t1", "s1"))
        coEvery { podApi.getPickupPayment("s1") } throws java.io.IOException("offline")
        assertFalse(sync.refresh("t1", "s1"))
        coVerify(exactly = 0) { taskDao.setPickupPayment(any(), any(), any(), any()) }
    }
}
