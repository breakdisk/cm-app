package io.logisticos.driver.feature.pickup.presentation

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dagger.hilt.android.lifecycle.HiltViewModel
import io.logisticos.driver.core.common.AwbServiceCode
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.feature.pickup.data.BoxPricing
import io.logisticos.driver.feature.pickup.data.PickupRepository
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.filterNotNull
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

/** What this pickup asks of the driver in money. */
sealed interface PickupPayment {
    data object None : PickupPayment
    data class Collect(val cents: Long, val currency: String) : PickupPayment
    data object PaidOnline : PickupPayment
    /** A balikbayan box the server has not answered for. */
    data object Unknown : PickupPayment
}

/** "Box is a different size": choosing the sizes, then showing the price. */
data class RepriceState(
    val popId: String,
    val choices: io.logisticos.driver.core.network.service.BoxSizesData,
    /** One per box; null until the driver picks it. */
    val selected: List<String?>,
    /** The new price, once asked: the screen the customer is shown. */
    val quote: io.logisticos.driver.core.network.service.BoxPriceData? = null,
    val error: String? = null,
) {
    val sizeIds: List<String>? get() = selected.filterNotNull().takeIf { it.size == selected.size }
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
    val paymentChecking: Boolean = false,
    /** The amount the driver ticked as received; only counts while it is still due. */
    val tickedPayment: PickupPayment.Collect? = null,
    val reprice: RepriceState? = null,
    val repriceBusy: Boolean = false,
    /** Why the price was not opened or changed, shown on the pickup screen. */
    val repriceNote: String? = null,
    /** The server has no repricing, so it is not offered. */
    val repriceUnsupported: Boolean = false,
) {
    /** A box with cash due, or paid by card, may turn out another size. */
    val canReprice: Boolean get() = !repriceUnsupported &&
        (payment is PickupPayment.Collect || payment == PickupPayment.PaidOnline)
    val payment: PickupPayment get() {
        val t = task?.takeIf { it.taskType == TaskType.PICKUP } ?: return PickupPayment.None
        val due = t.pickupDueCents
        return when {
            due == null ->
                if (AwbServiceCode.fromAwb(t.awb) == AwbServiceCode.BALIKBAYAN) PickupPayment.Unknown
                else PickupPayment.None
            due > 0 -> PickupPayment.Collect(due, t.pickupCurrency ?: "PHP")
            t.pickupPaidOnline -> PickupPayment.PaidOnline
            else -> PickupPayment.None
        }
    }
    val cashReceived: Boolean get() = tickedPayment != null && tickedPayment == payment
    val canConfirm: Boolean get() = awbScanned && !awbMismatch && addendumHold == null &&
        payment != PickupPayment.Unknown && (payment !is PickupPayment.Collect || cashReceived)
}

internal const val KEEPS_PRICE = "This box keeps its booked price."
internal const val NEEDS_CONNECTION =
    "A new price needs a connection. Move to where there is signal and try again."
internal const val DECLINED =
    "Nothing changed: the booked price still applies. If you can't take the box, go back to the stop screen."

@HiltViewModel
class PickupViewModel @Inject constructor(
    private val repo: PickupRepository,
    private val locationRepo: LocationRepository,
    private val homeApi: io.logisticos.driver.core.network.service.HomeMoveApiService,
) : ViewModel() {

    private val _uiState = MutableStateFlow(PickupUiState())
    val uiState: StateFlow<PickupUiState> = _uiState.asStateFlow()

    private var taskJob: Job? = null

    fun load(taskId: String) {
        taskJob?.cancel()
        taskJob = viewModelScope.launch {
            var opened = false
            // Followed, not read once: the amount due can change while open.
            repo.observeTask(taskId).filterNotNull().collect { task ->
                if (!opened) {
                    opened = true
                    onOpened(taskId, task)
                } else {
                    _uiState.update {
                        val next = it.copy(task = task)
                        // A changed amount clears the tick for good.
                        if (next.cashReceived) next else next.copy(tickedPayment = null)
                    }
                }
            }
        }
    }

    private fun onOpened(taskId: String, task: TaskEntity) {
        // Auto-confirm AWB when there's no scannable tracking number.
        // task.awb falls back to shipmentId (a UUID) when no real AWB was
        // assigned — drivers can't scan a UUID. Treat blank or UUID-format
        // AWBs as "no scan required" so the Confirm button is immediately
        // active. Real carrier AWBs (e.g. CM-PHL-S0012345) still require
        // the driver to scan or type them.
        val awbIsReal = task.awb.isNotBlank() && !isUuidFormat(task.awb)
        _uiState.update {
            val next = it.copy(task = task, awbScanned = !awbIsReal, awbMismatch = false)
            if (next.cashReceived) next else next.copy(tickedPayment = null)
        }
        viewModelScope.launch {
            repo.transitionToInProgress(taskId)
            checkAddendum()
        }
        refreshPayment()
    }

    /** Ask the server again what is due at this pickup. */
    fun refreshPayment() {
        val taskId = _uiState.value.task?.id ?: return
        viewModelScope.launch {
            _uiState.update { it.copy(paymentChecking = true) }
            runCatching { repo.refreshPickupPayment(taskId) }
            _uiState.update { it.copy(paymentChecking = false) }
        }
    }

    /** "I received this amount in cash." */
    fun onCashReceived(received: Boolean) {
        _uiState.update {
            it.copy(tickedPayment = (it.payment as? PickupPayment.Collect).takeIf { received })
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

    // ── Box is a different size ──────────────────────────────────────────────

    fun openReprice() {
        val state = _uiState.value
        val task = state.task ?: return
        if (!state.canReprice || state.repriceBusy) return
        val deviceTimestamp = DateTimeFormatter.ISO_INSTANT.format(Instant.now())
        viewModelScope.launch {
            _uiState.update { it.copy(repriceBusy = true, repriceNote = null) }
            val loc = locationRepo.getCurrentOrLastKnownLocation()
            val answer = repo.boxSizes(
                task.id,
                loc?.lat?.takeIf { it != 0.0 } ?: task.lat,
                loc?.lng?.takeIf { it != 0.0 } ?: task.lng,
                deviceTimestamp,
            )
            _uiState.update {
                val next = it.copy(repriceBusy = false)
                when (answer) {
                    is BoxPricing.Ok -> next.copy(
                        reprice = RepriceState(
                            popId = answer.data.popId,
                            choices = answer.data.sizes,
                            selected = List(answer.data.sizes.boxes.coerceAtLeast(1)) { null },
                        )
                    )
                    BoxPricing.Unsupported -> next.copy(repriceUnsupported = true)
                    BoxPricing.NotRepriceable -> next.copy(repriceNote = KEEPS_PRICE)
                    BoxPricing.PriceChanged -> next.copy(repriceNote = "The price changed. Try again.")
                    BoxPricing.Offline -> next.copy(repriceNote = NEEDS_CONNECTION)
                    is BoxPricing.Failed -> next.copy(repriceNote = answer.message)
                }
            }
        }
    }

    fun selectBoxSize(box: Int, sizeId: String) {
        _uiState.update {
            val r = it.reprice ?: return@update it
            it.copy(reprice = r.copy(selected = r.selected.mapIndexed { i, s -> if (i == box) sizeId else s }, error = null))
        }
    }

    fun showNewPrice() {
        val r = _uiState.value.reprice ?: return
        val ids = r.sizeIds ?: return
        if (_uiState.value.repriceBusy) return
        viewModelScope.launch {
            _uiState.update { it.copy(repriceBusy = true, reprice = it.reprice?.copy(error = null)) }
            applyQuote(repo.quoteBoxPrice(r.popId, ids), changed = false)
        }
    }

    /** "Customer agrees": the shown total becomes the amount to collect. */
    fun agreeNewPrice() {
        val state = _uiState.value
        val r = state.reprice ?: return
        val quote = r.quote ?: return
        val ids = r.sizeIds ?: return
        val taskId = state.task?.id ?: return
        if (state.repriceBusy) return
        viewModelScope.launch {
            _uiState.update { it.copy(repriceBusy = true, reprice = it.reprice?.copy(error = null)) }
            when (val answer = repo.agreeBoxPrice(taskId, r.popId, ids, quote.totalCents)) {
                is BoxPricing.Ok -> _uiState.update { it.copy(repriceBusy = false, reprice = null) }
                BoxPricing.PriceChanged -> applyQuote(repo.quoteBoxPrice(r.popId, ids), changed = true)
                else -> {
                    applyQuote(answer, changed = false)
                    // The answer may have been lost after the server stored it.
                    runCatching { repo.refreshPickupPayment(taskId) }
                }
            }
        }
    }

    private fun applyQuote(
        answer: BoxPricing<io.logisticos.driver.core.network.service.BoxPriceData>,
        changed: Boolean,
    ) {
        _uiState.update {
            val next = it.copy(repriceBusy = false)
            val r = it.reprice ?: return@update next
            when (answer) {
                is BoxPricing.Ok -> next.copy(
                    reprice = r.copy(quote = answer.data, error = if (changed) "The price changed. This is the newest one." else null)
                )
                BoxPricing.NotRepriceable -> next.copy(reprice = null, repriceNote = KEEPS_PRICE)
                BoxPricing.Unsupported -> next.copy(reprice = null, repriceUnsupported = true)
                BoxPricing.Offline -> next.copy(reprice = r.copy(error = NEEDS_CONNECTION))
                // A price that moved and could not be read again is not one to agree to.
                BoxPricing.PriceChanged -> next.copy(reprice = r.copy(quote = null, error = "The price changed. Ask for it again."))
                is BoxPricing.Failed -> next.copy(reprice = r.copy(error = answer.message))
            }
        }
    }

    /** "Customer does not agree": nothing was stored. */
    fun declineNewPrice() {
        _uiState.update { it.copy(reprice = null, repriceNote = DECLINED) }
    }

    fun closeReprice() {
        if (_uiState.value.repriceBusy) return
        _uiState.update { it.copy(reprice = null) }
    }

    fun onPhotoCaptured(path: String) {
        _uiState.update { it.copy(photoPath = path) }
    }

    fun confirmPickup(taskId: String, auditDims: BoxAuditDims? = null) {
        val state = _uiState.value
        val task  = state.task ?: return
        if (!state.canConfirm || state.isConfirming || state.isCompleted) return
        // Fixed here, with the tap: the queued submit carries this figure.
        val cashCents = (state.payment as? PickupPayment.Collect)?.cents

        // Capture ISO-8601 device timestamp at the moment the driver taps Confirm.
        // This is the canonical chain-of-custody event time forwarded to the POP
        // record and the PickupCaptured Kafka event.
        val deviceTimestamp = DateTimeFormatter.ISO_INSTANT.format(Instant.now())

        viewModelScope.launch {
            _uiState.update { it.copy(isConfirming = true, error = null) }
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
                    cashCollectedCents = cashCents,
                )
            }.onSuccess {
                // Set isCompleted=true and let the UI drive navigation via the
                // "Continue" button on the success overlay. Do NOT call onDone()
                // here — doing so navigates away before Compose recomposes, so the
                // "Pickup Confirmed" screen never renders (race condition).
                _uiState.update { it.copy(isConfirming = false, isCompleted = true) }
            }.onFailure { e ->
                _uiState.update { it.copy(isConfirming = false, error = e.message, tickedPayment = null) }
            }
        }
    }
}
