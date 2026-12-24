package io.logisticos.driver.core.database.worker

import android.content.Context
import androidx.hilt.work.HiltWorker
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dagger.assisted.Assisted
import dagger.assisted.AssistedInject
import io.logisticos.driver.core.common.AwbServiceCode
import io.logisticos.driver.core.common.ImageCompressor
import io.logisticos.driver.core.common.TaskSyncBus
import io.logisticos.driver.core.database.dao.LocationBreadcrumbDao
import io.logisticos.driver.core.database.dao.PodDao
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import android.util.Base64
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.AttachPhotoRequest
import io.logisticos.driver.core.network.service.AttachSignatureRequest
import io.logisticos.driver.core.network.service.BulkLocationRequest
import io.logisticos.driver.core.network.service.CompleteTaskRequest
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.HubOpsApiService
import io.logisticos.driver.core.network.service.RecordScanRequest
import io.logisticos.driver.core.network.service.FailTaskRequest
import io.logisticos.driver.core.network.service.GetUploadUrlRequest
import io.logisticos.driver.core.network.service.InitiatePopRequest
import io.logisticos.driver.core.network.service.InitiatePodRequest
import io.logisticos.driver.core.network.service.LocationBreadcrumb
import io.logisticos.driver.core.network.service.PodApiService
import io.logisticos.driver.core.network.service.SubmitPopRequest
import io.logisticos.driver.core.network.service.SubmitPodRequest
import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.File
import java.util.concurrent.TimeUnit

@HiltWorker
class OutboundSyncWorker @AssistedInject constructor(
    @Assisted context: Context,
    @Assisted workerParams: WorkerParameters,
    private val syncQueueDao: SyncQueueDao,
    private val podDao: PodDao,
    private val taskDao: TaskDao,
    private val locationDao: LocationBreadcrumbDao,
    private val driverOpsApi: DriverOpsApiService,
    private val podApi: PodApiService,
    private val hubOpsApi: HubOpsApiService,
    private val okHttpClient: OkHttpClient,
    private val sessionManager: SessionManager,
) : CoroutineWorker(context, workerParams) {

    override suspend fun doWork(): Result {
        // Guard: skip all network calls if the user is not logged in.
        // Without this, the worker floods the server with unauthenticated 401
        // requests after logout — saturating the OkHttp connection pool and
        // blocking the OTP send coroutine on the login screen from getting a
        // connection slot. Queued items remain in the DB and will be retried
        // automatically the next time the user logs in and the periodic
        // 15-minute worker fires (or the next kickOnce from a fresh enqueue).
        if (!sessionManager.isLoggedIn()) {
            android.util.Log.d("OutboundSyncWorker", "No active session — skipping sync, items remain queued")
            return Result.success()
        }
        val pending = syncQueueDao.getPendingItems(System.currentTimeMillis())
        var failed = 0
        pending.forEach { item ->
            try {
                if (isAnotherDrivers(item)) {
                    // Kept for its driver; deferred so it cannot fill the page.
                    syncQueueDao.defer(item.id, System.currentTimeMillis() + OTHER_DRIVER_DEFER_MS)
                    return@forEach
                }
                processItem(item)
                syncQueueDao.remove(item.id)
            } catch (e: Exception) {
                failed++
                val backoffMs = minOf(1000L shl minOf(item.retryCount, 8), 300_000L)
                syncQueueDao.markFailed(item.id, e.message ?: "unknown", System.currentTimeMillis() + backoffMs)
            }
        }

        // Report failure to WorkManager so the one-shot request's exponential
        // backoff (kickOnce) actually engages. Returning success unconditionally
        // meant a failed item was never retried by WorkManager at all — recovery
        // fell through to the 15-minute periodic tick, which made the per-item
        // backoff computed above meaningless for anything under 15 minutes and
        // defeated the "ships within seconds of network return" design.
        return if (failed > 0) {
            android.util.Log.d(
                "OutboundSyncWorker",
                "$failed/${pending.size} queue items failed — requesting WorkManager retry"
            )
            Result.retry()
        } else {
            Result.success()
        }
    }

    /**
     * Age after which a queue item is abandoned.
     *
     * An item this old has outlived any realistic connectivity gap; the backend
     * has almost certainly auto-cancelled the task, and continuing to replay it
     * every 5 minutes forever just burns battery and hides the failure from the
     * driver. Matches the existing TASK_COMPLETE cap.
     */
    private fun isExpired(item: SyncQueueEntity): Boolean =
        item.createdAt < System.currentTimeMillis() - EXPIRY_MS

    /** A proof is charged to whoever's token sends it. An expired one without
     *  cash is left to processItem, which only discards it. */
    private fun isAnotherDrivers(item: SyncQueueEntity): Boolean {
        if (item.action !in DRIVER_BOUND) return false
        val payload = runCatching { Json.parseToJsonElement(item.payloadJson).jsonObject }.getOrNull()
        val driver = payload?.get("driverId")?.jsonPrimitive?.contentOrNull
        if (driver.isNullOrBlank() || driver == sessionManager.getDriverId()) return false
        // By completion the server has the cash, so that one may expire.
        return !isExpired(item) ||
            (item.action != SyncAction.TASK_COMPLETE && payload.text("cashCollectedCents") != null)
    }

    private fun JsonObject.text(key: String): String? =
        this[key]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }

    /** Runs [step] unless an earlier attempt got through and only its answer was lost. */
    private suspend fun unlessSubmitted(step: suspend () -> Unit) {
        try {
            step()
        } catch (e: retrofit2.HttpException) {
            if (PickupRejection.of(e) != PickupRejection.AlreadySubmitted) throw e
        }
    }

    private suspend fun processItem(item: SyncQueueEntity) {
        val payload = runCatching { Json.parseToJsonElement(item.payloadJson).jsonObject }.getOrNull()
        if (payload == null) {
            syncQueueDao.remove(item.id) // malformed JSON — discard permanently
            return
        }
        when (item.action) {
            SyncAction.TASK_STATUS_UPDATE -> {
                val taskId = payload["taskId"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                val status = payload["status"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                val reason = payload["reason"]?.jsonPrimitive?.contentOrNull

                when (status.uppercase()) {
                    "IN_PROGRESS" -> {
                        try {
                            driverOpsApi.startTask(taskId)
                        } catch (e: retrofit2.HttpException) {
                            if (e.code() == 422 || e.code() == 409) {
                                // Task already transitioned past IN_PROGRESS on the server
                                // (a later COMPLETED or POP_SUBMIT was processed first).
                                // This stale item is safe to discard — the task is in a valid state.
                                android.util.Log.d(
                                    "OutboundSyncWorker",
                                    "startTask $taskId → ${e.code()} (already transitioned) — discarding stale IN_PROGRESS"
                                )
                                syncQueueDao.remove(item.id)
                                return
                            }
                            throw e
                        }
                    }
                    "COMPLETED"   -> {
                        val podId = payload["podId"]?.jsonPrimitive?.contentOrNull
                        val popId = payload["popId"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
                        try {
                            driverOpsApi.completeTask(taskId, CompleteTaskRequest(podId = podId, popId = popId))
                        } catch (e: retrofit2.HttpException) {
                            if (e.code() == 422 || e.code() == 409) {
                                // Task already in a valid/terminal state — POD/POP event already
                                // advanced tracking. Discard to stop the retry loop.
                                android.util.Log.d("OutboundSyncWorker", "completeTask (COMPLETED) $taskId → ${e.code()} already done — discarding")
                                syncQueueDao.remove(item.id)
                                return
                            }
                            throw e
                        }
                        TaskSyncBus.requestSync()  // backend now excludes this task — refresh Home
                    }
                    "FAILED"      -> {
                        // The values stored at confirmation, never the position now.
                        // Entries from older app versions have none; their queueing
                        // time stops the server dating them to this sync.
                        driverOpsApi.failTask(
                            taskId,
                            FailTaskRequest(
                                reason = reason ?: "unknown",
                                lat = payload["lat"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull(),
                                lng = payload["lng"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull(),
                                deviceTimestamp = payload["deviceTimestamp"]?.jsonPrimitive?.contentOrNull
                                    ?: DateTimeFormatter.ISO_OFFSET_DATE_TIME.format(
                                        Instant.ofEpochMilli(item.createdAt).atOffset(ZoneOffset.UTC)
                                    ),
                            )
                        )
                    }
                    else -> syncQueueDao.remove(item.id)
                }
            }

            SyncAction.POD_SUBMIT -> {
                val taskId = payload["taskId"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                // Stop replaying evidence the backend will no longer accept, and
                // surface it locally so the driver knows to contact support rather
                // than assuming the delivery synced. Never for one holding cash: it
                // is the only record the driver took it.
                val cashCents = payload.text("cashCollectedCents")?.toLongOrNull()
                if (isExpired(item) && cashCents == null) {
                    android.util.Log.w(
                        "OutboundSyncWorker",
                        "POD_SUBMIT for $taskId exceeded the ${EXPIRY_MS / 86_400_000}-day retry window — abandoning"
                    )
                    taskDao.markSyncFailed(taskId)
                    syncQueueDao.remove(item.id)
                    return
                }
                val pod = podDao.getForTask(taskId) ?: run {
                    syncQueueDao.remove(item.id); return
                }
                // Carried in the entry: the task row goes when another driver signs in.
                // Entries from older app versions have only the row.
                val task = taskDao.getById(taskId)
                val shipmentId = payload.text("shipmentId") ?: task?.shipmentId ?: run {
                    syncQueueDao.remove(item.id); return
                }
                val deliveryLat = payload.text("deliveryLat")?.toDoubleOrNull() ?: task?.lat ?: 0.0
                val deliveryLng = payload.text("deliveryLng")?.toDoubleOrNull() ?: task?.lng ?: 0.0

                val photoFile = pod.photoPath?.let { File(it).takeIf { f -> f.exists() } }
                val sigFile   = pod.signaturePath?.let { File(it).takeIf { f -> f.exists() } }

                // 1. Initiate — requires_* flags reflect what evidence is actually on disk.
                //    Pickup tasks have no signature; photos are optional on both task types.
                //    Setting these correctly prevents "POD incomplete" on submit.
                //
                //    Capture position comes from the stored POD row (the driver's GPS at
                //    the original capture moment), NOT from the task. Only rows written
                //    before the capture columns existed fall back to the task coordinates,
                //    and that fallback makes the geofence a self-comparison — logged below
                //    so those legacy replays are distinguishable from genuine 0 m readings.
                val hasStoredFix = pod.captureLat != null && pod.captureLng != null
                if (!hasStoredFix) {
                    android.util.Log.w(
                        "OutboundSyncWorker",
                        "POD $taskId has no stored capture position (pre-migration row) — " +
                        "replaying with delivery coords; geofence result is not meaningful"
                    )
                }
                val initiateResp = podApi.initiate(
                    InitiatePodRequest(
                        shipmentId        = shipmentId,
                        taskId            = taskId,
                        recipientName     = payload.text("recipientName") ?: task?.recipientName.orEmpty(),
                        captureLat        = pod.captureLat ?: deliveryLat,
                        captureLng        = pod.captureLng ?: deliveryLng,
                        deliveryLat       = deliveryLat,
                        deliveryLng       = deliveryLng,
                        requiresPhoto     = photoFile != null,
                        requiresSignature = sigFile != null,
                        // Preserved from the original capture moment. Without this the
                        // server would stamp the POD with sync time, putting the SLA off
                        // by the entire length of the offline gap.
                        deviceTimestamp   = pod.deviceTimestamp,
                    )
                )
                val podId = initiateResp.data.podId

                unlessSubmitted {
                    // 2. Upload photo via presigned R2 URL if the file is available.
                    //    Compress to ≤800 KB JPEG before upload to stay within Cloudflare
                    //    R2 body limits and keep downstream OCR/display snappy.
                    //    Runs on IO because ImageCompressor and OkHttp are both blocking.
                    if (photoFile != null) {
                        val contentType = "image/jpeg"

                        val uploadResp = podApi.getUploadUrl(podId, GetUploadUrlRequest(contentType))
                        val presignedUrl = uploadResp.data.uploadUrl
                        val s3Key = uploadResp.data.s3Key
                        val requiredHeaders = uploadResp.data.uploadHeaders

                        withContext(Dispatchers.IO) {
                            // Compress in-place before reading bytes for upload.
                            // If the file is already ≤800 KB this is still a fast no-op
                            // (BitmapFactory decode + single-pass compress at quality 85).
                            ImageCompressor.compressToFile(photoFile)

                            val photoBytes = photoFile.readBytes()
                            android.util.Log.d(
                                "OutboundSyncWorker",
                                "Photo compressed: ${photoBytes.size / 1024} KB (limit ${ImageCompressor.MAX_SIZE_BYTES / 1024} KB)"
                            )

                            val reqBuilder = Request.Builder()
                                .url(presignedUrl)
                                .put(photoBytes.toRequestBody(contentType.toMediaType()))
                            // Add any headers the backend says must accompany the presigned PUT.
                            // For R2 presigned URLs the backend returns only headers that are
                            // genuinely signed (in X-Amz-SignedHeaders). An empty map is valid —
                            // the presigned URL itself carries the UNSIGNED-PAYLOAD indicator and
                            // R2 does not require x-amz-content-sha256 as a separate header when
                            // the URL is already signed correctly with the right 32-char R2 key.
                            requiredHeaders.forEach { (k, v) -> reqBuilder.addHeader(k, v) }
                            val putResponse = okHttpClient.newCall(reqBuilder.build()).execute()
                            if (!putResponse.isSuccessful) {
                                val body = try { putResponse.body?.string() ?: "empty" } catch (e: Exception) { "unreadable" }
                                android.util.Log.e("OutboundSyncWorker", "R2 PUT ${putResponse.code}: $body")
                                error("R2 photo upload failed: ${putResponse.code}: $body")
                            }
                            putResponse.close()
                        }

                        podApi.attachPhoto(podId, AttachPhotoRequest(
                            s3Key       = s3Key,
                            contentType = contentType,
                            sizeBytes   = photoFile.length(),
                        ))
                        android.util.Log.d("OutboundSyncWorker", "Photo uploaded: $s3Key")
                    }

                    // 3. Attach signature if available
                    if (sigFile != null) {
                        val base64 = Base64.encodeToString(sigFile.readBytes(), Base64.NO_WRAP)
                        podApi.attachSignature(podId, AttachSignatureRequest(base64))
                    }

                    // 4. Submit POD
                    if (task?.isCod == true && cashCents == null) {
                        android.util.Log.w("OutboundSyncWorker", "COD task $taskId has no confirmed amount stored; none sent")
                    }
                    podApi.submit(
                        podId,
                        SubmitPodRequest(
                            codCollectedCents = cashCents,
                            otpCode         = pod.otpToken,
                            deviceTimestamp = pod.deviceTimestamp,
                            customerPhone   = payload.text("customerPhone") ?: task?.recipientPhone.orEmpty(),
                        )
                    )
                }

                // 4c. Flush offline GPS breadcrumbs accumulated since last sync.
                //     Runs right after POD submit so chain-of-custody telemetry
                //     reaches the server before the task is marked complete.
                //     Non-fatal: a failed flush must never roll back the POD —
                //     the breadcrumbs remain in the local DB and will be retried
                //     on the next periodic worker tick.
                try {
                    val crumbs = locationDao.getUnsynced()
                    if (crumbs.isNotEmpty()) {
                        val bulk = BulkLocationRequest(crumbs.map { c ->
                            LocationBreadcrumb(
                                lat        = c.lat,
                                lng        = c.lng,
                                accuracyM  = c.accuracy,
                                speedKmh   = c.speedMps * 3.6f,
                                heading    = c.bearing,
                                recordedAt = DateTimeFormatter.ISO_INSTANT
                                    .format(Instant.ofEpochMilli(c.timestamp)),
                            )
                        })
                        driverOpsApi.bulkUpdateLocation(bulk)
                        locationDao.markSynced(crumbs.map { it.id })
                        android.util.Log.d(
                            "OutboundSyncWorker",
                            "GPS flush: ${crumbs.size} breadcrumbs sent"
                        )
                    }
                } catch (e: Exception) {
                    android.util.Log.w(
                        "OutboundSyncWorker",
                        "GPS breadcrumb flush failed — non-fatal: ${e.message}"
                    )
                }

                // 4b. Mark POD as synced now that it's on the server.
                podDao.markSynced(taskId)

                // 5. Enqueue TASK_COMPLETE (step 7) separately so it has its own retry lifecycle.
                //    The task is already COMPLETED locally; this just confirms it with the backend.
                taskDao.updateStatusWithSync(
                    taskId,
                    io.logisticos.driver.core.database.entity.TaskStatus.COMPLETED,
                    isSynced = false,
                )
                syncQueueDao.enqueue(
                    io.logisticos.driver.core.database.entity.SyncQueueEntity(
                        action = io.logisticos.driver.core.database.entity.SyncAction.TASK_COMPLETE,
                        payloadJson = Json.encodeToString(
                            mapOf(
                                "taskId" to taskId,
                                "podId" to podId,
                                "driverId" to payload.text("driverId").orEmpty(),
                                "cashCollectedCents" to (cashCents?.toString() ?: ""),
                            )
                        ),
                        createdAt = System.currentTimeMillis(),
                    )
                )
                OutboundSyncWorker.kickOnce(applicationContext)
            }

            // Offline fallback for PickupRepository.confirmPickup() when the inline
            // POP API call failed (no connectivity at the moment of driver tap).
            // Calls initiate + optional photo upload + submit sequentially.
            // Task completion is handled by the separate TASK_STATUS_UPDATE entry.
            SyncAction.POP_SUBMIT -> {
                val taskId     = payload["taskId"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                // Never for one holding cash: it is the only record the driver took it.
                if (isExpired(item) && payload["cashCollectedCents"]?.jsonPrimitive?.contentOrNull.isNullOrBlank()) {
                    android.util.Log.w(
                        "OutboundSyncWorker",
                        "POP_SUBMIT for $taskId exceeded the ${EXPIRY_MS / 86_400_000}-day retry window — abandoning"
                    )
                    taskDao.markSyncFailed(taskId)
                    syncQueueDao.remove(item.id)
                    return
                }
                val shipmentId = payload["shipmentId"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                val scannedBarcode = payload["scannedBarcode"]?.jsonPrimitive?.contentOrNull ?: ""
                val captureLat = payload["captureLat"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull() ?: 0.0
                val captureLng = payload["captureLng"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull() ?: 0.0
                val pickupLat  = payload["pickupLat"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull()  ?: captureLat
                val pickupLng  = payload["pickupLng"]?.jsonPrimitive?.contentOrNull?.toDoubleOrNull()  ?: captureLng
                val deviceTs   = payload["deviceTimestamp"]?.jsonPrimitive?.contentOrNull
                val photoPath  = payload["photoPath"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
                // Billing track. Items queued by an older build have no serviceCode
                // key; "standard" matches both the server default and the behaviour
                // those items were enqueued under.
                val serviceCode = payload["serviceCode"]?.jsonPrimitive?.contentOrNull
                    ?.takeIf { it.isNotBlank() }
                    ?: AwbServiceCode.DEFAULT_WIRE_VALUE
                // AR dimensioning carried through the offline replay (blank → null).
                fun dimD(k: String) = payload[k]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }?.toDoubleOrNull()
                val verifiedLengthCm   = dimD("verifiedLengthCm")
                val verifiedWidthCm    = dimD("verifiedWidthCm")
                val verifiedHeightCm   = dimD("verifiedHeightCm")
                val verifiedCbm        = dimD("verifiedCbm")
                val volumetricWeightKg = dimD("volumetricWeightKg")
                val boxQuantity        = payload["boxQuantity"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }?.toIntOrNull()
                val dimensionIntegrity = payload["dimensionIntegrity"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }

                // As confirmed by the driver then; absent on items from older builds.
                val cashCents = payload["cashCollectedCents"]?.jsonPrimitive?.contentOrNull?.toLongOrNull()

                val popResp = try {
                    podApi.initiatePop(
                        InitiatePopRequest(
                            shipmentId      = shipmentId,
                            taskId          = taskId,
                            captureLat      = captureLat,
                            captureLng      = captureLng,
                            pickupLat       = pickupLat,
                            pickupLng       = pickupLng,
                            deviceTimestamp = deviceTs,
                            serviceCode     = serviceCode,
                        )
                    )
                } catch (e: retrofit2.HttpException) {
                    val refused = PickupRejection.of(e) as? PickupRejection.Refused ?: throw e
                    taskDao.reopenRefusedPickup(taskId, refused.reason)
                    syncQueueDao.remove(item.id)
                    return
                }
                val popId = popResp.data.popId

                // Upload pickup photo to R2 if one was captured offline.
                // Mirrors the POD_SUBMIT photo upload path; failure is non-fatal
                // (photo evidence is optional for POP) so we log and continue.
                var photoS3Key: String? = null
                var photoSizeBytes: Long? = null
                if (photoPath != null) {
                    val photoFile = java.io.File(photoPath).takeIf { it.exists() }
                    if (photoFile != null) {
                        try {
                            val contentType = "image/jpeg"
                            withContext(Dispatchers.IO) { ImageCompressor.compressToFile(photoFile) }
                            val uploadResp = podApi.getPopUploadUrl(
                                popId,
                                GetUploadUrlRequest(contentType)
                            )
                            val photoBytes = withContext(Dispatchers.IO) { photoFile.readBytes() }
                            android.util.Log.d(
                                "OutboundSyncWorker",
                                "POP photo: ${photoBytes.size / 1024} KB → R2"
                            )
                            val reqBuilder = Request.Builder()
                                .url(uploadResp.data.uploadUrl)
                                .put(photoBytes.toRequestBody(contentType.toMediaType()))
                            uploadResp.data.uploadHeaders.forEach { (k, v) -> reqBuilder.addHeader(k, v) }
                            val putResponse = okHttpClient.newCall(reqBuilder.build()).execute()
                            if (putResponse.isSuccessful) {
                                putResponse.close()
                                photoS3Key    = uploadResp.data.s3Key
                                photoSizeBytes = photoFile.length()
                                android.util.Log.d("OutboundSyncWorker", "POP photo uploaded: $photoS3Key")
                            } else {
                                val body = try { putResponse.body?.string() ?: "empty" } catch (e: Exception) { "unreadable" }
                                android.util.Log.e("OutboundSyncWorker", "R2 POP photo PUT ${putResponse.code}: $body")
                            }
                        } catch (e: Exception) {
                            android.util.Log.w("OutboundSyncWorker", "POP photo upload failed — non-fatal: ${e.message}")
                        }
                    }
                }

                try {
                    podApi.submitPop(
                        popId,
                        SubmitPopRequest(
                            cashCollectedCents = cashCents,
                            scannedBarcode     = scannedBarcode,
                            deviceTimestamp    = deviceTs,
                            photoS3Key         = photoS3Key,
                            photoSizeBytes     = photoSizeBytes,
                            verifiedLengthCm   = verifiedLengthCm,
                            verifiedWidthCm    = verifiedWidthCm,
                            verifiedHeightCm   = verifiedHeightCm,
                            verifiedCbm        = verifiedCbm,
                            volumetricWeightKg = volumetricWeightKg,
                            boxQuantity        = boxQuantity,
                            dimensionIntegrity = dimensionIntegrity,
                        )
                    )
                } catch (e: retrofit2.HttpException) {
                    when (val rejection = PickupRejection.of(e)) {
                        null -> throw e
                        PickupRejection.AlreadySubmitted -> Unit // carry on to completion
                        is PickupRejection.Refused -> {
                            taskDao.reopenRefusedPickup(taskId, rejection.reason)
                            syncQueueDao.remove(item.id)
                            return
                        }
                    }
                }
                android.util.Log.d(
                    "OutboundSyncWorker",
                    "POP submitted: pop_id=$popId task=$taskId has_photo=${photoS3Key != null}"
                )

                // Complete the task with the now-known pop_id. If the inline call fails,
                // enqueue TASK_COMPLETE so the pop_id is carried through on retry.
                // This mirrors the POD_SUBMIT → TASK_COMPLETE pattern for delivery tasks.
                try {
                    driverOpsApi.completeTask(taskId, CompleteTaskRequest(popId = popId))
                    taskDao.markSynced(taskId)
                    TaskSyncBus.requestSync()  // refresh Home once the pickup completes server-side
                } catch (e: Exception) {
                    android.util.Log.w("OutboundSyncWorker", "completeTask after POP_SUBMIT failed — queuing TASK_COMPLETE: ${e.message}")
                    syncQueueDao.enqueue(
                        SyncQueueEntity(
                            action      = SyncAction.TASK_COMPLETE,
                            payloadJson = Json.encodeToString(mapOf("taskId" to taskId, "popId" to popId)),
                            createdAt   = System.currentTimeMillis(),
                        )
                    )
                    OutboundSyncWorker.kickOnce(applicationContext)
                }
            }

            SyncAction.TASK_COMPLETE -> {
                val taskId = payload["taskId"]?.jsonPrimitive?.contentOrNull
                    ?: run { syncQueueDao.remove(item.id); return }
                val podId = payload["podId"]?.jsonPrimitive?.contentOrNull
                val popId = payload["popId"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }

                // Either a pod_id (delivery) or pop_id (pickup) is required.
                if (podId == null && popId == null) {
                    syncQueueDao.remove(item.id)
                    return
                }

                // After 7 days with no success, the backend may have auto-cancelled the task.
                // Mark locally as permanently failed so the driver knows to contact support.
                if (isExpired(item)) {
                    taskDao.markSyncFailed(taskId)
                    syncQueueDao.remove(item.id)
                    return
                }

                val cashCents = payload.text("cashCollectedCents")?.toLongOrNull()
                try {
                    driverOpsApi.completeTask(
                        taskId,
                        CompleteTaskRequest(podId = podId, popId = popId, codCollectedCents = cashCents),
                    )
                } catch (e: retrofit2.HttpException) {
                    if (e.code() == 422 || e.code() == 409) {
                        // Task is already in a valid/terminal state server-side.
                        // POD/POP Kafka event already advanced the tracking record.
                        // Mark locally synced and drop the item so it doesn't loop for 7 days.
                        android.util.Log.d("OutboundSyncWorker", "TASK_COMPLETE $taskId → ${e.code()} already done — marking synced, discarding")
                        taskDao.markSynced(taskId)
                        TaskSyncBus.requestSync()
                        syncQueueDao.remove(item.id)
                        return
                    }
                    throw e
                }
                taskDao.markSynced(taskId)
                TaskSyncBus.requestSync()  // offline completion confirmed — drop the Home card
                val now = System.currentTimeMillis()
                if (podId != null) {
                    taskDao.setPodId(taskId, podId, now)
                    podDao.markSynced(taskId)
                } else if (popId != null) {
                    taskDao.setPopId(taskId, popId, now)
                }
            }

            SyncAction.SHIFT_START -> {
                // Retry POST /v1/drivers/go-online that failed in HomeViewModel
                // (network unavailable at toggle time). The worker removes this item
                // on success, so the driver's availability flips server-side as soon
                // as connectivity returns — dispatch's proximity query can then find them.
                driverOpsApi.goOnline()
            }

            SyncAction.SHIFT_END -> {
                // Mirror of SHIFT_START — retry POST /v1/drivers/go-offline.
                driverOpsApi.goOffline()
            }

            SyncAction.HUB_SCAN -> {
                // Replay a hub chain-of-custody scan that was queued while offline.
                // device_timestamp is preserved from the original scan moment — not re-sampled.
                val hubId      = payload["hub_id"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val pieceAwb   = payload["piece_awb"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val masterAwb  = payload["master_awb"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val shipmentId = payload["shipment_id"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val scanType   = payload["scan_type"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val deviceTs   = payload["device_timestamp"]?.jsonPrimitive?.contentOrNull ?: run { syncQueueDao.remove(item.id); return }
                val palletId   = payload["pallet_id"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
                val containerId = payload["container_id"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
                val exception  = payload["exception"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }

                hubOpsApi.recordScan(
                    RecordScanRequest(
                        hubId           = hubId,
                        pieceAwb        = pieceAwb,
                        masterAwb       = masterAwb,
                        shipmentId      = shipmentId,
                        scanType        = scanType,
                        deviceTimestamp = deviceTs,
                        palletId        = palletId,
                        containerId     = containerId,
                        exception       = exception,
                    )
                )
                android.util.Log.d("OutboundSyncWorker", "HUB_SCAN replayed: type=$scanType awb=$pieceAwb")
            }

            // Any future SyncAction variants without a handler yet.
            // Log and drop deliberately so they don't block the queue forever.
            else -> {
                android.util.Log.w(
                    "OutboundSyncWorker",
                    "no handler for ${item.action}; dropping queue id=${item.id}"
                )
            }
        }
    }

    companion object {
        const val WORK_NAME           = "outbound_sync"
        const val ONE_SHOT_WORK_NAME  = "outbound_sync_one_shot"

        /** Retry window for queued items before they are abandoned — 7 days. */
        const val EXPIRY_MS = 7L * 24 * 60 * 60 * 1_000

        private const val OTHER_DRIVER_DEFER_MS = 5L * 60 * 1_000

        /** Sent only by the driver who confirmed them. */
        private val DRIVER_BOUND = setOf(SyncAction.POP_SUBMIT, SyncAction.POD_SUBMIT, SyncAction.TASK_COMPLETE)

        private fun networkConstraints() = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.CONNECTED)
            .build()

        /** Periodic safety net — fires every 15 min while online. Drains
         *  anything kickOnce missed (app killed mid-flight, doze deferral, etc). */
        fun schedule(context: Context) {
            val request = PeriodicWorkRequestBuilder<OutboundSyncWorker>(15, TimeUnit.MINUTES)
                .setConstraints(networkConstraints())
                .build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(
                WORK_NAME, ExistingPeriodicWorkPolicy.KEEP, request
            )
        }

        /**
         * Immediate retry trigger — call after enqueueing into SyncQueueDao so
         * the item ships within seconds of network return rather than waiting
         * up to 15 min for the next periodic tick. WorkManager dedupes by name
         * (REPLACE), so multiple rapid enqueues collapse into one run.
         */
        fun kickOnce(context: Context) {
            val request = OneTimeWorkRequestBuilder<OutboundSyncWorker>()
                .setConstraints(networkConstraints())
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
                .build()
            WorkManager.getInstance(context).enqueueUniqueWork(
                ONE_SHOT_WORK_NAME, ExistingWorkPolicy.REPLACE, request
            )
        }
    }
}
