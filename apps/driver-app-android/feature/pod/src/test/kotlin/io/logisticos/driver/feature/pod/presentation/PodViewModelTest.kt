package io.logisticos.driver.feature.pod.presentation

import app.cash.turbine.test
import io.logisticos.driver.core.database.entity.TaskEntity
import io.logisticos.driver.core.database.entity.TaskStatus
import io.logisticos.driver.core.location.LatLng
import io.logisticos.driver.core.location.LocationRepository
import io.logisticos.driver.feature.delivery.data.DeliveryRepository
import io.logisticos.driver.feature.delivery.data.OtpGenerateResult
import io.mockk.coEvery
import io.mockk.coVerify
import io.mockk.every
import io.mockk.mockk
import io.mockk.mockkConstructor
import io.mockk.slot
import io.mockk.unmockkConstructor
import okhttp3.ResponseBody.Companion.toResponseBody
import retrofit2.HttpException
import retrofit2.Response
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PodViewModelTest {

    private val testDispatcher = UnconfinedTestDispatcher()
    private val repo: DeliveryRepository = mockk(relaxed = true)
    private val locationRepo: LocationRepository = mockk(relaxed = true)
    private lateinit var vm: PodViewModel

    /** Delivery address stored on the task — the geofence anchor. */
    private val deliveryLat = 14.5995
    private val deliveryLng = 120.9842

    /** Where the driver actually is — deliberately ~1 km from the address so a
     *  self-comparison bug shows up as a 0 m distance instead of a real one. */
    private val driverLat = 14.6085
    private val driverLng = 120.9842

    private fun task() = TaskEntity(
        id = "t1",
        shipmentId = "s1",
        awb = "CM-PH1-S0001234X",
        recipientName = "Ana Cruz",
        recipientPhone = "+639170000000",
        address = "123 Rizal Ave",
        lat = deliveryLat,
        lng = deliveryLng,
        status = TaskStatus.IN_PROGRESS,
        stopOrder = 1,
        syncedAt = null,
    )

    @BeforeEach
    fun setUp() {
        Dispatchers.setMain(testDispatcher)
        // observeTask is a plain function returning a Flow, not a suspend fun.
        every { repo.observeTask("t1") } returns flowOf(task())
        vm = PodViewModel(repo, locationRepo)
        vm.setRequirements(
            taskId = "t1",
            shipmentId = "s1",
            recipientName = "Ana Cruz",
            requiresPhoto = true,
            requiresSignature = true,
            requiresOtp = false,
        )
    }

    @AfterEach
    fun tearDown() {
        Dispatchers.resetMain()
    }

    // ── Delivery PIN ─────────────────────────────────────────────────────────

    private fun requirePin() {
        vm.setRequirements(
            taskId = "t1",
            shipmentId = "s1",
            recipientName = "Ana Cruz",
            requiresPhoto = true,
            requiresSignature = true,
            requiresOtp = true,
        )
    }

    @Test
    fun `a returned code is never verified on the driver's behalf`() = runTest {
        // Dummy mode used to auto-confirm any code the server returned, which
        // closed a delivery with no recipient involved.
        requirePin()
        coEvery { repo.generateOtp("s1", any(), false) } returns OtpGenerateResult(otpId = "o1", code = "123456")

        vm.sendOtpToRecipient()

        assertEquals(null, vm.uiState.value.otpToken)
        coVerify(exactly = 0) { repo.verifyOtp(any(), any()) }
    }

    @Test
    fun `a live PIN is reported, not replaced`() = runTest {
        // The recipient's booking-screen PIN must survive the driver tapping send.
        requirePin()
        coEvery { repo.generateOtp("s1", any(), false) } returns
            OtpGenerateResult(otpId = "o1", code = null, alreadyActive = true)

        vm.sendOtpToRecipient()

        assertTrue(vm.uiState.value.pinAlreadyIssued)
        coVerify(exactly = 0) { repo.generateOtp(any(), any(), true) }
    }

    @Test
    fun `send a new PIN asks pod to replace it`() = runTest {
        requirePin()
        coEvery { repo.generateOtp("s1", any(), true) } returns OtpGenerateResult(otpId = "o2", code = null)

        vm.sendOtpToRecipient(reissue = true)

        coVerify(exactly = 1) { repo.generateOtp("s1", any(), true) }
        assertFalse(vm.uiState.value.pinAlreadyIssued)
    }

    @Test
    fun `canSubmit waits for a verified PIN`() = runTest {
        requirePin()
        vm.onPhotoCaptured("/path/photo.jpg")
        vm.onSignatureSaved("/path/sig.png")
        assertFalse(vm.uiState.value.canSubmit)

        coEvery { repo.verifyOtp("s1", "482913") } returns Unit
        vm.confirmOtp("482913")

        assertTrue(vm.uiState.value.canSubmit)
    }

    @Test
    fun `a rejected PIN shows pod's reason and unlocks nothing`() = runTest {
        requirePin()
        coEvery { repo.verifyOtp("s1", "000000") } throws RuntimeException("Wrong PIN. 4 attempts left.")

        vm.confirmOtp("000000")

        assertEquals(null, vm.uiState.value.otpToken)
        assertTrue(vm.uiState.value.otpError?.contains("4 attempts left") == true, "got ${vm.uiState.value.otpError}")
    }

    // ── Deliver packing ──────────────────────────────────────────────────────

    private fun openPacking() {
        every { repo.observeTask("p1") } returns flowOf(
            task().copy(id = "p1", deliveryCategory = "packing", isCod = true, codAmount = 0.29)
        )
        vm = PodViewModel(repo, locationRepo)
        // As the nav graph opens every delivery: asking for a PIN.
        vm.setRequirements("p1", "s1", "Ana Cruz", requiresPhoto = true, requiresSignature = false, requiresOtp = true)
        vm.loadTaskMeta("p1")
        vm.onPhotoCaptured("/path/photo.jpg")
    }

    private fun sentCash(): Long? {
        val cash = mutableListOf<Long?>()
        coEvery {
            repo.submitPod(
                any(), any(), any(), any(), any(), any(), any(), any(), any(), any(),
                codCollectedCents = captureNullable(cash), any(), any(), any(), any(),
            )
        } returns "pod-1"
        vm.submit("p1")
        return cash.single()
    }

    @Test
    fun `packing asks no PIN but cannot be submitted with the cash unticked`() = runTest {
        openPacking()
        assertTrue(vm.uiState.value.isPacking)
        assertFalse(vm.uiState.value.requiresOtp)
        assertFalse(vm.uiState.value.canSubmit)
        vm.onCodToggled(true)
        assertTrue(vm.uiState.value.canSubmit)
    }

    @Test
    fun `packing without cash shows Paid by card and can be submitted with a photo`() = runTest {
        every { repo.observeTask("p1") } returns flowOf(
            task().copy(id = "p1", deliveryCategory = "packing")
        )
        vm = PodViewModel(repo, locationRepo)
        vm.setRequirements("p1", "s1", "Ana Cruz", requiresPhoto = true, requiresSignature = false, requiresOtp = true)
        vm.loadTaskMeta("p1")
        assertTrue(vm.uiState.value.paidByCard)
        assertFalse(vm.uiState.value.canSubmit)
        vm.onPhotoCaptured("/path/photo.jpg")
        assertTrue(vm.uiState.value.canSubmit)
    }

    @Test
    fun `only a packing delivery with no cash is shown as paid by card`() = runTest {
        // An ordinary delivery with no COD.
        vm.loadTaskMeta("t1")
        assertFalse(vm.uiState.value.paidByCard)
        openPacking()
        assertFalse(vm.uiState.value.paidByCard)
    }

    @Test
    fun `packing sends exactly the task's amount and takes no partial`() = runTest {
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns null
        openPacking()
        vm.onCodToggled(true)
        vm.onPartialCodAmountChanged("0.10")
        assertEquals(29L, sentCash())
    }

    @Test
    fun `the server's refusal of the cash is shown in its words`() = runTest {
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns null
        openPacking()
        vm.onCodToggled(true)
        val body = """{"error":{"code":"VALIDATION_ERROR","message":"Collect exactly AED 0.29 to complete this delivery"}}"""
        coEvery {
            repo.submitPod(any(), any(), any(), any(), any(), any(), any(), any(), any(), any(), any(), any(), any(), any(), any())
        } throws HttpException(Response.error<Any>(400, body.toResponseBody()))
        mockkConstructor(org.json.JSONObject::class)
        val error = mockk<org.json.JSONObject>()
        every { anyConstructed<org.json.JSONObject>().optJSONObject("error") } returns error
        every { error.optString("message") } returns "Collect exactly AED 0.29 to complete this delivery"

        vm.submit("p1")

        assertFalse(vm.uiState.value.isSubmitted)
        assertTrue(vm.uiState.value.error!!.contains("Collect exactly AED 0.29"), vm.uiState.value.error)
        unmockkConstructor(org.json.JSONObject::class)
    }

    @Test
    fun `canSubmit is false when photo not yet captured`() = runTest {
        vm.uiState.test {
            assertFalse(awaitItem().canSubmit)
        }
    }

    @Test
    fun `canSubmit is true when all required evidence is present`() = runTest {
        vm.uiState.test {
            awaitItem()
            vm.onPhotoCaptured("/path/photo.jpg")
            awaitItem()
            vm.onSignatureSaved("/path/sig.png")
            assertTrue(awaitItem().canSubmit)
        }
    }

    @Test
    fun `submit sends the driver GPS as capture and the address as delivery`() = runTest {
        // Regression guard: submitPod used to receive the capture point for both
        // pairs, which reduced the server-side geofence to a self-comparison that
        // always measured 0 m and could never fail.
        vm.loadTaskMeta("t1")
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns LatLng(driverLat, driverLng)

        val capLat = slot<Double>()
        val capLng = slot<Double>()
        val delLat = slot<Double>()
        val delLng = slot<Double>()
        coEvery {
            repo.submitPod(
                taskId = any(), shipmentId = any(), recipientName = any(),
                captureLat = capture(capLat), captureLng = capture(capLng),
                deliveryLat = capture(delLat), deliveryLng = capture(delLng),
                photoPath = any(), signaturePath = any(), otpCode = any(),
                codCollectedCents = any(), deviceTimestamp = any(),
                customerPhone = any(),
                requiresPhoto = any(), requiresSignature = any(),
            )
        } returns "pod-1"

        vm.onPhotoCaptured("/path/photo.jpg")
        vm.onSignatureSaved("/path/sig.png")
        vm.submit("t1")

        assertEquals(driverLat, capLat.captured)
        assertEquals(driverLng, capLng.captured)
        assertEquals(deliveryLat, delLat.captured)
        assertEquals(deliveryLng, delLng.captured)
        assertNotEquals(capLat.captured, delLat.captured)
    }

    @Test
    fun `submit sends an ISO-8601 device timestamp`() = runTest {
        vm.loadTaskMeta("t1")
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns LatLng(driverLat, driverLng)

        val deviceTs = slot<String>()
        coEvery {
            repo.submitPod(
                taskId = any(), shipmentId = any(), recipientName = any(),
                captureLat = any(), captureLng = any(),
                deliveryLat = any(), deliveryLng = any(),
                photoPath = any(), signaturePath = any(), otpCode = any(),
                codCollectedCents = any(), deviceTimestamp = capture(deviceTs),
                customerPhone = any(),
                requiresPhoto = any(), requiresSignature = any(),
            )
        } returns "pod-1"

        vm.onPhotoCaptured("/path/photo.jpg")
        vm.onSignatureSaved("/path/sig.png")
        vm.submit("t1")

        // Instant.parse throws if this is not a valid ISO-8601 instant.
        java.time.Instant.parse(deviceTs.captured)
    }

    @Test
    fun `submit falls back to the delivery address when there is no GPS fix`() = runTest {
        vm.loadTaskMeta("t1")
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns null

        val capLat = slot<Double>()
        coEvery {
            repo.submitPod(
                taskId = any(), shipmentId = any(), recipientName = any(),
                captureLat = capture(capLat), captureLng = any(),
                deliveryLat = any(), deliveryLng = any(),
                photoPath = any(), signaturePath = any(), otpCode = any(),
                codCollectedCents = any(), deviceTimestamp = any(),
                customerPhone = any(),
                requiresPhoto = any(), requiresSignature = any(),
            )
        } returns "pod-1"

        vm.onPhotoCaptured("/path/photo.jpg")
        vm.onSignatureSaved("/path/sig.png")
        vm.submit("t1")

        // Documented degradation: without a fix the geofence is not meaningful,
        // but the delivery must not be blocked.
        assertEquals(deliveryLat, capLat.captured)
    }

    @Test
    fun `submit forwards the recipient phone for COD receipt routing`() = runTest {
        // Empty here means payments has no number to send the cod_receipt WhatsApp
        // to, and nothing errors — the receipt is just silently never delivered.
        vm.loadTaskMeta("t1")
        coEvery { locationRepo.getCurrentOrLastKnownLocation() } returns LatLng(driverLat, driverLng)

        val phone = slot<String>()
        coEvery {
            repo.submitPod(
                taskId = any(), shipmentId = any(), recipientName = any(),
                captureLat = any(), captureLng = any(),
                deliveryLat = any(), deliveryLng = any(),
                photoPath = any(), signaturePath = any(), otpCode = any(),
                codCollectedCents = any(), deviceTimestamp = any(),
                customerPhone = capture(phone),
                requiresPhoto = any(), requiresSignature = any(),
            )
        } returns "pod-1"

        vm.onPhotoCaptured("/path/photo.jpg")
        vm.onSignatureSaved("/path/sig.png")
        vm.submit("t1")

        assertEquals("+639170000000", phone.captured)
    }

    @Test
    fun `submit is a no-op until required evidence is captured`() = runTest {
        vm.submit("t1")
        coVerify(exactly = 0) {
            repo.submitPod(
                taskId = any(), shipmentId = any(), recipientName = any(),
                captureLat = any(), captureLng = any(),
                deliveryLat = any(), deliveryLng = any(),
                photoPath = any(), signaturePath = any(), otpCode = any(),
                codCollectedCents = any(), deviceTimestamp = any(),
                customerPhone = any(),
                requiresPhoto = any(), requiresSignature = any(),
            )
        }
    }
}
