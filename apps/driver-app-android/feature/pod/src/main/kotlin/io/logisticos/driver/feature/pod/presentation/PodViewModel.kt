package io.logisticos.driver.feature.pod.presentation

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dagger.hilt.android.lifecycle.HiltViewModel
import io.logisticos.driver.core.common.JobKind
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.feature.delivery.data.DeliveryRepository
import kotlinx.coroutines.flow.MutableStateFlow
import retrofit2.HttpException
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.format.DateTimeFormatter
import javax.inject.Inject
import kotlin.math.roundToLong

enum class FailureReason(val displayName: String) {
    CUSTOMER_ABSENT("Customer not home"),
    REFUSED_DELIVERY("Customer refused delivery"),
    WRONG_ADDRESS("Wrong / incomplete address"),
    RESCHEDULE_REQUESTED("Customer requested reschedule"),
    BUSINESS_CLOSED("Business closed"),
    SECURITY_DENIED("Security denied access"),
    OTHER("Other reason")
}

data class PodUiState(
    val taskId: String = "",
    val shipmentId: String = "",
    val recipientName: String = "",
    val recipientPhone: String = "",
    val requiresPhoto: Boolean = false,
    val requiresSignature: Boolean = false,
    val requiresOtp: Boolean = false,
    val isCod: Boolean = false,
    val codAmount: Double = 0.0,
    /** Empty boxes being delivered: exact cash, and no PIN. */
    val isPacking: Boolean = false,
    val photoPath: String? = null,
    val signaturePath: String? = null,
    val otpToken: String? = null,
    /** True after a successful POST /v1/otps/generate — the SMS was dispatched (or dummy mode). */
    val otpSent: Boolean = false,
    val isSendingOtp: Boolean = false,
    val isVerifyingOtp: Boolean = false,
    /** Inline OTP-specific error (send failure, wrong code, expired). */
    val otpError: String? = null,
    /** True when the recipient already holds a live PIN — from their booking or an
     *  earlier text — so pod kept it rather than replacing it. */
    val pinAlreadyIssued: Boolean = false,
    val codCollected: Boolean = false,
    /** Driver-entered partial collection amount as a display string (e.g. "450.50").
     *  Empty means the full codAmount was collected. Validated on submit. */
    val partialCodAmountInput: String = "",
    val isSubmitting: Boolean = false,
    val isSubmitted: Boolean = false,
    val podId: String? = null,
    val showFailureSheet: Boolean = false,
    val error: String? = null,
    // Task destination coordinates used as GPS fallback when device location is unavailable.
    val taskLat: Double = 0.0,
    val taskLng: Double = 0.0
) {
    val canSubmit: Boolean
        get() = (!requiresPhoto || photoPath != null) &&
                (!requiresSignature || signaturePath != null) &&
                (!requiresOtp || otpToken != null) &&
                (!isPacking || !isCod || codCollected)

    /** Empty boxes with no cash due: they were paid for by card. */
    val paidByCard: Boolean get() = isPacking && !isCod

    /** What the recipient pays, in exact cents. */
    val codCents: Long get() = (codAmount * 100).roundToLong()
}

@HiltViewModel
class PodViewModel @Inject constructor(
    private val repo: DeliveryRepository,
    private val locationRepo: LocationRepository
) : ViewModel() {

    private val _uiState = MutableStateFlow(PodUiState())
    val uiState: StateFlow<PodUiState> = _uiState.asStateFlow()

    fun setRequirements(
        taskId: String,
        shipmentId: String,
        recipientName: String,
        requiresPhoto: Boolean,
        requiresSignature: Boolean,
        requiresOtp: Boolean,
        isCod: Boolean = false,
        codAmount: Double = 0.0
    ) {
        _uiState.update {
            it.copy(
                taskId = taskId,
                shipmentId = shipmentId,
                recipientName = recipientName,
                requiresPhoto = requiresPhoto,
                requiresSignature = requiresSignature,
                requiresOtp = requiresOtp && !it.isPacking,
                isCod = isCod,
                codAmount = codAmount
            )
        }
    }

    /**
     * Loads task metadata from local DB when the screen only has taskId.
     * Backfills shipmentId / recipientName when not passed via nav args.
     * Also populates recipientPhone (needed for OTP SMS) and GPS fallback coords.
     */
    fun loadTaskMeta(taskId: String) {
        viewModelScope.launch {
            val task = repo.observeTask(taskId).filterNotNull().first()
            val packing = JobKind.isPacking(task.deliveryCategory)
            _uiState.update { prev ->
                prev.copy(
                    isPacking = packing,
                    // Packing is collected as booked, whatever the screen was opened with.
                    requiresOtp = prev.requiresOtp && !packing,
                    isCod = if (packing) task.isCod else prev.isCod,
                    codAmount = if (packing) task.codAmount else prev.codAmount,
                    partialCodAmountInput = if (packing) "" else prev.partialCodAmountInput,
                    shipmentId = if (prev.shipmentId.isBlank()) task.shipmentId else prev.shipmentId,
                    recipientName = if (prev.recipientName.isBlank()) task.recipientName else prev.recipientName,
                    recipientPhone = if (prev.recipientPhone.isBlank()) task.recipientPhone else prev.recipientPhone,
                    taskLat = task.lat,
                    taskLng = task.lng
                )
            }
        }
    }

    fun onPhotoCaptured(path: String)    { _uiState.update { it.copy(photoPath = path) } }
    fun onSignatureSaved(path: String)   { _uiState.update { it.copy(signaturePath = path) } }
    fun onCodToggled(collected: Boolean) { _uiState.update { it.copy(codCollected = collected, partialCodAmountInput = "") } }
    fun onPartialCodAmountChanged(input: String) {
        // Accept only valid decimal input — reject anything that can't parse as a number
        if (_uiState.value.isPacking) return
        if (input.isEmpty() || input.toDoubleOrNull() != null) {
            _uiState.update { it.copy(partialCodAmountInput = input) }
        }
    }

    fun showFailureSheet()    { _uiState.update { it.copy(showFailureSheet = true) } }
    fun dismissFailureSheet() { _uiState.update { it.copy(showFailureSheet = false) } }

    /**
     * Asks pod to text the recipient a delivery PIN (POST /v1/otps/generate).
     *
     * The recipient usually has one already — the customer app issues it at
     * booking — so pod keeps a live PIN unless [reissue] is set, and says so;
     * the driver then just asks for it. A reissue replaces the recipient's PIN,
     * so it is a separate, explicit action ("Send a new PIN").
     *
     * Never verifies on the driver's behalf. The old dummy mode auto-confirmed
     * any code the server returned, which let a driver close a delivery with no
     * recipient involved. pod no longer returns the code to a driver, and this
     * no longer trusts it if it does.
     *
     * Idempotent — a tap while a request is in flight is a no-op.
     */
    fun sendOtpToRecipient(reissue: Boolean = false) {
        val state = _uiState.value
        if (state.isSendingOtp) return
        viewModelScope.launch {
            _uiState.update { it.copy(isSendingOtp = true, otpError = null) }
            runCatching {
                repo.generateOtp(state.shipmentId, state.recipientPhone, reissue)
            }.onSuccess { result ->
                _uiState.update {
                    it.copy(isSendingOtp = false, otpSent = true, pinAlreadyIssued = result.alreadyActive)
                }
            }.onFailure { e ->
                _uiState.update {
                    it.copy(isSendingOtp = false, otpError = "Couldn't send a PIN: ${e.httpMessage()}")
                }
            }
        }
    }

    /**
     * Calls POST /v1/otps/verify to authenticate the 6-digit code with the backend.
     * On success, stores the code as otpToken, which satisfies canSubmit.
     * On failure, surfaces an inline error without blocking the entry field.
     */
    fun confirmOtp(code: String) {
        val state = _uiState.value
        if (state.isVerifyingOtp || state.otpToken != null) return
        viewModelScope.launch {
            _uiState.update { it.copy(isVerifyingOtp = true, otpError = null) }
            runCatching {
                repo.verifyOtp(state.shipmentId, code)
            }.onSuccess {
                _uiState.update { it.copy(isVerifyingOtp = false, otpToken = code) }
            }.onFailure { e ->
                _uiState.update {
                    // pod's own reason: wrong (with attempts left), locked, or none issued.
                    it.copy(isVerifyingOtp = false, otpError = e.httpMessage())
                }
            }
        }
    }

    /**
     * Executes full POD flow:
     * POST /v1/pods → PUT signature → PUT submit → PUT /v1/tasks/:id/complete
     * On network error, enqueues for retry and still marks submitted (optimistic).
     */
    fun submit(taskId: String) {
        val state = _uiState.value
        if (!state.canSubmit) return

        // Sample the hardware clock here — at the physical confirmation tap —
        // rather than inside the coroutine. Reading it after the launch would
        // re-sample at dispatch time, and on the offline path it would drift by
        // however long the sync queue held the item. Mirrors PickupViewModel.
        val deviceTimestamp = DateTimeFormatter.ISO_INSTANT.format(Instant.now())

        viewModelScope.launch {
            _uiState.update { it.copy(isSubmitting = true, error = null) }
            // Requests a fresh fix (balanced-power, works indoors, ~1-2 s) before
            // falling back to the cached one. getLastKnownLocation alone returns
            // whatever is in the cache — often stale or absent right after the
            // driver walks inside — and that matters more here than anywhere else:
            // PodService.initiate is idempotent per shipment, so the geofence and
            // OUT_OF_BOUNDS_HANDOVER verdicts are computed once, from this call,
            // and every later retry returns the stored result. A bad fix at this
            // moment is therefore permanent, not merely a bad first attempt.
            val loc = locationRepo.getCurrentOrLastKnownLocation()
            // Live GPS is the capture position. The task coordinates are the
            // geofence anchor and are passed separately below — they are NOT a
            // substitute for the driver's position, because sending the address
            // as the capture point makes the server's distance check compare a
            // point against itself and pass unconditionally.
            //
            // The no-fix fallback below does exactly that, and is a deliberate
            // trade-off: the geofence result is advisory (never blocks the
            // driver), so degrading it is preferable to blocking a delivery when
            // GPS is unavailable indoors. It is logged so ops can tell a real
            // 0 m reading from an absent one.
            val hasFix = loc != null && (loc.lat != 0.0 || loc.lng != 0.0)
            if (!hasFix) {
                android.util.Log.w(
                    "PodViewModel",
                    "No GPS fix at POD capture for task ${state.taskId} — " +
                    "falling back to delivery coords; geofence result is not meaningful"
                )
            }
            val captureLat = if (hasFix) loc!!.lat else state.taskLat
            val captureLng = if (hasFix) loc!!.lng else state.taskLng
            runCatching {
                repo.submitPod(
                    taskId = state.taskId,
                    shipmentId = state.shipmentId,
                    recipientName = state.recipientName,
                    captureLat = captureLat,
                    captureLng = captureLng,
                    deliveryLat = state.taskLat,
                    deliveryLng = state.taskLng,
                    photoPath = state.photoPath,
                    signaturePath = state.signaturePath,
                    otpCode = state.otpToken,
                    deviceTimestamp = deviceTimestamp,
                    // Already loaded for the OTP send; forwarding it here is what
                    // gives payments a number to send the COD receipt to.
                    customerPhone = state.recipientPhone,
                    codCollectedCents = if (state.isCod && state.codCollected) {
                        val partial = state.partialCodAmountInput.toDoubleOrNull()
                        if (!state.isPacking && partial != null && partial > 0.0) (partial * 100).roundToLong()
                        else state.codCents
                    } else null,
                    requiresPhoto = state.requiresPhoto,
                    requiresSignature = state.requiresSignature,
                )
            }.onSuccess { podId ->
                _uiState.update {
                    it.copy(isSubmitting = false, isSubmitted = true, podId = podId)
                }
            }.onFailure { e ->
                _uiState.update {
                    it.copy(
                        isSubmitting = false,
                        isSubmitted = false,
                        // The server's own words where it refused (the exact cash, say).
                        error = if (e is HttpException) e.httpMessage()
                                else "${e.javaClass.simpleName}: ${e.message ?: "submit failed"}"
                    )
                }
            }
        }
    }

    /**
     * Fail delivery — calls PUT /v1/tasks/:id/fail on the backend.
     */
    fun submitFailure(taskId: String, reason: FailureReason, onDone: () -> Unit) {
        viewModelScope.launch {
            _uiState.update { it.copy(isSubmitting = true, showFailureSheet = false) }
            runCatching {
                repo.failTask(taskId, reason.name)
            }.onSuccess {
                _uiState.update { it.copy(isSubmitting = false) }
                onDone()
            }.onFailure { e ->
                _uiState.update { it.copy(isSubmitting = false, error = e.message) }
            }
        }
    }
}

/**
 * Returns a human-readable error message from any Throwable.
 * For [HttpException] (Retrofit HTTP error responses) the JSON body is
 * read so we surface the backend's `error.message` instead of just "HTTP 500".
 * Falls back to [Throwable.message] for all other exception types.
 */
private fun Throwable.httpMessage(): String {
    if (this is HttpException) {
        val body = response()?.errorBody()?.string()?.trimIndent()
        if (!body.isNullOrBlank()) {
            // Try to extract error.message from {"error":{"code":"...","message":"..."}}
            val msg = runCatching {
                val json = org.json.JSONObject(body)
                json.optJSONObject("error")?.optString("message")
                    ?.takeIf { it.isNotBlank() }
            }.getOrNull()
            if (msg != null) return "HTTP ${code()} — $msg"
            return "HTTP ${code()} — $body"
        }
        return "HTTP ${code()}"
    }
    return message ?: toString()
}
