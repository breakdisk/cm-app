package io.logisticos.driver.feature.pickup.data

import android.content.Context
import io.logisticos.driver.core.database.PickupPaymentSync
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.network.service.BoxPriceData
import io.logisticos.driver.core.network.service.BoxPriceRequest
import io.logisticos.driver.core.network.service.BoxPriceResponse
import io.logisticos.driver.core.network.service.InitiatePopData
import io.logisticos.driver.core.network.service.InitiatePopResponse
import io.logisticos.driver.core.network.service.PodApiService
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.mockk
import java.io.IOException
import kotlinx.coroutines.test.runTest
import okhttp3.OkHttpClient
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test
import retrofit2.HttpException
import retrofit2.Response

class PickupRepriceRepositoryTest {
    private val taskDao: TaskDao = mockk(relaxed = true)
    private val podApi: PodApiService = mockk(relaxed = true)
    private val repo = PickupRepository(
        mockk<Context>(), taskDao, mockk(), mockk(), podApi, mockk<OkHttpClient>(),
        mockk<PickupPaymentSync>(), mockk(),
    )

    private fun refusal(status: Int, code: String, message: String = "no") = HttpException(
        Response.error<Any>(status, """{"error":{"code":"$code","message":"$message"}}""".toResponseBody())
    )

    private fun opened() {
        coEvery { taskDao.getById("t1") } returns TaskEntity(
            id = "t1", shipmentId = "s1", taskType = TaskType.PICKUP, awb = "CM-PHL-B0000001X",
            recipientName = "", recipientPhone = "", address = "", status = TaskStatus.IN_PROGRESS,
            stopOrder = 1, syncedAt = null,
        )
        coEvery { podApi.initiatePop(any()) } returns
            InitiatePopResponse(InitiatePopData("pop-1", geofenceVerified = true, status = "draft"))
    }

    @Test
    fun `the agreed total is stored with the amount due`() = runTest {
        coEvery { podApi.boxPrice("pop-1", BoxPriceRequest(listOf("xl"), 70_000)) } returns
            BoxPriceResponse(BoxPriceData(70_000, "AED"))
        repo.agreeBoxPrice("t1", "pop-1", listOf("xl"), 70_000)
        coVerify { taskDao.setPickupPayment("t1", 70_000, "AED", false) }
    }

    @Test
    fun `an agreed new price stores what is due, not the total`() = runTest {
        coEvery { podApi.boxPrice("pop-1", BoxPriceRequest(listOf("xl"), 60_000)) } returns
            BoxPriceResponse(BoxPriceData(60_000, "AED", dueCents = 11_500, paidCents = 48_500))
        repo.agreeBoxPrice("t1", "pop-1", listOf("xl"), 60_000)
        coVerify { taskDao.setPickupPayment("t1", 11_500, "AED", true) }

        coEvery { podApi.boxPrice("pop-1", BoxPriceRequest(listOf("m"), 40_000)) } returns
            BoxPriceResponse(BoxPriceData(40_000, "AED", dueCents = 0, paidCents = 48_500))
        repo.agreeBoxPrice("t1", "pop-1", listOf("m"), 40_000)
        coVerify { taskDao.setPickupPayment("t1", 0, "AED", true) }
    }

    @Test
    fun `a refused agreement stores nothing`() = runTest {
        coEvery { podApi.boxPrice(any(), any()) } throws refusal(409, "PRICE_CHANGED")
        assertEquals(BoxPricing.PriceChanged, repo.agreeBoxPrice("t1", "pop-1", listOf("xl"), 70_000))
        coVerify(exactly = 0) { taskDao.setPickupPayment(any(), any(), any(), any()) }
    }

    @Test
    fun `refusals are told apart`() = runTest {
        opened()
        suspend fun answer(e: Exception): BoxPricing<BoxChoices> {
            coEvery { podApi.getBoxSizes("pop-1") } throws e
            return repo.boxSizes("t1", 1.0, 2.0, "2026-12-25T00:00:00Z")
        }
        assertEquals(BoxPricing.Unsupported, answer(refusal(404, "NOT_FOUND")))
        assertEquals(BoxPricing.NotRepriceable, answer(refusal(409, "NOT_REPRICEABLE")))
        assertEquals(BoxPricing.NotRepriceable, answer(refusal(409, "CONFLICT", "NOT_REPRICEABLE: paid online")))
        assertEquals(BoxPricing.Offline, answer(IOException("no route")))
        assertEquals(BoxPricing.Failed("Try later"), answer(refusal(503, "SERVICE_UNAVAILABLE", "Try later")))
    }
}
