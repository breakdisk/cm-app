package io.logisticos.driver.feature.pickup.data

import android.content.Context
import dagger.hilt.android.qualifiers.ApplicationContext
import io.logisticos.driver.core.common.AwbServiceCode
import io.logisticos.driver.core.common.ImageCompressor
import io.logisticos.driver.core.common.TaskSyncBus
import io.logisticos.driver.core.database.PickupPaymentSync
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.database.worker.PickupRejection
import io.logisticos.driver.core.database.worker.reopenRefusedPickup
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.BoxPriceData
import io.logisticos.driver.core.network.service.BoxPriceRequest
import io.logisticos.driver.core.network.service.BoxSizesData
import io.logisticos.driver.core.network.service.CompleteTaskRequest
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.GetUploadUrlRequest
import io.logisticos.driver.core.network.service.InitiatePopRequest
import io.logisticos.driver.core.network.service.PodApiService
import io.logisticos.driver.core.network.service.SubmitPopRequest
import io.logisticos.driver.feature.delivery.domain.TaskStateMachine
import java.io.File
import java.io.IOException
import kotlin.coroutines.cancellation.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import retrofit2.HttpException
import javax.inject.Inject
import javax.inject.Named

/** The pickup cannot be completed as it stands; the message is for the driver. */
class PickupBlockedException(message: String) : Exception(message)

/** The server's answer about another box size. */
sealed interface BoxPricing<out T> {
    data class Ok<T>(val data: T) : BoxPricing<T>
    /** An older server: the action is not offered. */
    data object Unsupported : BoxPricing<Nothing>
    /** This booking is not one that can be priced again. */
    data object NotRepriceable : BoxPricing<Nothing>
    /** The price moved since it was shown: ask for it again. */
    data object PriceChanged : BoxPricing<Nothing>
    data object Offline : BoxPricing<Nothing>
    data class Failed(val message: String) : BoxPricing<Nothing>
}

/** The sizes of one pickup, with the proof they are asked under. */
data class BoxChoices(val popId: String, val sizes: BoxSizesData)

class PickupRepository @Inject constructor(
    @ApplicationContext private val context: Context,
    private val taskDao: TaskDao,
    private val syncQueueDao: SyncQueueDao,
    private val driverOpsApi: DriverOpsApiService,
    private val podApi: PodApiService,
    /** Dedicated client for R2 presigned PUT uploads — longer timeouts, no API interceptors. */
    @Named("r2_upload") private val r2HttpClient: OkHttpClient,
    private val paymentSync: PickupPaymentSync,
    private val sessionManager: SessionManager,
) {
    private companion object {
        /** How long the worker leaves a row to the inline attempt. */
        const val INLINE_HOLD_MS = 5L * 60 * 1_000
    }

    /** False when the server could not be asked what is due. */
    suspend fun refreshPickupPayment(taskId: String): Boolean {
        val task = taskDao.getById(taskId) ?: return false
        if (task.taskType != TaskType.PICKUP) return true
        return paymentSync.refresh(taskId, task.shipmentId)
    }

    /**
     * The sizes on offer at this pickup. The proof of pickup is opened first
     * (pod keeps one draft per driver, so confirming later finds the same one).
     */
    suspend fun boxSizes(taskId: String, captureLat: Double, captureLng: Double, deviceTimestamp: String): BoxPricing<BoxChoices> {
        val task = taskDao.getById(taskId) ?: return BoxPricing.Failed("This job is no longer on your list.")
        return pricing {
            val popId = podApi.initiatePop(
                InitiatePopRequest(
                    shipmentId      = task.shipmentId,
                    taskId          = taskId,
                    captureLat      = captureLat,
                    captureLng      = captureLng,
                    pickupLat       = task.lat,
                    pickupLng       = task.lng,
                    deviceTimestamp = deviceTimestamp,
                    serviceCode     = AwbServiceCode.wireValueFor(task.awb),
                )
            ).data.popId
            // Only this call's 404 says the server has no repricing.
            try {
                BoxChoices(popId, podApi.getBoxSizes(popId).data)
            } catch (e: HttpException) {
                if (e.code() == 404) throw NoBoxPricing() else throw e
            }
        }
    }

    suspend fun quoteBoxPrice(popId: String, sizeIds: List<String>): BoxPricing<BoxPriceData> =
        pricing { podApi.boxPrice(popId, BoxPriceRequest(sizeIds)).data }

    /**
     * Stores the price the customer agreed to on the server, and then what is
     * still due at it, so that is what gets collected and submitted.
     */
    suspend fun agreeBoxPrice(taskId: String, popId: String, sizeIds: List<String>, totalCents: Long): BoxPricing<BoxPriceData> =
        pricing {
            // Once the server has it, leaving the screen must not lose it here.
            withContext(NonCancellable) {
                val price = podApi.boxPrice(popId, BoxPriceRequest(sizeIds, totalCents)).data
                taskDao.setPickupPayment(
                    taskId, price.dueCents ?: price.totalCents, price.currency, (price.paidCents ?: 0) > 0,
                )
                price
            }
        }

    private class NoBoxPricing : Exception()

    private suspend fun <T> pricing(call: suspend () -> T): BoxPricing<T> = try {
        BoxPricing.Ok(call())
    } catch (e: CancellationException) {
        throw e
    } catch (e: NoBoxPricing) {
        BoxPricing.Unsupported
    } catch (e: HttpException) {
        val error = runCatching {
            Json.parseToJsonElement(e.response()!!.errorBody()!!.string()).jsonObject.getValue("error").jsonObject
        }.getOrNull()
        val code = error?.get("code")?.jsonPrimitive?.content
        val message = error?.get("message")?.jsonPrimitive?.content
        when {
            // The code is in the message where pod wraps a refusal of its own.
            e.code() == 409 && (code == "NOT_REPRICEABLE" || message?.contains("NOT_REPRICEABLE") == true) ->
                BoxPricing.NotRepriceable
            e.code() == 409 && (code == "PRICE_CHANGED" || message?.contains("PRICE_CHANGED") == true) ->
                BoxPricing.PriceChanged
            else -> BoxPricing.Failed(message ?: "The price could not be worked out. Try again.")
        }
    } catch (e: IOException) {
        BoxPricing.Offline
    } catch (e: Exception) {
        android.util.Log.w("PickupRepository", "box price: ${e.message}")
        BoxPricing.Failed("The price could not be worked out. Try again.")
    }

    private suspend fun leaveToWorker(rowId: Long) = withContext(NonCancellable) {
        syncQueueDao.release(rowId)
        OutboundSyncWorker.kickOnce(context)
    }

    private suspend fun hasQueuedPickup(taskId: String): Boolean =
        syncQueueDao.payloadsFor(SyncAction.POP_SUBMIT).any { payload ->
            runCatching { Json.parseToJsonElement(payload).jsonObject["taskId"]?.jsonPrimitive?.content }
                .getOrNull() == taskId
        }

    /** Why this pickup may not be completed with [cashCents] confirmed; null if it may. */
    private fun cashBlock(task: TaskEntity, cashCents: Long?): String? {
        val pickup = task.taskType == TaskType.PICKUP
        val due = task.pickupDueCents
        if (pickup && due == null &&
            AwbServiceCode.fromAwb(task.awb) == AwbServiceCode.BALIKBAYAN
        ) {
            return "Can't check whether this box is paid. Retry when you have signal."
        }
        val required = if (pickup && due != null && due > 0) due else null
        return if (cashCents == required) null
        else "Check the amount and confirm the cash before completing this pickup."
    }

    fun observeTask(taskId: String): Flow<TaskEntity?> = taskDao.getByIdAsFlow(taskId)

    /** Enqueue an item AND immediately kick a one-time worker so it ships
     *  within seconds of network return — not 15 min later on the next
     *  periodic tick. */
    private suspend fun enqueueAndKick(item: SyncQueueEntity) {
        syncQueueDao.enqueue(item)
        OutboundSyncWorker.kickOnce(context)
    }

    /**
     * Transitions task to IN_PROGRESS locally and on the backend.
     * Called when the pickup screen opens. Falls back to sync queue on network error.
     */
    suspend fun transitionToInProgress(taskId: String) {
        val task = taskDao.getById(taskId) ?: return
        if (!TaskStateMachine.canTransition(task.status, TaskStatus.IN_PROGRESS)) return
        taskDao.updateStatus(taskId, TaskStatus.IN_PROGRESS)
        try {
            driverOpsApi.startTask(taskId)
        } catch (e: Exception) {
            enqueueAndKick(
                SyncQueueEntity(
                    action = SyncAction.TASK_STATUS_UPDATE,
                    payloadJson = Json.encodeToString(
                        mapOf("taskId" to taskId, "status" to TaskStatus.IN_PROGRESS.name)
                    ),
                    createdAt = System.currentTimeMillis()
                )
            )
        }
    }

    /**
     * Completes a pickup task:
     *
     * 1. Queues the proof, then marks the task COMPLETED locally.
     * 2. Submits Proof of Pickup to the backend (POST /v1/pops → PUT /v1/pops/:id/submit).
     *    On failure or cancellation the queued row stays for the worker.
     * 3. Calls completeTask on the backend, once pod has accepted the proof.
     *
     * Throws [PickupBlockedException] when cash is due and not confirmed, or
     * when pod refuses the proof.
     *
     * @param scannedAwb   The barcode value actually scanned; if empty (auto-confirmed
     *                     UUID AWB), pass the task AWB string as the record value.
     * @param captureLat   Driver's latitude at moment of tap — use task lat as fallback.
     * @param captureLng   Driver's longitude at moment of tap — use task lng as fallback.
     * @param pickupLat    Pickup address latitude (task.lat) for geofence calculation.
     * @param pickupLng    Pickup address longitude (task.lng) for geofence calculation.
     * @param photoPath    Absolute path to the compressed parcel photo captured on the
     *                     pickup screen. Null when the driver skipped the photo step.
     *                     The file is compressed to ≤800 KB before POP submission.
     *                     Upload to the backend is enqueued in the sync queue so it
     *                     survives connectivity gaps.
     * @param deviceTimestamp ISO-8601 UTC string captured at the moment the driver taps
     *                     Confirm — used as the canonical chain-of-custody timestamp.
     */
    suspend fun confirmPickup(
        taskId: String,
        shipmentId: String,
        scannedAwb: String,
        captureLat: Double,
        captureLng: Double,
        pickupLat: Double,
        pickupLng: Double,
        photoPath: String?,
        deviceTimestamp: String,
        // AR dimensioning (VERIFY mode) — persisted on the POP for size / quantity /
        // anti-fraud audit. Null for manual / non-AR pickups.
        verifiedLengthCm: Double? = null,
        verifiedWidthCm: Double? = null,
        verifiedHeightCm: Double? = null,
        verifiedCbm: Double? = null,
        volumetricWeightKg: Double? = null,
        boxQuantity: Int? = null,
        dimensionIntegrity: String? = null,
        /** Cash the driver ticked as received, at the moment of confirming. */
        cashCollectedCents: Long? = null,
    ) {
        val task = taskDao.getById(taskId) ?: return
        // Before the state check, which returns quietly and would read as success.
        if (hasQueuedPickup(taskId)) {
            throw PickupBlockedException("This pickup is already confirmed and waiting to sync. Do not collect again.")
        }
        if (!TaskStateMachine.canTransition(task.status, TaskStatus.COMPLETED)) return
        cashBlock(task, cashCollectedCents)?.let { throw PickupBlockedException(it) }
        // A session can end while this screen is open. Cash without a name on it would
        // be charged to whoever signs in next.
        val driverId = sessionManager.getDriverId().orEmpty()
        if (cashCollectedCents != null && driverId.isBlank()) {
            throw PickupBlockedException("You are signed out. Sign in again, then confirm the cash.")
        }
        if (task.pickupRefusal != null) taskDao.setPickupRefusal(taskId, null)
        // The server requires `scanned_barcode` — use the task AWB when no
        // real scan happened (auto-confirmed UUID AWBs).
        val effectiveBarcode = scannedAwb.ifBlank { task.awb }
        // Billing track classification, read off the AWB the driver is holding.
        // Always derived from the task AWB rather than the scanned value: a
        // mis-scan must not be able to reclassify a Balikbayan box as standard
        // parcel. Falls back to "standard" for legacy/foreign tracking numbers.
        val serviceCode = AwbServiceCode.wireValueFor(task.awb)
        // ── 1. The queue row, before anything else ──────────────────────────
        // The cash confirmation must survive the app dying or the screen being
        // left mid-upload. Held back from the worker while we try inline.
        val row = SyncQueueEntity(
            action = SyncAction.POP_SUBMIT,
            payloadJson = Json.encodeToString(
                mapOf(
                    "taskId"          to taskId,
                    "shipmentId"      to shipmentId,
                    "scannedBarcode"  to effectiveBarcode,
                    "captureLat"      to captureLat.toString(),
                    "captureLng"      to captureLng.toString(),
                    "pickupLat"       to pickupLat.toString(),
                    "pickupLng"       to pickupLng.toString(),
                    "photoPath"       to (photoPath ?: ""),
                    "deviceTimestamp" to deviceTimestamp,
                    // Only this driver's session may send it.
                    "driverId"        to driverId,
                    // Carried through the offline path so a queued Balikbayan
                    // pickup still bills as Track A when it finally ships.
                    "serviceCode"     to serviceCode,
                    // AR dimensioning carried through the offline replay path.
                    "verifiedLengthCm"   to (verifiedLengthCm?.toString() ?: ""),
                    "verifiedWidthCm"    to (verifiedWidthCm?.toString() ?: ""),
                    "verifiedHeightCm"   to (verifiedHeightCm?.toString() ?: ""),
                    "verifiedCbm"        to (verifiedCbm?.toString() ?: ""),
                    "volumetricWeightKg" to (volumetricWeightKg?.toString() ?: ""),
                    "boxQuantity"        to (boxQuantity?.toString() ?: ""),
                    "dimensionIntegrity" to (dimensionIntegrity ?: ""),
                    // The amount confirmed now, not whatever is due at sync time.
                    "cashCollectedCents" to (cashCollectedCents?.toString() ?: ""),
                )
            ),
            createdAt = System.currentTimeMillis(),
            nextRetryAt = System.currentTimeMillis() + INLINE_HOLD_MS,
        )
        val rowId = withContext(NonCancellable) {
            val id = syncQueueDao.enqueue(row)
            // Unsynced until the server has the completion, so a re-sync keeps it done.
            taskDao.updateStatusWithSync(taskId, TaskStatus.COMPLETED, isSynced = false)
            id
        }
        // Optimistic hide: drop the task card immediately on the home screen.
        // HomeViewModel filters out IDs in TaskSyncBus.locallyCompletedIds so
        // the card disappears without waiting for the next server poll.
        TaskSyncBus.markLocallyCompleted(taskId)

        var popId: String? = null
        try {
            // ── Compress pickup photo if captured ───────────────────────────
            // Compress before POP submission so the file is always ≤800 KB on disk.
            // Non-fatal: a compress failure must not block the task from completing.
            val compressedPhotoPath: String? = photoPath?.let { path ->
                runCatching {
                    val file = File(path).takeIf { it.exists() } ?: return@let null
                    withContext(Dispatchers.IO) { ImageCompressor.compressToFile(file) }
                    path
                }.getOrNull()
            }

            // ── 2. Proof of Pickup ──────────────────────────────────────────
            val popResp = podApi.initiatePop(
                InitiatePopRequest(
                    shipmentId      = shipmentId,
                    taskId          = taskId,
                    captureLat      = captureLat,
                    captureLng      = captureLng,
                    pickupLat       = pickupLat,
                    pickupLng       = pickupLng,
                    deviceTimestamp = deviceTimestamp,
                    serviceCode     = serviceCode,
                )
            )
            popId = popResp.data.popId
            val id = popResp.data.popId

            // ── Upload pickup photo to R2 if captured ───────────────────────
            // Uses the same presigned-URL flow as delivery POD photos.
            // Failure is non-fatal for the POP record (photo is optional) but
            // we log it so ops can investigate missing pickup evidence.
            var photoS3Key: String? = null
            var photoSizeBytes: Long? = null
            val photoFile = compressedPhotoPath?.let { File(it).takeIf { f -> f.exists() } }
            if (photoFile != null) {
                try {
                    val contentType = "image/jpeg"
                    val uploadResp = podApi.getPopUploadUrl(id, GetUploadUrlRequest(contentType))
                    withContext(Dispatchers.IO) {
                        val photoBytes = photoFile.readBytes()
                        val reqBuilder = Request.Builder()
                            .url(uploadResp.data.uploadUrl)
                            .put(photoBytes.toRequestBody(contentType.toMediaType()))
                        uploadResp.data.uploadHeaders.forEach { (k, v) -> reqBuilder.addHeader(k, v) }
                        val putResponse = r2HttpClient.newCall(reqBuilder.build()).execute()
                        if (!putResponse.isSuccessful) {
                            val body = try { putResponse.body?.string() ?: "empty" } catch (e: Exception) { "unreadable" }
                            android.util.Log.e("PickupRepository", "R2 POP photo PUT ${putResponse.code}: $body")
                        } else {
                            putResponse.close()
                            photoS3Key = uploadResp.data.s3Key
                            photoSizeBytes = photoFile.length()
                            android.util.Log.d("PickupRepository", "POP photo uploaded: ${uploadResp.data.s3Key}")
                        }
                    }
                } catch (e: Exception) {
                    android.util.Log.w("PickupRepository", "POP photo upload failed — non-fatal: ${e.message}")
                }
            }

            podApi.submitPop(
                id,
                SubmitPopRequest(
                    scannedBarcode     = effectiveBarcode,
                    deviceTimestamp    = deviceTimestamp,
                    photoS3Key         = photoS3Key,
                    photoSizeBytes     = photoSizeBytes,
                    verifiedLengthCm   = verifiedLengthCm,
                    verifiedWidthCm    = verifiedWidthCm,
                    verifiedHeightCm   = verifiedHeightCm,
                    verifiedCbm        = verifiedCbm,
                    volumetricWeightKg = volumetricWeightKg,
                    boxQuantity        = boxQuantity,
                    dimensionIntegrity = dimensionIntegrity,
                    cashCollectedCents = cashCollectedCents,
                )
            )
            android.util.Log.d(
                "PickupRepository",
                "POP submitted inline: pop_id=$id " +
                "geofence=${popResp.data.geofenceVerified} " +
                "out_of_bounds=${popResp.data.outOfBoundsHandover} " +
                "has_photo=${photoS3Key != null}"
            )
        } catch (e: Exception) {
            when (val rejection = (e as? HttpException)?.let { PickupRejection.of(it) }) {
                is PickupRejection.Refused -> {
                    withContext(NonCancellable) {
                        taskDao.reopenRefusedPickup(taskId, rejection.reason)
                        syncQueueDao.remove(rowId)
                    }
                    throw PickupBlockedException(rejection.reason)
                }
                // The worker got there first: carry on to completion.
                PickupRejection.AlreadySubmitted -> Unit
                null -> {
                    android.util.Log.w("PickupRepository", "POP inline failed — left queued: ${e.message}")
                    leaveToWorker(rowId)
                    if (e is CancellationException) throw e
                    return
                }
            }
        }

        // ── 3. Task completion ──────────────────────────────────────────────
        // Only once pod has accepted the proof: it may still refuse a queued one
        // (an unpaid box). The row goes once the completion is sent or queued.
        // If the worker ran the row too, driver-ops answers 422 to the second
        // completion and TASK_COMPLETE reads that as done.
        val acceptedId = popId ?: return leaveToWorker(rowId)
        try {
            try {
                driverOpsApi.completeTask(taskId, CompleteTaskRequest(popId = acceptedId))
                taskDao.markSynced(taskId)
                // Backend marked the pickup task complete — refresh Home's task
                // list so the card drops immediately instead of after the 30s poll.
                TaskSyncBus.requestSync()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                android.util.Log.w("PickupRepository", "completeTask failed, queuing TASK_COMPLETE: ${e.message}")
                enqueueAndKick(
                    SyncQueueEntity(
                        action = SyncAction.TASK_COMPLETE,
                        payloadJson = Json.encodeToString(
                            mapOf("taskId" to taskId, "popId" to acceptedId)
                        ),
                        createdAt = System.currentTimeMillis(),
                    )
                )
            }
            syncQueueDao.remove(rowId)
        } catch (e: CancellationException) {
            leaveToWorker(rowId)
            throw e
        }
    }
}
