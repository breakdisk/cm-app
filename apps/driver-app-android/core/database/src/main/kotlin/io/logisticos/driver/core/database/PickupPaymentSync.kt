package io.logisticos.driver.core.database

import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.network.service.PodApiService
import retrofit2.HttpException
import javax.inject.Inject
import kotlin.coroutines.cancellation.CancellationException

/**
 * Keeps the server's answer to "what must the driver collect here" on the task,
 * so the pickup screen has it without signal.
 */
class PickupPaymentSync @Inject constructor(
    private val taskDao: TaskDao,
    private val podApi: PodApiService,
) {
    /** False when the server could not be asked; the stored answer stands. */
    suspend fun refresh(taskId: String, shipmentId: String): Boolean {
        val data = try {
            podApi.getPickupPayment(shipmentId).data
        } catch (e: CancellationException) {
            throw e
        } catch (e: HttpException) {
            // 404: a server without the route.
            if (e.code() != 404) return false
            null
        } catch (e: Exception) {
            return false
        }
        val due = data?.dueCents
        if (data != null && due != null) {
            taskDao.setPickupPayment(taskId, due, data.currency, data.paidOnline)
        } else if (taskDao.getById(taskId)?.pickupDueCents == null) {
            // "Cannot tell" only fills a blank: it never wipes an amount already known.
            taskDao.setPickupPayment(taskId, 0, null, false)
        }
        return true
    }
}
