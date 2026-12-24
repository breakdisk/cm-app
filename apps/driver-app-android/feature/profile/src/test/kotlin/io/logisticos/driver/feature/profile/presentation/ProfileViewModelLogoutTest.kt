package io.logisticos.driver.feature.profile.presentation

import io.logisticos.driver.core.database.dao.SyncQueueDao
import io.logisticos.driver.core.database.entity.SyncAction
import io.logisticos.driver.core.network.auth.ServerSignOut
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.core.network.service.IdentityApiService
import io.logisticos.driver.core.network.service.PaymentsApiService
import io.mockk.coEvery
import io.mockk.every
import io.mockk.mockk
import io.mockk.verifyOrder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import okhttp3.OkHttpClient
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

@OptIn(ExperimentalCoroutinesApi::class)
class ProfileViewModelLogoutTest {
    private val sessionManager: SessionManager = mockk(relaxed = true)
    private val serverSignOut: ServerSignOut = mockk(relaxed = true)
    private val okHttpClient: OkHttpClient = mockk(relaxed = true)
    // Unstubbed on purpose: the screen's loads are best-effort and swallow it.
    private val identityApi: IdentityApiService = mockk()
    private val driverOpsApi: DriverOpsApiService = mockk()
    private val paymentsApi: PaymentsApiService = mockk()
    private val homeMoveApi: HomeMoveApiService = mockk()

    private val syncQueue: SyncQueueDao = mockk()

    private fun viewModel() = ProfileViewModel(
        sessionManager, identityApi, driverOpsApi, paymentsApi, okHttpClient, homeMoveApi, serverSignOut, syncQueue,
    )

    private fun queued(vararg payloads: String, action: SyncAction = SyncAction.POP_SUBMIT) {
        coEvery { syncQueue.payloadsFor(any()) } returns emptyList()
        coEvery { syncQueue.payloadsFor(action) } returns payloads.toList()
    }

    @Test
    fun `signing out warns while confirmed cash is unsent`() {
        queued("""{"taskId":"t1","cashCollectedCents":""}""", """{"taskId":"t2","cashCollectedCents":"50000"}""")
        val vm = viewModel()
        var left = false
        vm.requestLogout { left = true }
        assertTrue(vm.uiState.value.warnUnsentCash)
        assertFalse(left)
        vm.dismissUnsentCashWarning()
        assertFalse(vm.uiState.value.warnUnsentCash)
    }

    @Test
    fun `signing out warns while delivery cash is unsent`() {
        queued("""{"taskId":"t1","cashCollectedCents":"50000"}""", action = SyncAction.POD_SUBMIT)
        val vm = viewModel()
        vm.requestLogout { }
        assertTrue(vm.uiState.value.warnUnsentCash)
    }

    @Test
    fun `no warning when no cash is waiting`() {
        queued("""{"taskId":"t1","cashCollectedCents":""}""")
        val vm = viewModel()
        var left = false
        vm.requestLogout { left = true }
        assertTrue(left)
        assertFalse(vm.uiState.value.warnUnsentCash)
    }

    @BeforeEach fun setUp() { Dispatchers.setMain(UnconfinedTestDispatcher()) }
    @AfterEach fun tearDown() { Dispatchers.resetMain() }

    @Test
    fun `logout reads the refresh token before clearing and then tells the server`() {
        every { sessionManager.getRefreshToken() } returns "refresh-1"
        val vm = viewModel()

        vm.logout()

        verifyOrder {
            sessionManager.getRefreshToken()
            sessionManager.clearSession()
            serverSignOut.send("refresh-1")
        }
    }
}
