package io.logisticos.driver.feature.pickup.ui

import androidx.compose.runtime.mutableIntStateOf
import io.logisticos.driver.core.designsystem.MovePhotoFill
import io.logisticos.driver.core.designsystem.rememberPhotoBitmap
import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CameraAlt
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Phone
import androidx.compose.material.icons.filled.Place
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.hilt.navigation.compose.hiltViewModel
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.common.InputImage
import io.logisticos.driver.core.common.ImageCompressor
import io.logisticos.driver.core.database.entity.TaskType
import io.logisticos.driver.core.designsystem.Condensed
import io.logisticos.driver.core.designsystem.LocalMoveColors
import io.logisticos.driver.core.designsystem.MoveBigButton
import io.logisticos.driver.core.designsystem.MoveDivider
import io.logisticos.driver.core.designsystem.MoveLabel
import io.logisticos.driver.core.designsystem.MovePanel
import io.logisticos.driver.core.designsystem.MovePill
import io.logisticos.driver.core.designsystem.MoveScreenHeader
import io.logisticos.driver.core.designsystem.MoveSwipeToConfirm
import io.logisticos.driver.core.designsystem.MoveTextField
import io.logisticos.driver.core.designsystem.MoveTone
import io.logisticos.driver.core.designsystem.MoveViewfinder
import io.logisticos.driver.feature.pickup.presentation.BoxAuditDims
import io.logisticos.driver.feature.pickup.presentation.PickupPayment
import io.logisticos.driver.feature.pickup.presentation.PickupViewModel
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
fun PickupScreen(
    taskId: String,
    onCompleted: () -> Unit,
    onBack: () -> Unit = {},
    /** Called when the driver taps "Verify Box Dimensions". Passes optional declared
     *  sizeId/L/W/H — null when the task entity doesn't carry declared dimensions. */
    onNavigateToBoxMeasure: ((sizeId: String?, declL: Double?, declW: Double?, declH: Double?) -> Unit)? = null,
    /** AR-measured dimensioning returned from BoxMeasureScreen (VERIFY) — rendered as
     *  the POP audit panel and folded into the chain-of-custody on confirm. */
    auditDims: BoxAuditDims? = null,
    viewModel: PickupViewModel = hiltViewModel()
) {
    val state by viewModel.uiState.collectAsState()
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val c = LocalMoveColors.current

    LaunchedEffect(taskId) { viewModel.load(taskId) }

    // Success overlay
    if (state.isCompleted) {
        Box(
            modifier = Modifier.fillMaxSize().background(c.ground).padding(24.dp),
            contentAlignment = Alignment.Center
        ) {
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(16.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(88.dp)
                        .clip(CircleShape)
                        .background(c.accentPanel),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(Icons.Default.Check, contentDescription = null, tint = c.success, modifier = Modifier.size(44.dp))
                }
                Text(
                    "CUSTODY TAKEN",
                    color = c.success, fontFamily = Condensed, fontWeight = FontWeight.Bold,
                    fontSize = 34.sp, textAlign = TextAlign.Center,
                )
                Text("Parcel collected successfully", color = c.muted, fontSize = 15.sp, textAlign = TextAlign.Center)
                MoveBigButton(
                    label = "CONTINUE",
                    onClick = onCompleted,
                    modifier = Modifier.padding(top = 8.dp),
                )
            }
        }
        return
    }

    // The price screens take the whole page: one of them is shown to the customer.
    state.reprice?.let { reprice ->
        BackHandler { viewModel.closeReprice() }
        RepriceScreen(
            state = reprice,
            busy = state.repriceBusy,
            onSelect = viewModel::selectBoxSize,
            onShowPrice = viewModel::showNewPrice,
            onAgree = viewModel::agreeNewPrice,
            onDecline = viewModel::declineNewPrice,
            onBack = viewModel::closeReprice,
        )
        return
    }

    val task = state.task
    val taskType = task?.taskType

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(c.ground)
    ) {
        MoveScreenHeader(
            label = when (taskType) {
                TaskType.RETURN   -> "HUB RETURN · PROOF OF PICKUP"
                TaskType.HUB_DROP -> "HUB DROP-OFF · PROOF OF PICKUP"
                else              -> "PICKUP · PROOF OF PICKUP"
            },
            title = task?.recipientName?.takeIf { it.isNotBlank() } ?: "Pickup",
            onBack = onBack,
        )

        if (task == null) {
            Box(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(color = c.accent)
            }
            return@Column
        }

        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            // ── Active-stop summary ───────────────────────────────────────────
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                MovePill(
                    text = when (taskType) {
                        TaskType.RETURN   -> "Return"
                        TaskType.HUB_DROP -> "Hub drop"
                        else              -> "Pickup"
                    },
                    fg = c.accent,
                    bg = c.accentPanel,
                )
                Text(
                    task.recipientName,
                    color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold,
                    fontSize = 34.sp, lineHeight = 38.sp,
                )
                Row(verticalAlignment = Alignment.Top, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Icon(Icons.Default.Place, contentDescription = null, tint = c.accent, modifier = Modifier.size(20.dp))
                    Text(task.address, color = c.ink, fontSize = 16.sp, modifier = Modifier.weight(1f))
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Icon(Icons.Default.Phone, contentDescription = null, tint = c.muted, modifier = Modifier.size(20.dp))
                    Text(task.recipientPhone, color = c.muted, fontSize = 15.sp, modifier = Modifier.weight(1f))
                }
            }

            // ── Payment at pickup ─────────────────────────────────────────────
            task.pickupRefusal?.let { reason ->
                MovePanel(tone = MoveTone.Penalty, padding = 16.dp) {
                    Text("PICKUP REFUSED", color = c.penalty, fontWeight = FontWeight.Bold, fontSize = 12.sp, letterSpacing = 2.sp)
                    Text(reason, color = c.ink, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(top = 6.dp))
                    Text(
                        "Custody is not recorded. Check the payment and confirm again.",
                        color = c.muted, fontSize = 14.sp, modifier = Modifier.padding(top = 6.dp),
                    )
                }
            }
            PickupPaymentPanel(
                payment = state.payment,
                received = state.cashReceived,
                checking = state.paymentChecking,
                onReceived = viewModel::onCashReceived,
                onRetry = viewModel::refreshPayment,
            )
            if (state.canReprice) {
                MoveBigButton(
                    label = if (state.repriceBusy) "CHECKING…" else "BOX IS A DIFFERENT SIZE",
                    onClick = viewModel::openReprice,
                    filled = false,
                    tone = MoveTone.Amber,
                    height = 56.dp,
                )
            }
            state.repriceNote?.let {
                Text(
                    it, color = c.amber, fontSize = 15.sp, lineHeight = 20.sp,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                )
            }

            // ── AWB scan section ──────────────────────────────────────────────
            // Camera permission state for QR scanning
            var showQrCamera by remember { mutableStateOf(false) }
            var qrCameraError by remember { mutableStateOf<String?>(null) }
            var cameraPermissionGranted by remember {
                mutableStateOf(
                    ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA)
                        == PackageManager.PERMISSION_GRANTED
                )
            }
            val qrPermissionLauncher = rememberLauncherForActivityResult(
                ActivityResultContracts.RequestPermission()
            ) { granted ->
                cameraPermissionGranted = granted
                if (granted) showQrCamera = true
            }

            MovePanel(
                tone = when {
                    state.awbMismatch -> MoveTone.Penalty
                    state.awbScanned  -> MoveTone.Accent
                    else              -> MoveTone.Neutral
                },
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    MoveLabel("AWB verification", Modifier.weight(1f))
                    if (state.awbScanned) {
                        Icon(Icons.Default.Check, contentDescription = "AWB verified", tint = c.success, modifier = Modifier.size(24.dp))
                    }
                    if (state.awbMismatch) {
                        Icon(Icons.Default.Close, contentDescription = "AWB mismatch", tint = c.penalty, modifier = Modifier.size(24.dp))
                    }
                }
                Spacer(Modifier.height(12.dp))

                // Expected AWB
                Text("EXPECTED", color = c.muted, fontSize = 11.sp, letterSpacing = 2.sp)
                Text(
                    task.awb,
                    color = c.ink,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Bold,
                    fontFamily = FontFamily.Monospace,
                )

                if (state.scannedAwb.isNotEmpty()) {
                    Spacer(Modifier.height(10.dp))
                    Text("SCANNED", color = c.muted, fontSize = 11.sp, letterSpacing = 2.sp)
                    Text(
                        state.scannedAwb,
                        color = if (state.awbMismatch) c.penalty else c.success,
                        fontSize = 20.sp,
                        fontWeight = FontWeight.Bold,
                        fontFamily = FontFamily.Monospace,
                    )
                    if (state.awbMismatch) {
                        Text(
                            "AWB does not match. Scan the correct barcode.",
                            color = c.penalty,
                            fontSize = 14.sp,
                            modifier = Modifier.padding(top = 4.dp),
                        )
                    }
                }

                Spacer(Modifier.height(14.dp))

                // ── Inline QR camera preview ──────────────────────────────
                if (showQrCamera) {
                    MoveViewfinder(Modifier.height(240.dp)) {
                        if (qrCameraError != null) {
                            Column(
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
                                modifier = Modifier.fillMaxSize().padding(24.dp)
                            ) {
                                Text("CAMERA UNAVAILABLE", color = c.penalty, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 20.sp)
                                Text(qrCameraError ?: "", color = c.muted, fontSize = 13.sp, textAlign = TextAlign.Center)
                                MoveBigButton(
                                    label = "DISMISS",
                                    onClick = { showQrCamera = false; qrCameraError = null },
                                    filled = false,
                                    height = 56.dp,
                                )
                            }
                        } else {
                            AndroidView(
                                factory = { ctx ->
                                    val previewView = PreviewView(ctx)
                                    val cameraProviderFuture = ProcessCameraProvider.getInstance(ctx)
                                    cameraProviderFuture.addListener({
                                        try {
                                            val cameraProvider = cameraProviderFuture.get()
                                            val preview = Preview.Builder().build().also {
                                                it.setSurfaceProvider(previewView.surfaceProvider)
                                            }
                                            val barcodeScanner = BarcodeScanning.getClient()
                                            val imageAnalysis = ImageAnalysis.Builder()
                                                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                                .build()
                                            imageAnalysis.setAnalyzer(
                                                ContextCompat.getMainExecutor(ctx)
                                            ) { imageProxy ->
                                                @Suppress("UnsafeOptInUsageError")
                                                val mediaImage = imageProxy.image
                                                if (mediaImage != null) {
                                                    val image = InputImage.fromMediaImage(
                                                        mediaImage,
                                                        imageProxy.imageInfo.rotationDegrees
                                                    )
                                                    barcodeScanner.process(image)
                                                        .addOnSuccessListener { barcodes ->
                                                            barcodes.firstOrNull()?.rawValue?.let { value ->
                                                                viewModel.onAwbScanned(value)
                                                                showQrCamera = false
                                                            }
                                                        }
                                                        .addOnCompleteListener { imageProxy.close() }
                                                } else {
                                                    imageProxy.close()
                                                }
                                            }
                                            cameraProvider.unbindAll()
                                            cameraProvider.bindToLifecycle(
                                                lifecycleOwner,
                                                CameraSelector.DEFAULT_BACK_CAMERA,
                                                preview,
                                                imageAnalysis
                                            )
                                        } catch (e: Exception) {
                                            android.util.Log.e("PickupScreen", "QR camera bind failed: ${e.message}", e)
                                            qrCameraError = e.message ?: "Camera failed to start"
                                        }
                                    }, ContextCompat.getMainExecutor(ctx))
                                    previewView
                                },
                                modifier = Modifier.fillMaxSize()
                            )
                            // Overlay: close scanner button
                            IconButton(
                                onClick = { showQrCamera = false },
                                modifier = Modifier
                                    .align(Alignment.TopEnd)
                                    .padding(6.dp)
                                    .size(48.dp)
                                    .clip(CircleShape)
                                    .background(c.scrim)
                            ) {
                                Icon(Icons.Default.Close, contentDescription = "Close scanner", tint = c.ink, modifier = Modifier.size(22.dp))
                            }
                            // Overlay: scan hint
                            Box(
                                modifier = Modifier
                                    .align(Alignment.BottomCenter)
                                    .padding(bottom = 14.dp, start = 12.dp, end = 12.dp)
                                    .clip(RoundedCornerShape(10.dp))
                                    .background(c.scrim)
                                    .padding(horizontal = 12.dp, vertical = 6.dp)
                            ) {
                                Text("Point camera at barcode", color = c.ink, fontSize = 13.sp)
                            }
                        }
                    }
                    Spacer(Modifier.height(12.dp))
                }

                // Scan / toggle button
                MoveBigButton(
                    label = if (showQrCamera) "CLOSE SCANNER" else "SCAN QR / BARCODE",
                    onClick = {
                        if (showQrCamera) {
                            showQrCamera = false
                        } else if (cameraPermissionGranted) {
                            qrCameraError = null
                            showQrCamera = true
                        } else {
                            qrPermissionLauncher.launch(Manifest.permission.CAMERA)
                        }
                    },
                    filled = !showQrCamera,
                    tone = if (showQrCamera) MoveTone.Penalty else MoveTone.Accent,
                    icon = if (showQrCamera) Icons.Default.Close else Icons.Default.QrCodeScanner,
                    height = 64.dp,
                )

                Spacer(Modifier.height(12.dp))

                // Manual AWB entry as fallback
                var manualEntry by remember { mutableStateOf("") }
                MoveTextField(
                    value = manualEntry,
                    // Checks itself once the length matches; the check mark
                    // stays for an entry of a different length.
                    onValueChange = { manualEntry = it; viewModel.onManualAwbTyped(it) },
                    label = "Enter AWB manually",
                    mono = true,
                    trailingIcon = {
                        IconButton(
                            onClick = { if (manualEntry.isNotBlank()) viewModel.onAwbScanned(manualEntry) },
                            modifier = Modifier.size(56.dp),
                        ) {
                            Icon(Icons.Default.Check, contentDescription = "Submit", tint = c.accent)
                        }
                    },
                )
            }

            // Photo section — TakePicture writes a full-resolution JPEG via FileProvider URI,
            // matching PodScreen.kt's pattern. TakePicturePreview was retired because it
            // returns a low-res thumbnail and returns null on many modern Android devices
            // (Samsung One UI, Pixel 6+), causing POP records to be submitted without a photo.
            //
            // CAMERA runtime permission is required before launching the system camera
            // because the manifest declares <uses-permission android:name=".CAMERA"/>.
            val photoScope = rememberCoroutineScope()
            val photoFile = remember(taskId) { File(context.filesDir, "pickup_${taskId}.jpg") }
            // Bumped on every capture: a retake reuses the file name, so the
            // preview needs something that changes to decode the new shot.
            var photoVersion by remember { mutableIntStateOf(0) }
            val photoUri = remember(taskId) {
                FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", photoFile)
            }
            val cameraLauncher = rememberLauncherForActivityResult(
                contract = ActivityResultContracts.TakePicture()
            ) { success ->
                if (success) {
                    photoScope.launch(Dispatchers.IO) {
                        ImageCompressor.compressToFile(photoFile)
                        withContext(Dispatchers.Main) {
                            photoVersion++
                            viewModel.onPhotoCaptured(photoFile.absolutePath)
                        }
                    }
                }
            }
            // Permission-then-capture path: if the user already granted CAMERA (e.g. via the
            // QR scanner above), launch directly; otherwise prompt and chain into the launch
            // on success. Mirrors PodScreen.kt's pattern.
            val photoCameraPermissionLauncher = rememberLauncherForActivityResult(
                ActivityResultContracts.RequestPermission()
            ) { granted ->
                cameraPermissionGranted = granted
                if (granted) cameraLauncher.launch(photoUri)
            }
            val launchPhotoCapture: () -> Unit = {
                if (cameraPermissionGranted) cameraLauncher.launch(photoUri)
                else photoCameraPermissionLauncher.launch(Manifest.permission.CAMERA)
            }

            MovePanel(tone = if (state.photoPath != null) MoveTone.Accent else MoveTone.Neutral) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    MoveLabel("Parcel photo", Modifier.weight(1f))
                    Text(
                        if (state.photoPath != null) "CAPTURED" else "OPTIONAL",
                        color = if (state.photoPath != null) c.success else c.muted,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 1.4.sp,
                    )
                }
                Spacer(Modifier.height(12.dp))

                val photo = rememberPhotoBitmap(state.photoPath, photoVersion)
                MoveViewfinder(
                    Modifier
                        .height(if (photo != null) 220.dp else 140.dp)
                        .clickable(onClickLabel = "Retake photo") { launchPhotoCapture() }
                ) {
                    if (photo != null) {
                        MovePhotoFill(photo, caption = "Tap to retake", contentDescription = "Parcel photo you took")
                    } else Column(
                        modifier = Modifier.align(Alignment.Center).padding(horizontal = 36.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Icon(
                            Icons.Default.CameraAlt, contentDescription = null,
                            tint = if (state.photoPath != null) c.success else c.muted,
                            modifier = Modifier.size(32.dp),
                        )
                        Text(
                            if (state.photoPath != null) "Photo captured — tap to retake" else "Tap to capture parcel photo",
                            color = if (state.photoPath != null) c.success else c.muted,
                            fontSize = 14.sp,
                            textAlign = TextAlign.Center,
                        )
                    }
                }

                Spacer(Modifier.height(12.dp))
                MoveBigButton(
                    label = if (state.photoPath != null) "RETAKE PHOTO" else "OPEN CAMERA",
                    onClick = { launchPhotoCapture() },
                    filled = false,
                    icon = Icons.Default.CameraAlt,
                    height = 64.dp,
                )
            }

            // ── Box dimension verification (Balikbayan / Track-A pickups) ─────
            // Shown only for standard PICKUP tasks (not RETURN / HUB_DROP) and only
            // when the nav callback is wired. Opens BoxMeasureScreen in VERIFY mode
            // so the driver can AR-measure and compare against declared dimensions.
            if (task.taskType == TaskType.PICKUP && onNavigateToBoxMeasure != null) {
                MoveBigButton(
                    label = "VERIFY BOX DIMENSIONS",
                    onClick = { onNavigateToBoxMeasure(null, null, null, null) },
                    filled = false,
                    height = 64.dp,
                )
            }

            // ── AR dimensioning — POP audit panel ────────────────────────────
            if (auditDims != null) {
                BoxAuditPanel(dims = auditDims)
            }

            // The hard stop: a whole-home move's survey addition still waiting on
            // the customer. Nothing it added is loaded, and pickup is not closed,
            // until they approve (in their app, or on the lead's survey screen with
            // their code) or decline it.
            state.addendumHold?.let { hold ->
                MovePanel(tone = MoveTone.Amber, padding = 16.dp) {
                    Text("HARD STOP", color = c.amber, fontWeight = FontWeight.Bold, fontSize = 12.sp, letterSpacing = 2.sp)
                    Text(
                        "The survey added items (${hold.currency} ${"%,.2f".format(hold.totalCents / 100.0)}). Don't load them until the customer approves.",
                        color = c.ink, fontSize = 16.sp, fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.padding(top = 6.dp),
                    )
                    Text(
                        "They approve in their app, or on your phone: Profile › Whole-home moves › Survey, with their code. Declined, the move goes as booked.",
                        color = c.muted, fontSize = 14.sp,
                        modifier = Modifier.padding(top = 6.dp, bottom = 12.dp),
                    )
                    MoveBigButton(
                        label = "CHECK AGAIN",
                        onClick = { viewModel.checkAddendum() },
                        filled = false,
                        tone = MoveTone.Amber,
                        height = 56.dp,
                    )
                }
            }

            // Clearance so nothing hides under the swipe dock.
            Spacer(Modifier.height(16.dp))
        }

        // ── Swipe dock — pinned outside the scroll ───────────────────────────
        // The device_timestamp is captured inside viewModel.confirmPickup(), i.e.
        // at the instant this swipe commits — exactly where the confirm button's
        // tap used to reach it. Nothing here samples a clock.
        val idle = when {
            state.isConfirming         -> "CONFIRMING…"
            state.awbMismatch          -> "SCAN THE CORRECT AWB"
            !state.awbScanned          -> "SCAN THE AWB FIRST"
            state.payment == PickupPayment.Unknown -> "PAYMENT NOT CHECKED"
            state.payment is PickupPayment.Collect && !state.cashReceived -> "CONFIRM THE CASH FIRST"
            state.addendumHold != null -> "CUSTOMER APPROVAL PENDING"
            else                       -> "SWIPE TO TAKE CUSTODY"
        }
        Column(Modifier.fillMaxWidth().background(c.ground)) {
            MoveDivider()
            // A refusal from pod has its own panel above.
            state.error?.takeIf { task.pickupRefusal == null }?.let {
                Text(it, color = c.penalty, fontSize = 14.sp, modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 8.dp))
            }
            MoveSwipeToConfirm(
                label = "SWIPE TO TAKE CUSTODY",
                onConfirm = { viewModel.confirmPickup(taskId, auditDims) },
                enabled = state.canConfirm && !state.isConfirming,
                idleLabel = idle,
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
            )
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

// ── Payment at pickup ───────────────────────────────────────────────────────────

/** Integer cents, in the currency the server named. */
internal fun formatCents(cents: Long, currency: String): String =
    "%s %,d.%02d".format(Locale.US, currency, cents / 100, cents % 100)

@Composable
private fun PickupPaymentPanel(
    payment: PickupPayment,
    received: Boolean,
    checking: Boolean,
    onReceived: (Boolean) -> Unit,
    onRetry: () -> Unit,
) {
    val c = LocalMoveColors.current
    when (payment) {
        PickupPayment.None -> Unit
        PickupPayment.PaidOnline -> MovePanel(tone = MoveTone.Accent, padding = 16.dp) {
            Text("Already paid online, collect nothing", color = c.ink, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
        }
        PickupPayment.Unknown -> MovePanel(tone = MoveTone.Amber, padding = 16.dp) {
            Text(
                if (checking) "Checking whether this box is paid…" else "Can't check whether this box is paid",
                color = c.ink, fontSize = 18.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                "Pickup can't be completed until it is checked. Move to where there is signal and retry.",
                color = c.muted, fontSize = 14.sp, modifier = Modifier.padding(top = 6.dp, bottom = 12.dp),
            )
            MoveBigButton(
                label = if (checking) "CHECKING…" else "RETRY",
                onClick = { if (!checking) onRetry() },
                filled = false,
                tone = MoveTone.Amber,
                height = 56.dp,
            )
        }
        is PickupPayment.Collect -> {
            val amount = formatCents(payment.cents, payment.currency)
            MovePanel(tone = MoveTone.Amber, padding = 16.dp) {
                Text("CASH AT PICKUP", color = c.amber, fontSize = 12.sp, letterSpacing = 2.4.sp)
                Text("Collect $amount", color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 34.sp, lineHeight = 38.sp)
                // The whole row toggles, and reads as one checkbox.
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 56.dp)
                        .toggleable(value = received, onValueChange = onReceived, role = Role.Checkbox),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Checkbox(
                        checked = received,
                        onCheckedChange = null,
                        colors = CheckboxDefaults.colors(
                            checkedColor = c.amber,
                            checkmarkColor = c.amberInk,
                            uncheckedColor = c.muted,
                        ),
                    )
                    Text("I received $amount in cash", color = c.ink, fontSize = 16.sp, modifier = Modifier.weight(1f))
                }
            }
        }
    }
}

// ── AR dimensioning → POP audit ─────────────────────────────────────────────────

/**
 * POP audit panel — surfaces the AR dimensioning for the pickup's three POP duties:
 * anti-fraud (integrity), size audit (dimensions / CBM / volumetric weight) and box
 * count (quantity). Dimensions shown in cm and inches.
 */
@Composable
private fun BoxAuditPanel(dims: BoxAuditDims, modifier: Modifier = Modifier) {
    val c = LocalMoveColors.current
    val inFactor = 0.393701
    val (accent, label, tone) = when (dims.integrity) {
        "VERIFIED" -> Triple(c.success, "Integrity verified", MoveTone.Accent)
        "FLAGGED"  -> Triple(c.penalty, "Flagged — re-measure", MoveTone.Penalty)
        "REVIEW"   -> Triple(c.amber, "Needs review", MoveTone.Amber)
        else       -> Triple(c.muted, "Unverified", MoveTone.Neutral)
    }
    MovePanel(modifier = modifier, tone = tone, padding = 16.dp) {
        MoveLabel("AR dimensioning · POP audit")
        Text(
            label.uppercase(),
            color = accent, fontFamily = Condensed, fontWeight = FontWeight.Bold,
            fontSize = 24.sp, modifier = Modifier.padding(top = 4.dp, bottom = 10.dp),
        )

        // L × W × H in cm and inches.
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            listOf(
                "Length" to dims.lengthCm, "Width" to dims.widthCm, "Height" to dims.heightCm,
            ).forEach { (name, cm) ->
                AuditRow(name, "${"%.1f".format(cm)} cm · ${"%.1f".format(cm * inFactor)} in", c.ink)
            }
            MoveDivider(Modifier.padding(vertical = 2.dp))
            AuditRow("Volume (CBM)", "${"%.4f".format(dims.cbm)} m³", c.accent)
            AuditRow("Volumetric weight", "${"%.1f".format(dims.volumetricWeightKg)} kg", c.amber)
            AuditRow("Quantity", "× ${dims.quantity}", c.accent)
        }
    }
}

@Composable
private fun AuditRow(label: String, value: String, valueColor: Color) {
    val c = LocalMoveColors.current
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.Top) {
        Text(label, color = c.muted, fontSize = 14.sp, modifier = Modifier.weight(1f))
        Text(
            value, color = valueColor, fontSize = 15.sp, fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Bold, textAlign = TextAlign.End, modifier = Modifier.weight(1.4f),
        )
    }
}
