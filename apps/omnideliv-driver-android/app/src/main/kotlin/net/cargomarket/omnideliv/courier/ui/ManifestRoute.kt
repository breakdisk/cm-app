package net.cargomarket.omnideliv.courier.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.hilt.navigation.compose.hiltViewModel
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dagger.hilt.android.lifecycle.HiltViewModel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import net.cargomarket.omnideliv.courier.data.CourierApi
import net.cargomarket.omnideliv.courier.data.DismissedJobs
import net.cargomarket.omnideliv.courier.data.OutboundRepository
import net.cargomarket.omnideliv.courier.data.ProofEncoder
import net.cargomarket.omnideliv.courier.data.location.CourierLocationSource
import net.cargomarket.omnideliv.courier.data.DropoffDto
import net.cargomarket.omnideliv.courier.data.LineDto
import net.cargomarket.omnideliv.courier.data.ManifestDto
import net.cargomarket.omnideliv.courier.data.StopDto
import net.cargomarket.omnideliv.courier.domain.Dropoff
import net.cargomarket.omnideliv.courier.domain.ExceptionDraft
import net.cargomarket.omnideliv.courier.domain.GeofenceAdvice
import net.cargomarket.omnideliv.courier.domain.Leg
import net.cargomarket.omnideliv.courier.domain.Line
import net.cargomarket.omnideliv.courier.domain.MilestoneKind
import net.cargomarket.omnideliv.courier.domain.Manifest
import net.cargomarket.omnideliv.courier.domain.Stop
import net.cargomarket.omnideliv.courier.domain.currentLeg
import net.cargomarket.omnideliv.courier.domain.isCalledOff
import java.io.File
import javax.inject.Inject
import kotlin.coroutines.coroutineContext

/**
 * The stateful half of the manifest.
 *
 * [ManifestScreen] stays a pure function of a [Manifest], so it can be previewed
 * and reasoned about without navigation or a network. This wrapper is what knows
 * about order ids, polling and failure.
 */

/** DTO to domain. Hand-written so the wire shape can change without the UI moving. */
internal fun ManifestDto.toDomain() = Manifest(
    orderId = orderId,
    status = status,
    codAmountCents = codAmountCents,
    tripCents = tripCents,
    tipCents = tipCents,
    stops = stops.map(StopDto::toDomain),
    dropoff = dropoff.toDomain(),
)

internal fun StopDto.toDomain() = Stop(
    stopRef = stopRef,
    seq = seq,
    vendorName = vendorName,
    address = address,
    lat = lat,
    lng = lng,
    vertical = vertical,
    prepTimeMinutes = prepTimeMinutes,
    pickedUp = pickedUp,
    lines = lines.map(LineDto::toDomain),
)

internal fun LineDto.toDomain() = Line(qty = qty, itemName = itemName, modifiers = modifiers)

internal fun DropoffDto.toDomain() = Dropoff(
    stopRef = stopRef,
    lat = lat,
    lng = lng,
    customerName = customerName,
    customerPhone = customerPhone,
    notes = notes,
)

data class ManifestUiState(
    val manifest: Manifest? = null,
    /**
     * True once a fetch has failed and the manifest on screen is the last one
     * that arrived. Drives the render-cache indicator — a stale route shown as
     * live is how a courier drives to a stop that was re-sequenced.
     */
    val servedFromCache: Boolean = false,
    val loading: Boolean = true,
    /** Milestones recorded locally that the server has not accepted yet. */
    val pendingCount: Int = 0,
    /**
     * Stop refs this courier has already reported arriving at.
     *
     * Local to the session on purpose: arrival changes no server state that the
     * manifest reports back, so there is nothing to read it from. Losing it on a
     * restart costs one redundant tap, which is cheaper than inventing a field.
     */
    val arrivedStops: Set<String> = emptySet(),
    /**
     * True while the courier is being asked for a delivery photo.
     *
     * Only the dropoff asks. A pickup is witnessed by the vendor handing the
     * bag over; a doorstep is not witnessed by anyone, which is precisely why
     * the photo exists.
     */
    val capturingProof: Boolean = false,
    /** True while the courier is filling in the "Report an issue" screen. */
    val reportingIssue: Boolean = false,
    /**
     * True once this courier has reported an issue on this job in this session.
     *
     * Session-local for the same reason as [arrivedStops]: a report changes no
     * state the manifest reads back, because the job stays open until ops
     * resolves it. It drives a banner, not a gate. A second report is allowed,
     * since circumstances change at a doorstep.
     */
    val issueReported: Boolean = false,
    /** The order ended, or is no longer this courier's. Nothing left to tap. */
    val calledOff: Boolean = false,
    /** A stop was collected, so a called-off courier may be holding goods. */
    val collectedGoods: Boolean = false,
)

@HiltViewModel
class ManifestViewModel @Inject constructor(
    private val api: CourierApi,
    private val outbound: OutboundRepository,
    private val proofs: ProofEncoder,
    private val location: CourierLocationSource,
    private val dismissed: DismissedJobs,
) : ViewModel() {

    private val _state = MutableStateFlow(ManifestUiState())

    /**
     * The manifest, with the pending count folded in.
     *
     * Combined rather than stored: the count belongs to the queue, and copying
     * it into this state would give two places that could disagree about how
     * much work is unsynced.
     */
    val state: StateFlow<ManifestUiState> =
        combine(_state, outbound.pendingCount) { s, pending -> s.copy(pendingCount = pending) }
            .stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), ManifestUiState())

    private var started = false

    /**
     * Begin polling for one order.
     *
     * Guarded against restarting so a recomposition does not start a second
     * loop. The manifest is re-read rather than cached as truth, because §2 of
     * the specification has the agent rewriting a route mid-job — a cached
     * manifest would let a courier keep working a route that no longer exists.
     */
    fun start(orderId: String, assignmentId: String) {
        if (started || orderId.isBlank()) return
        started = true
        viewModelScope.launch {
            // Nothing follows a called-off job, so the poll ends with it.
            while (coroutineContext.isActive && !_state.value.calledOff) {
                refresh(orderId, assignmentId)
                delay(POLL_MS)
            }
        }
    }

    /** The courier is leaving a called-off job: do not bring them back to it. */
    fun dismiss(assignmentId: String) {
        dismissed.add(assignmentId)
    }

    /** One poll. */
    internal suspend fun refresh(orderId: String, assignmentId: String) {
        val result = runCatching { api.manifest(orderId) }
        val res = result.getOrNull()
        // A 404 alone proves nothing: just after the claim the order does not
        // know its courier yet. Only a job that was ours and that the job list
        // no longer names is withdrawn.
        if (res?.code() == 404 && _state.value.manifest != null && noLongerHeld(assignmentId)) {
            callOff(_state.value.manifest)
            return
        }
        show(res?.takeIf { it.isSuccessful }?.body()?.toDomain())
    }

    private suspend fun noLongerHeld(assignmentId: String): Boolean {
        val body = runCatching { api.myOffers() }.getOrNull()
            ?.takeIf { it.isSuccessful }
            ?.body()
        return body != null && body.claimed?.assignmentId != assignmentId
    }

    private fun show(manifest: Manifest?) {
        val state = _state.value
        when {
            // Keep what is on screen. A courier mid-route needs the stop they
            // are driving to more than they need an error page.
            manifest == null -> _state.value = state.copy(servedFromCache = true, loading = false)
            manifest.isCalledOff() -> callOff(manifest)
            else -> _state.value = state.copy(
                manifest = manifest,
                servedFromCache = false,
                loading = false,
                collectedGoods = state.collectedGoods || manifest.stops.any { it.pickedUp },
            )
        }
    }

    private fun callOff(manifest: Manifest?) {
        val state = _state.value
        _state.value = state.copy(
            manifest = manifest,
            servedFromCache = false,
            loading = false,
            calledOff = true,
            collectedGoods = state.collectedGoods || manifest?.stops?.any { it.pickedUp } == true,
            capturingProof = false,
            reportingIssue = false,
        )
    }

    /**
     * A photo was taken. Encode it, record the delivery, and let the courier go.
     *
     * The advance happens once the row is **enqueued**, never once it is
     * uploaded — that rule is why a delivery can be finished in a basement.
     * An encode that fails still records the delivery, without a proof path:
     * losing the evidence is bad, and losing the delivery is worse.
     */
    fun proofCaptured(assignmentId: String, file: File) {
        val manifest = _state.value.manifest ?: return
        val stopRef = (manifest.currentLeg() as? Leg.ToDropoff)?.dropoff?.stopRef ?: return
        _state.value = _state.value.copy(capturingProof = false)

        viewModelScope.launch {
            val encoded = runCatching { proofs.encode(file) }.getOrNull()
            outbound.record(
                MilestoneKind.DELIVERED,
                assignmentId,
                stopRef,
                proofPath = encoded?.file?.absolutePath,
            )
            runCatching { outbound.drain() }
            refresh(manifest.orderId, assignmentId)
        }
    }

    /** Deliver without a photo — a refused camera permission must not trap anyone. */
    fun proofSkipped(assignmentId: String) {
        val manifest = _state.value.manifest ?: return
        val stopRef = (manifest.currentLeg() as? Leg.ToDropoff)?.dropoff?.stopRef ?: return
        _state.value = _state.value.copy(capturingProof = false)

        viewModelScope.launch {
            outbound.record(MilestoneKind.DELIVERED, assignmentId, stopRef)
            runCatching { outbound.drain() }
            refresh(manifest.orderId, assignmentId)
        }
    }

    fun openIssue() {
        _state.value = _state.value.copy(reportingIssue = true)
    }

    fun cancelIssue() {
        _state.value = _state.value.copy(reportingIssue = false)
    }

    /**
     * The courier sent a report. Queue it and return them to the order.
     *
     * Same enqueue-then-move-on rule as every milestone: the courier is back on
     * the manifest the moment the row is on disk, whether or not there is
     * signal. The timestamp is captured here, at the tap, *before* the location
     * fix is awaited: a slow fix (up to its timeout) must not shift the
     * physical-event time. A missing fix is sent as null; the server accepts it.
     */
    fun reportIssue(assignmentId: String, draft: ExceptionDraft) {
        _state.value = _state.value.copy(reportingIssue = false, issueReported = true)
        val atMillis = System.currentTimeMillis()
        viewModelScope.launch {
            val fix = runCatching { location.currentFix() }.getOrNull()
            outbound.recordException(assignmentId, draft, fix = fix, atMillis = atMillis)
            runCatching { outbound.drain() }
        }
    }

    /**
     * Record the next milestone for whatever the courier is doing.
     *
     * Enqueued, never sent directly. The courier moves on immediately and the
     * queue is what gets it to the server — which is the whole reason a delivery
     * can be finished in a basement. The optimistic refresh afterwards is a
     * courtesy; the record is already safe on disk.
     *
     * The device timestamp is taken inside `record`, at this instant, because
     * this call *is* the physical event.
     */
    /** Report arriving at the stop currently in focus. */
    fun arrived(assignmentId: String) {
        val manifest = _state.value.manifest ?: return
        val stopRef = when (val leg = manifest.currentLeg()) {
            is Leg.ToPickup -> leg.stop.stopRef
            is Leg.ToDropoff -> leg.dropoff.stopRef
            Leg.Done -> return
        }
        if (_state.value.calledOff) return
        if (stopRef in _state.value.arrivedStops) return

        _state.value = _state.value.copy(arrivedStops = _state.value.arrivedStops + stopRef)
        viewModelScope.launch {
            outbound.record(MilestoneKind.ARRIVED, assignmentId, stopRef)
            runCatching { outbound.drain() }
        }
    }

    fun advance(assignmentId: String) {
        val manifest = _state.value.manifest ?: return
        if (_state.value.calledOff) return
        val (kind, stopRef) = when (val leg = manifest.currentLeg()) {
            is Leg.ToPickup -> MilestoneKind.COLLECTED to leg.stop.stopRef
            is Leg.ToDropoff -> MilestoneKind.DELIVERED to leg.dropoff.stopRef
            Leg.Done -> return
        }

        // A delivery asks for a photo first. A pickup does not: the vendor
        // handing the bag over is the witness, and a doorstep has none.
        if (kind == MilestoneKind.DELIVERED) {
            _state.value = _state.value.copy(capturingProof = true)
            return
        }

        if (kind == MilestoneKind.COLLECTED) {
            _state.value = _state.value.copy(collectedGoods = true)
        }
        viewModelScope.launch {
            outbound.record(kind, assignmentId, stopRef)
            // Best-effort. A failure here changes nothing: the row is on disk
            // and the worker will carry it.
            runCatching { outbound.drain() }
            // Re-read so a leg the server accepted stops showing as outstanding
            // without waiting out the poll interval.
            _state.value.manifest?.orderId?.let { refresh(it, assignmentId) }
        }
    }

    private companion object {
        /**
         * Ten seconds while the screen is open. The spec's adaptive schedule
         * (10s near a stop, 30s otherwise, none in the background) needs the
         * location service to say how near "near" is; until that is wired this
         * is the shorter of the two, which is the safe direction — it costs
         * data, not correctness.
         */
        const val POLL_MS = 10_000L
    }
}

/**
 * Named `ManifestRoute`, not a second `ManifestScreen` overload.
 *
 * Two same-named composables in one package differing only by parameter list is
 * a resolution bug waiting for someone to add a default argument.
 */
@Composable
fun ManifestRoute(
    orderId: String,
    assignmentId: String,
    onFinished: () -> Unit,
    vm: ManifestViewModel = hiltViewModel(),
) {
    val state by vm.state.collectAsState()

    if (state.reportingIssue) {
        IssueScreen(
            onSubmit = { draft -> vm.reportIssue(assignmentId, draft) },
            onCancel = vm::cancelIssue,
        )
        return
    }

    if (state.capturingProof) {
        ProofScreen(
            onCaptured = { file -> vm.proofCaptured(assignmentId, file) },
            onSkip = { vm.proofSkipped(assignmentId) },
        )
        return
    }

    // In an effect rather than in composition: composition can run many times
    // and must stay free of side effects. Keyed on the order, which is fixed for
    // this screen's lifetime, so the poll starts once.
    LaunchedEffect(orderId) { vm.start(orderId, assignmentId) }

    ManifestScreen(
        manifest = state.manifest,
        advice = GeofenceAdvice.NoFix,
        servedFromCache = state.servedFromCache,
        pendingCount = state.pendingCount,
        onAdvance = { vm.advance(assignmentId) },
        // The job is over. Going back on duty is the only thing left, and until
        // this existed there was nothing to tap: the button was disabled and
        // the shift screen had been popped off the back stack at claim time.
        onFinish = {
            if (state.calledOff) vm.dismiss(assignmentId)
            onFinished()
        },
        calledOff = state.calledOff,
        collectedGoods = state.collectedGoods,
        arrivedHere = state.manifest?.currentLeg()?.let { leg ->
            when (leg) {
                is Leg.ToPickup -> leg.stop.stopRef in state.arrivedStops
                is Leg.ToDropoff -> leg.dropoff.stopRef in state.arrivedStops
                Leg.Done -> true
            }
        } ?: false,
        onArrived = { vm.arrived(assignmentId) },
        onIssue = vm::openIssue,
        issueReported = state.issueReported,
    )
}
