package io.logisticos.driver.feature.profile.presentation

import io.logisticos.driver.core.network.auth.ServerSignOut
import io.logisticos.driver.core.network.auth.SessionManager
import io.logisticos.driver.core.network.service.DriverOpsApiService
import io.logisticos.driver.core.network.service.HomeMoveApiService
import io.logisticos.driver.core.network.service.IdentityApiService
import io.logisticos.driver.core.network.service.PaymentsApiService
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

    @BeforeEach fun setUp() { Dispatchers.setMain(UnconfinedTestDispatcher()) }
    @AfterEach fun tearDown() { Dispatchers.resetMain() }

    @Test
    fun `logout reads the refresh token before clearing and then tells the server`() {
        every { sessionManager.getRefreshToken() } returns "refresh-1"
        val vm = ProfileViewModel(
            sessionManager, identityApi, driverOpsApi, paymentsApi, okHttpClient, homeMoveApi, serverSignOut,
        )

        vm.logout()

        verifyOrder {
            sessionManager.getRefreshToken()
            sessionManager.clearSession()
            serverSignOut.send("refresh-1")
        }
    }
}
