package io.logisticos.driver.feature.pickup.presentation

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dagger.hilt.android.lifecycle.HiltViewModel
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.feature.pickup.data.PickupRepository
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.format.DateTimeFormatter
import javax.inject.Inject

/**
 * AR-measured dimensioning carried back from BoxMeasureScreen (VERIFY) into the POP
 * flow. Encoded as a "l|w|h|cbm|vol|qty|integrity" string in the pickup back-stack's
 * SavedStateHandle so it survives the round-trip without a cross-feature dependency.
 */
data class BoxAuditDims(
    val lengthCm: Double,
    val widthCm: Double,
    val heightCm: Double,
    val cbm: Double,
    val volumetricWeightKg: Double,
    val quantity: Int,
    val integrity: String,
) {
    companion object {
        fun fromEncoded(raw: String?): BoxAuditDims? {
            val p = raw?.split("|") ?: return null
            if (p.size < 7) return null
            return runCatching {
                BoxAuditDims(
                    lengthCm = p[0].toDouble(), widthCm = p[1].toDouble(), heightCm = p[2].toDouble(),
                    cbm = p[3].toDouble(), volumetricWeightKg = p[4].toDouble(),
                    quantity = p[5].toInt(), integrity = p[6],
                )
            }.getOrNull()
        }
    }
}

data class PickupUiState(
    val task: TaskEntity? = null,
    val awbScanned: Boolean = false,
    val scannedAwb: String = "",
    val awbMismatch: Boolean = false,
    val photoPath: String? = null,
    val isConfirming: Boolean = false,
    val isCompleted: Boolean = false,
    val error: String? = null,
    /**
     * A whole-home move's survey addition still waiting on the customer: the
     * hard stop. Pickup can't be confirmed until they approve or decline it.
     */
    val addendumHold: io.logisticos.driver.core.network.service.AddendumDto? = null,
) {
    val canConfirm: Boolean get() = awbScanned && !awbMismatch && addendumHold == null
}

@HiltViewModel
class PickupViewModel @Inject constructor(
    private val repo: PickupRepository,
    private val locationRepo: LocationRepository,
    private val homeApi: io.logisticos.driver.core.network.service.HomeMoveApiService,
) : ViewModel() {

    private val _uiState = MutableStateFlow(PickupUiState())
    val uiState: StateFlow<PickupUiState> = _uiState.asStateFlow()

    fun load(taskId: String) {
        viewModelScope.launch {
            val task = repo.observeTask(taskId).filterNotNull().first()
            // Auto-confirm AWB when there's no scannable tracking number.
            // task.awb falls back to shipmentId (a UUID) when no real AWB was
            // assigned — drivers can't scan a UUID. Treat blank or UUID-format
            // AWBs as "no scan required" so the Confirm button is immediately
            // active. Real carrier AWBs (e.g. CM-PHL-S0012345) still require
            // the driver to scan or type them.
            val awbIsReal = task.awb.isNotBlank() && !isUuidFormat(task.awb)
            _uiState.update { it.copy(task = task, awbScanned = !awbIsReal, awbMismatch = false) }
            repo.transitionToInProgress(taskId)
            checkAddendum()
        }
    }

    /**
     * Whether a whole-home move's survey addition is still waiting on the
     * customer. Any other shipment has no home move (404), and an unreachable
     * server doesn't block a pickup: the lead's survey screen shows the stop too.
     */
    fun checkAddendum() {
        val shipmentId = _uiState.value.task?.shipmentId ?: return
        viewModelScope.launch {
            val a = runCatching { homeApi.addendum(shipmentId).data }.getOrNull()
            _uiState.update { it.copy(addendumHold = a?.takeIf { x -> x.status == "pending" }) }
        }
    }

    private fun isUuidFormat(s: String): Boolean =
        Regex("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", RegexOption.IGNORE_CASE).matches(s)

    fun onAwbScanned(scanned: String) {
        val expected = _uiState.value.task?.awb ?: ""
        val match = scanned.trim().equals(expected.trim(), ignoreCase = true)
        _uiState.update {
            it.copy(
                scannedAwb = scanned,
                awbScanned = match,
                awbMismatch = scanned.isNotBlank() && !match
            )
        }
    }

    /** True while the verdict on screen came from typing, not the camera. */
    private var typedVerdict = false

    /**
     * Manual AWB entry. The comparison runs by itself the moment the typed
     * text is as long as the expected AWB — no tap on the check mark. Editing
     * away from that length clears a verdict that typing produced, so a
     * half-corrected entry never keeps showing the old match or mismatch.
     */
    fun onManualAwbTyped(typed: String) {
        val expected = _uiState.value.task?.awb?.trim().orEmpty()
        val text = typed.trim()
        if (expected.isNotEmpty() && text.length == expected.length) {
            onAwbScanned(text)
            typedVerdict = true
        } else if (typedVerdict) {
            onAwbScanned("")
            typedVerdict = false
        }
    }

    fun onPhotoCaptured(path: String) {
        _uiState.update { it.copy(photoPath = path) }
    }

    fun confirmPickup(taskId: String, auditDims: BoxAuditDims? = null) {
        val state = _uiState.value
        val task  = state.task ?: return
        if (!state.canConfirm) return

        // Capture ISO-8601 device timestamp at the moment the driver taps Confirm.
        // This is the canonical chain-of-custody event time forwarded to the POP
        // record and the PickupCaptured Kafka event.
        val deviceTimestamp = DateTimeFormatter.ISO_INSTANT.format(Instant.now())

        viewModelScope.launch {
            _uiState.update { it.copy(isConfirming = true) }
            // Use real GPS when available; fall back to task coordinates when device
            // has no fix (cold start, GPS blocked indoors). The backend geofence gate
            // is the authoritative accuracy check — we just provide the best fix we have.
            // Fresh fix first — same reasoning as PodViewModel: initiatePop is
            // idempotent, so this call's position is what the POP's geofence and
            // OUT_OF_BOUNDS_HANDOVER flags are computed from, permanently.
            val loc = locationRepo.getCurrentOrLastKnownLocation()
            val captureLat = loc?.lat?.takeIf { it != 0.0 } ?: task.lat
            val captureLng = loc?.lng?.takeIf { it != 0.0 } ?: task.lng
            runCatching {
                repo.confirmPickup(
                    taskId          = taskId,
                    shipmentId      = task.shipmentId,
                    // Use scannedAwb when a real scan happened; fall back to task AWB
                    // for auto-confirmed UUID AWBs (repo will also do this, belt+braces).
                    scannedAwb      = state.scannedAwb.ifBlank { task.awb },
                    captureLat      = captureLat,
                    captureLng      = captureLng,
                    pickupLat       = task.lat,
                    pickupLng       = task.lng,
                    photoPath       = state.photoPath,
                    deviceTimestamp = deviceTimestamp,
                    verifiedLengthCm   = auditDims?.lengthCm,
                    verifiedWidthCm    = auditDims?.widthCm,
                    verifiedHeightCm   = auditDims?.heightCm,
                    verifiedCbm        = auditDims?.cbm,
                    volumetricWeightKg = auditDims?.volumetricWeightKg,
                    boxQuantity        = auditDims?.quantity,
                    dimensionIntegrity = auditDims?.integrity,
                )
            }.onSuccess {
                // Set isCompleted=true and let the UI drive navigation via the
                // "Continue" button on the success overlay. Do NOT call onDone()
                // here — doing so navigates away before Compose recomposes, so the
                // "Pickup Confirmed" screen never renders (race condition).
                _uiState.update { it.copy(isConfirming = false, isCompleted = true) }
            }.onFailure { e ->
                _uiState.update { it.copy(isConfirming = false, error = e.message) }
            }
        }
    }
}
