package io.logisticos.driver.core.database.worker

import io.logisticos.driver.core.common.TaskSyncBus
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.TaskStatus
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import retrofit2.HttpException

/** A 422 from pod on a proof of pickup: retrying the same request cannot help. */
sealed interface PickupRejection {
    /** An earlier attempt got through and only its answer was lost. */
    data object AlreadySubmitted : PickupRejection
    data class Refused(val reason: String) : PickupRejection

    companion object {
        /** Null for anything worth retrying. */
        fun of(e: HttpException): PickupRejection? {
            if (e.code() != 422) return null
            val message = runCatching {
                Json.parseToJsonElement(e.response()!!.errorBody()!!.string())
                    .jsonObject.getValue("error").jsonObject.getValue("message").jsonPrimitive.contentOrNull
            }.getOrNull()
                ?.removePrefix("Business rule violation: ")
                ?.removePrefix("Validation failed: ")
            if (message?.contains("already been submitted") == true) return AlreadySubmitted
            return Refused(message ?: "The server refused this pickup")
        }
    }
}

/** Puts a refused pickup back in the driver's list, with the reason on it. */
suspend fun TaskDao.reopenRefusedPickup(taskId: String, reason: String) {
    updateStatus(taskId, TaskStatus.IN_PROGRESS)
    setPickupRefusal(taskId, reason)
    TaskSyncBus.clearLocallyCompleted(taskId)
    TaskSyncBus.requestSync()
}
