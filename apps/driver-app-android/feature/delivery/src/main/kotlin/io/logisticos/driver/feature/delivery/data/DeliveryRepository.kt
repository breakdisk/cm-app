package io.logisticos.driver.feature.delivery.data

import android.content.Context
import android.util.Base64
import dagger.hilt.android.qualifiers.ApplicationContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import io.logisticos.driver.core.common.TaskSyncBus
import io.logisticos.driver.core.database.dao.PodDao
import io.logisticos.driver.core.database.dao.ShiftDao
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.TaskDao
import io.logisticos.driver.core.database.entity.PodEntity
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.database.entity.SyncQueueEntity
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.database.worker.OutboundSyncWorker
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.AttachPhotoRequest
import io.logisticos.driver.core.network.service.AttachSignatureRequest
import io.logisticos.driver.core.network.service.CompleteTaskRequest
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.GenerateOtpRequest
import io.logisticos.driver.core.network.service.GetUploadUrlRequest
import io.logisticos.driver.core.network.service.InitiatePodRequest
import io.logisticos.driver.core.network.service.PodApiService
import io.logisticos.driver.core.network.service.SubmitPodRequest
import io.logisticos.driver.core.network.service.VerifyOtpRequest
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import io.logisticos.driver.feature.delivery.domain.TaskStateMachine
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import java.io.File
import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import kotlin.coroutines.cancellation.CancellationException
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import javax.inject.Inject
import javax.inject.Named

/** Result of POST /v1/otps/generate. [alreadyActive] means pod kept the
 *  recipient's live PIN rather than issuing one. [code] is withheld from
 *  drivers by pod, and is never used to verify on the driver's behalf. */
data class OtpGenerateResult(val otpId: String, val code: String?, val alreadyActive: Boolean = false)

class DeliveryRepository @Inject constructor(
    @ApplicationContext private val context: Context,
    private val taskDao: TaskDao,
    private val podDao: PodDao,
    private val shiftDao: ShiftDao,
    private val syncQueueDao: SyncQueueDao,
    private val sessionManager: SessionManager,
    private val driverOpsApi: DriverOpsApiService,
    private val podApi: PodApiService,
    /** Dedicated client for R2 presigned PUT uploads — longer timeouts, no API interceptors. */
    @Named("r2_upload") private val r2HttpClient: OkHttpClient,
    private val locationRepo: LocationRepository,
) {
    private companion object {
        const val FIX_TIMEOUT_MS = 5_000L
        /** Longer than an attempt on this screen takes; the worker keeps off until then. */
        const val INLINE_HOLD_MS = 5L * 60 * 1_000
    }

    /** Enqueue an item AND immediately kick a one-time worker so it ships
     *  within seconds of network return — not 15 min later on the next
     *  periodic tick. */
    private suspend fun enqueueAndKick(item: SyncQueueEntity) {
        syncQueueDao.enqueue(item)
        OutboundSyncWorker.kickOnce(context)
    }

    fun observeTask(taskId: String): Flow<TaskEntity?> = taskDao.getByIdAsFlow(taskId)

    /**
     * At the stop. The server starts the grace clock if this phone's last GPS
     * fix is inside the stop's geofence, and answers with where the driver
     * stands on leaving. Online only: null when it cannot be reached — the
     * clock is the server's, so there is nothing to show without it.
     */
    suspend fun arriveAtStop(taskId: String): io.logisticos.driver.core.network.service.LeaveQuoteData? =
        runCatching { driverOpsApi.arriveAtStop(taskId).data }.getOrNull()

    /**
     * Transitions task to a new status locally and on the backend.
     * For IN_PROGRESS (arrival), calls PUT /v1/tasks/:id/start.
     * Falls back to sync queue on network error.
     */
    suspend fun transitionTask(taskId: String, newStatus: TaskStatus) {
        val task = taskDao.getById(taskId) ?: return
        if (!TaskStateMachine.canTransition(task.status, newStatus)) return
        taskDao.updateStatus(taskId, newStatus)

        try {
            when (newStatus) {
                TaskStatus.IN_PROGRESS -> driverOpsApi.startTask(taskId)
                else -> Unit // COMPLETED handled by submitPod; FAILED by failTask
            }
        } catch (e: Exception) {
            enqueueAndKick(
                SyncQueueEntity(
                    action = SyncAction.TASK_STATUS_UPDATE,
                    payloadJson = Json.encodeToString(
                        mapOf("taskId" to taskId, "status" to newStatus.name)
                    ),
                    createdAt = System.currentTimeMillis()
                )
            )
        }

        val shift = shiftDao.getActiveShiftOnce() ?: return
        when (newStatus) {
            TaskStatus.COMPLETED -> shiftDao.incrementCompleted(shift.id)
            TaskStatus.FAILED, TaskStatus.RETURNED -> shiftDao.incrementFailed(shift.id)
            else -> Unit
        }
    }

    /**
     * Full POD flow for delivery completion:
     * 1. POST /v1/pods — initiate, get pod_id
     * 2. POST /v1/pods/:id/upload-url → PUT bytes to presigned R2 URL → POST /v1/pods/:id/photos
     * 3. PUT /v1/pods/:id/signature — attach signature if provided
     * 4. PUT /v1/pods/:id/submit — finalise with COD amount / OTP
     * 5. PUT /v1/tasks/:id/complete — mark task done with pod_id
     *
     * Persists locally first so data isn't lost if network fails mid-flow.
     * On error, enqueues POD_SUBMIT for retry via OutboundSyncWorker.
     *
     * @param captureLat      Driver's live GPS latitude at the moment of capture.
     * @param captureLng      Driver's live GPS longitude at the moment of capture.
     * @param deliveryLat     Registered delivery address latitude (task.lat) — the
     *                        geofence anchor. Must be distinct from [captureLat];
     *                        passing the capture point for both reduces the
     *                        server-side distance check to a self-comparison that
     *                        always reads 0 m and can never fail.
     * @param deliveryLng     Registered delivery address longitude (task.lng).
     * @param deviceTimestamp ISO-8601 UTC hardware-clock reading taken at the
     *                        physical POD event — not at network-send time. This is
     *                        the primary time basis for SLA calculations.
     *
     * @return pod_id on success, null on failure (error is enqueued for retry)
     */
    suspend fun submitPod(
        taskId: String,
        shipmentId: String,
        recipientName: String,
        captureLat: Double,
        captureLng: Double,
        deliveryLat: Double,
        deliveryLng: Double,
        photoPath: String?,
        signaturePath: String?,
        otpCode: String?,
        codCollectedCents: Long?,
        deviceTimestamp: String,
        /** Recipient phone from the task record — routes the COD receipt WhatsApp. */
        customerPhone: String = "",
        requiresPhoto: Boolean = true,
        requiresSignature: Boolean = true,
    ): String? {
        // Cash without a name on it would be charged to whoever signs in next.
        val driverId = sessionManager.getDriverId().orEmpty()
        check(codCollectedCents == null || driverId.isNotBlank()) {
            "You are signed out. Sign in again, then confirm the cash."
        }
        // Only this driver's session may send a queued entry.
        val confirmed = mapOf(
            "taskId" to taskId,
            "driverId" to driverId,
            "cashCollectedCents" to (codCollectedCents?.toString() ?: ""),
        )

        // Persist locally first — including the capture position and device clock,
        // so an offline replay hours later reconstructs the original event rather
        // than re-deriving it from wherever the driver happens to be by then.
        podDao.insert(
            PodEntity(
                taskId = taskId,
                photoPath = photoPath,
                signaturePath = signaturePath,
                otpToken = otpCode,
                capturedAt = System.currentTimeMillis(),
                captureLat = captureLat,
                captureLng = captureLng,
                deviceTimestamp = deviceTimestamp,
            )
        )

        // Queued before the attempt, so it survives the app dying mid-upload, and
        // held back from the worker meanwhile. Everything the replay needs beyond
        // the proof row: the task row goes when another driver signs in here.
        val row = SyncQueueEntity(
            action = SyncAction.POD_SUBMIT,
            payloadJson = Json.encodeToString(
                confirmed + mapOf(
                    "shipmentId" to shipmentId,
                    "recipientName" to recipientName,
                    "deliveryLat" to deliveryLat.toString(),
                    "deliveryLng" to deliveryLng.toString(),
                    "customerPhone" to customerPhone,
                )
            ),
            createdAt = System.currentTimeMillis(),
            nextRetryAt = System.currentTimeMillis() + INLINE_HOLD_MS,
        )
        val rowId = withContext(NonCancellable) { syncQueueDao.replaceDelivery(taskId, driverId, row) }

        return try {
            // 1. Initiate
            val initiateResp = podApi.initiate(
                InitiatePodRequest(
                    shipmentId = shipmentId,
                    taskId = taskId,
                    recipientName = recipientName,
                    captureLat = captureLat,
                    captureLng = captureLng,
                    deliveryLat = deliveryLat,
                    deliveryLng = deliveryLng,
                    requiresPhoto = requiresPhoto,
                    requiresSignature = requiresSignature,
                    deviceTimestamp = deviceTimestamp,
                )
            )
            val podId = initiateResp.data.podId

            // Geofence result is logged but not used to block submission — GPS drift
            // and indoor signal loss routinely put drivers just outside the 200 m
            // threshold even when they are physically at the address. The backend
            // records the flag for audit; we don't gate the driver on it.
            if (!initiateResp.data.geofenceVerified) {
                android.util.Log.w("DeliveryRepository", "Geofence not verified for pod $podId — proceeding anyway")
            }

            // 2. Upload photo to R2 via presigned URL if provided
            if (photoPath != null) {
                val photoFile = File(photoPath)
                if (photoFile.exists()) {
                    val contentType = "image/jpeg"
                    val uploadResp = podApi.getUploadUrl(podId, GetUploadUrlRequest(contentType))
                    val presignedUrl = uploadResp.data.uploadUrl
                    val s3Key = uploadResp.data.s3Key
                    val requiredHeaders = uploadResp.data.uploadHeaders
                    // PUT photo bytes directly to R2 via the dedicated upload client.
                    // r2HttpClient has 120 s writeTimeout / no callTimeout so a large
                    // JPEG on a slow mobile network won't hit the API client's 30 s wall.
                    // Must run on IO because OkHttp .execute() is blocking.
                    withContext(Dispatchers.IO) {
                        val photoBytes = photoFile.readBytes()
                        val reqBuilder = Request.Builder()
                            .url(presignedUrl)
                            .put(photoBytes.toRequestBody(contentType.toMediaType()))
                        // Forward any headers the SDK says must accompany the presigned URL
                        // (e.g. content-type when it's part of SignedHeaders). For R2 with
                        // correct 32-char credentials this map is often empty — that's fine;
                        // the presigned URL already encodes UNSIGNED-PAYLOAD, no sidecar
                        // header needed.
                        requiredHeaders.forEach { (k, v) -> reqBuilder.addHeader(k, v) }
                        val putResponse = r2HttpClient.newCall(reqBuilder.build()).execute()
                        if (!putResponse.isSuccessful) {
                            val body = try { putResponse.body?.string() ?: "empty" } catch (e: Exception) { "unreadable" }
                            android.util.Log.e("DeliveryRepo", "R2 PUT ${putResponse.code}: $body")
                            error("R2 ${putResponse.code}: $body")
                        }
                        putResponse.close()
                    }
                    // Register the uploaded photo key with the backend
                    podApi.attachPhoto(podId, AttachPhotoRequest(
                        s3Key = s3Key,
                        contentType = contentType,
                        sizeBytes = photoFile.length()
                    ))
                    android.util.Log.d("DeliveryRepository", "Photo uploaded to R2: $s3Key")
                }
            }

            // 3. Attach signature if provided (base64-encode from file)
            if (signaturePath != null) {
                val sigFile = File(signaturePath)
                if (sigFile.exists()) {
                    val base64 = Base64.encodeToString(sigFile.readBytes(), Base64.NO_WRAP)
                    podApi.attachSignature(podId, AttachSignatureRequest(signatureData = base64))
                }
            }

            // 4. Submit POD
            podApi.submit(
                podId,
                SubmitPodRequest(
                    codCollectedCents = codCollectedCents,
                    otpCode           = otpCode,
                    deviceTimestamp   = deviceTimestamp,
                    customerPhone     = customerPhone,
                )
            )

            // POD is on the server. Mark it synced before attempting step 7
            // so a subsequent failure doesn't re-upload the same photo.
            podDao.markSynced(taskId)

            // Optimistic local task completion — isSynced=false until backend confirms.
            taskDao.updateStatusWithSync(taskId, TaskStatus.COMPLETED, isSynced = false)
            val shift = shiftDao.getActiveShiftOnce()
            if (shift != null) shiftDao.incrementCompleted(shift.id)

            try {
                // 5. Complete the task on the backend — links pod_id to the task.
                driverOpsApi.completeTask(taskId, CompleteTaskRequest(podId = podId, codCollectedCents = codCollectedCents))
                taskDao.markSynced(taskId)   // Backend confirmed — clear the pending badge.
                // Backend now reports this task as completed, so the Home "My Tasks"
                // list (sourced from GET /v1/tasks, pending+in-progress only) must
                // re-fetch — otherwise the just-delivered card lingers until the
                // 30s poll tick. Mirrors AssignmentViewModel's post-accept refresh.
                TaskSyncBus.requestSync()
            } catch (e: Exception) {
                // Only step 7 (task completion) failed. POD evidence is safe on the server.
                // Enqueue just the task completion for retry; do NOT replay all 7 steps.
                android.util.Log.w("DeliveryRepository", "completeTask failed, queuing TASK_COMPLETE: ${e.message}")
                enqueueAndKick(
                    SyncQueueEntity(
                        action = SyncAction.TASK_COMPLETE,
                        payloadJson = Json.encodeToString(confirmed + ("podId" to podId)),
                        createdAt = System.currentTimeMillis()
                    )
                )
            }

            syncQueueDao.remove(rowId)
            podId
        } catch (e: Exception) {
            // Leave it to the worker, also when the screen was left meanwhile.
            android.util.Log.e("DeliveryRepository", "submitPod failed: ${e.javaClass.simpleName}: ${e.message}", e)
            withContext(NonCancellable) {
                syncQueueDao.release(rowId)
                OutboundSyncWorker.kickOnce(context)
            }
            throw e
        }
    }

    suspend fun getActiveShiftId(): String? = shiftDao.getActiveShiftOnce()?.id

    suspend fun saveFailureReason(taskId: String, reason: String) {
        taskDao.updateFailureReason(taskId, reason)
        taskDao.incrementAttemptCount(taskId)
    }

    /**
     * Fail a delivery task — calls backend directly then enqueues for retry.
     *
     * Runs to the end once confirmed: leaving the screen during the wait for a
     * fix must not lose the report.
     */
    suspend fun failTask(taskId: String, reason: String) = withContext(NonCancellable) {
        reportFailure(taskId, reason)
    }

    private suspend fun reportFailure(taskId: String, reason: String) {
        // Both are read as the driver confirms, and a queued retry re-sends them.
        val deviceTimestamp = DateTimeFormatter.ISO_OFFSET_DATE_TIME.format(
            Instant.ofEpochMilli(System.currentTimeMillis()).atOffset(ZoneOffset.UTC)
        )
        val task = taskDao.getById(taskId) ?: return
        if (!TaskStateMachine.canTransition(task.status, TaskStatus.FAILED)) return
        // Before anything is written, and never for long: no fix is not an error.
        val fix = withTimeoutOrNull(FIX_TIMEOUT_MS) {
            try {
                locationRepo.getFixNow()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                null
            }
        }
        taskDao.updateStatus(taskId, TaskStatus.FAILED)
        taskDao.updateFailureReason(taskId, reason)
        taskDao.incrementAttemptCount(taskId)

        try {
            driverOpsApi.failTask(
                taskId,
                io.logisticos.driver.core.network.service.FailTaskRequest(
                    reason = reason,
                    lat = fix?.lat,
                    lng = fix?.lng,
                    deviceTimestamp = deviceTimestamp,
                )
            )
        } catch (e: Exception) {
            enqueueAndKick(
                SyncQueueEntity(
                    action = SyncAction.TASK_STATUS_UPDATE,
                    payloadJson = Json.encodeToString(
                        buildMap {
                            put("taskId", taskId)
                            put("status", TaskStatus.FAILED.name)
                            put("reason", reason)
                            put("deviceTimestamp", deviceTimestamp)
                            fix?.let {
                                put("lat", it.lat.toString())
                                put("lng", it.lng.toString())
                            }
                        }
                    ),
                    createdAt = System.currentTimeMillis()
                )
            )
        }

        val shift = shiftDao.getActiveShiftOnce()
        if (shift != null) shiftDao.incrementFailed(shift.id)
    }

    /**
     * Records that the driver collected COD locally so the home screen
     * running-total updates immediately. The actual COD value is sent to the
     * backend as `cod_collected_cents` on the completeTask call inside
     * submitPod — no separate sync action is needed.
     */
    suspend fun confirmCod(shiftId: String, taskId: String, amount: Double) {
        shiftDao.addCodCollected(shiftId, amount)
    }

    /**
     * Asks pod to text the recipient a delivery PIN via POST /v1/otps/generate.
     * pod keeps a live PIN unless [reissue] is set, and reports it as
     * [OtpGenerateResult.alreadyActive].
     */
    suspend fun generateOtp(shipmentId: String, recipientPhone: String, reissue: Boolean = false): OtpGenerateResult {
        val response = podApi.generateOtp(
            GenerateOtpRequest(shipmentId = shipmentId, recipientPhone = recipientPhone, reissue = reissue)
        )
        return OtpGenerateResult(
            otpId = response.data.otpId,
            code = response.data.code,
            alreadyActive = response.data.active,
        )
    }

    /**
     * Verifies the 6-digit OTP code against the backend via POST /v1/otps/verify.
     * Throws on failure (wrong code, expired, etc.) so the caller can surface the error.
     */
    suspend fun verifyOtp(shipmentId: String, code: String) {
        podApi.verifyOtp(VerifyOtpRequest(shipmentId = shipmentId, code = code))
    }
}
