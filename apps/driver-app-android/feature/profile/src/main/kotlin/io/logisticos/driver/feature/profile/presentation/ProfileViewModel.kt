package io.logisticos.driver.feature.profile.presentation

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dagger.hilt.android.lifecycle.HiltViewModel
import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.dao.hasUnsentCash
import io.logisticos.driver.core.network.auth.ServerSignOut
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DailyEarningItem
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.core.network.service.IdentityApiService
import io.logisticos.driver.core.network.service.PaymentsApiService
import okhttp3.OkHttpClient
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import javax.inject.Inject

data class ProfileUiState(
    val displayName: String = "",
    val email: String = "",
    val phone: String = "",
    /** Raw IDs from SessionManager — shown as fallback while profile loads. */
    val driverId: String = "",
    val tenantId: String = "",
    val isOfflineMode: Boolean = false,
    val isLoading: Boolean = false,
    // ── Financial section ────────────────────────────────────────────────────
    /** True for part-time (gig) drivers — gates the Earnings card. Full-time
     *  drivers never see payout figures (only the COD cash position). */
    val isGigWorker: Boolean = false,
    val todayCents: Long = 0L,
    val weekCents: Long = 0L,
    /** Cents the driver currently owes the hub (open COD ledger balance). */
    val openBalanceCents: Long = 0L,
    /** Number of COD/pickup debits behind that balance — "from N deliveries". */
    val openDebitCount: Int = 0,
    /** Last 7 calendar days of earnings — drives the sparkline on the Earnings card. */
    val dailyEarnings: List<DailyEarningItem> = emptyList(),
    // ── Whole-home moves ─────────────────────────────────────────────────────
    /** Onboarded by operations for whole-home moves — gates the Home moves card. */
    val isHomeLead: Boolean = false,
    /** Home moves this lead has reserved and not yet run. */
    val reservedHomeMoves: Int = 0,
    /** Sign-out was asked for while confirmed cash is still unsent. */
    val warnUnsentCash: Boolean = false,
)

@HiltViewModel
class ProfileViewModel @Inject constructor(
    val sessionManager: SessionManager,
    private val identityApi: IdentityApiService,
    private val driverOpsApi: DriverOpsApiService,
    private val paymentsApi: PaymentsApiService,
    private val okHttpClient: OkHttpClient,
    private val homeMoveApi: HomeMoveApiService,
    private val serverSignOut: ServerSignOut,
    private val syncQueueDao: SyncQueueDao,
) : ViewModel() {

    private val _uiState = MutableStateFlow(
        ProfileUiState(
            driverId = sessionManager.getDriverId() ?: "",
            tenantId = sessionManager.getTenantId() ?: "",
            isOfflineMode = sessionManager.isOfflineModeActive()
        )
    )
    val uiState: StateFlow<ProfileUiState> = _uiState.asStateFlow()

    init {
        // Don't block profile loading on offline mode — the request will simply
        // fail silently and the raw IDs from SessionManager remain visible.
        loadProfile()
        loadFinancials()
        loadHomeMoves()
    }

    /**
     * Best-effort, like the financials: a driver not onboarded as a provider
     * (404) or a dispatch outage simply hides the card.
     */
    private fun loadHomeMoves() {
        viewModelScope.launch {
            val lead = runCatching { homeMoveApi.myProvider().data.profile.serviceLines.contains("home_move") }
                .getOrDefault(false)
            if (!lead) return@launch
            _uiState.update { it.copy(isHomeLead = true) }
            runCatching { homeMoveApi.myReservations().data }
                .onSuccess { moves -> _uiState.update { it.copy(reservedHomeMoves = moves.count { m -> !m.activated }) } }
        }
    }

    private fun loadProfile() {
        viewModelScope.launch {
            _uiState.update { it.copy(isLoading = true) }
            runCatching { identityApi.getMe() }
                .onSuccess { resp ->
                    val user = resp.data
                    _uiState.update {
                        it.copy(
                            displayName = "${user.firstName} ${user.lastName}".trim(),
                            email       = user.email,
                            phone       = user.phoneNumber ?: "",
                            isLoading   = false
                        )
                    }
                }
                .onFailure {
                    // Profile fetch is best-effort — silently fall back to IDs.
                    _uiState.update { it.copy(isLoading = false) }
                }
        }
    }

    /**
     * Financial summary — three independent best-effort fetches. Each failure
     * leaves its section at the zero default (cards hide on zero), so a
     * payments outage never breaks the profile screen.
     */
    private fun loadFinancials() {
        viewModelScope.launch {
            runCatching { driverOpsApi.getMyProfile() }
                .onSuccess { r ->
                    _uiState.update { it.copy(isGigWorker = r.data.driverType == "part_time") }
                }
        }
        viewModelScope.launch {
            runCatching { driverOpsApi.getMyEarnings(limit = 1) }
                .onSuccess { r ->
                    _uiState.update { it.copy(
                        todayCents    = r.data.todayCents,
                        weekCents     = r.data.weekCents,
                        dailyEarnings = r.data.daily,
                    ) }
                }
        }
        viewModelScope.launch {
            runCatching { paymentsApi.getMyLedger() }
                .onSuccess { r ->
                    _uiState.update { it.copy(
                        openBalanceCents = r.data.openBalanceCents,
                        openDebitCount   = r.data.openEntries.count { e -> e.amountCents > 0 },
                    ) }
                }
        }
    }

    /** Runs [proceed], unless confirmed cash is unsent: then warns first. */
    fun requestLogout(proceed: () -> Unit) {
        viewModelScope.launch {
            val unsent = runCatching { syncQueueDao.hasUnsentCash() }.getOrDefault(false)
            if (unsent) _uiState.update { it.copy(warnUnsentCash = true) } else proceed()
        }
    }

    fun dismissUnsentCashWarning() {
        _uiState.update { it.copy(warnUnsentCash = false) }
    }

    /**
     * Cancels all in-flight OkHttp calls THEN clears the session.
     * Order matters: cancelAll() unblocks any TokenAuthenticator.runBlocking
     * threads that occupy dispatcher slots waiting for a token refresh — without
     * this, sendOtp on the login screen queues forever behind them.
     *
     * The server is told last and not waited for, so this works offline.
     */
    fun logout() {
        okHttpClient.dispatcher.cancelAll()
        val refreshToken = sessionManager.getRefreshToken()
        sessionManager.clearSession()
        serverSignOut.send(refreshToken)
    }
}
