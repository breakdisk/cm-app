package io.logisticos.driver.feature.pod.ui

import androidx.compose.runtime.mutableIntStateOf
import io.logisticos.driver.core.designsystem.MovePhotoFill
import io.logisticos.driver.core.designsystem.rememberPhotoBitmap
import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Backspace
import androidx.compose.material.icons.filled.CameraAlt
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Lock
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.foundation.selection.selectable
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.hilt.navigation.compose.hiltViewModel
import io.logisticos.driver.core.common.ImageCompressor
import io.logisticos.driver.core.common.formatMoney
import io.logisticos.driver.core.designsystem.*
import io.logisticos.driver.feature.pod.presentation.FailureReason
import io.logisticos.driver.feature.pod.presentation.PodViewModel
import java.io.File
import java.io.FileOutputStream
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.roundToLong

/** pod issues 6-digit delivery PINs. */
private const val PIN_LENGTH = 6

/**
 * Proof of delivery (driver design, "pin"): cash, the recipient's PIN on a
 * glove-sized keypad, the doorstep photo and a signature — whichever this stop
 * requires — then submit. Behaviour is [PodViewModel]'s; only the presentation
 * is the design's.
 */
@Composable
fun PodScreen(
    taskId: String,
    shipmentId: String = "",
    recipientName: String = "",
    requiresPhoto: Boolean,
    requiresSignature: Boolean,
    requiresOtp: Boolean,
    isCod: Boolean = false,
    codAmount: Double = 0.0,
    onCompleted: () -> Unit,
    onFailed: (reason: String) -> Unit = {},
    onBack: () -> Unit = {},
    viewModel: PodViewModel = hiltViewModel()
) {
    val state by viewModel.uiState.collectAsState()
    val context = LocalContext.current
    val c = LocalMoveColors.current
    val currency = LocalJobCurrency.current

    LaunchedEffect(taskId) {
        viewModel.setRequirements(
            taskId = taskId,
            shipmentId = shipmentId,
            recipientName = recipientName,
            requiresPhoto = requiresPhoto,
            requiresSignature = requiresSignature,
            requiresOtp = requiresOtp,
            isCod = isCod,
            codAmount = codAmount
        )
        // Always load task meta to populate GPS fallback coordinates (taskLat/taskLng).
        // Also backfills shipmentId/recipientName when not passed via nav args.
        viewModel.loadTaskMeta(taskId)
    }

    // Success state
    if (state.isSubmitted) {
        val collected = state.partialCodAmountInput.toDoubleOrNull()?.takeIf { it > 0 }
            ?.let { (it * 100).roundToLong() } ?: state.codCents
        SubmittedPane(
            codLine = if (state.isCod && state.codCollected) "Cash ${formatMoney(collected, currency)} collected" else null,
            onContinue = onCompleted,
        )
        return
    }

    // Failure reason sheet
    if (state.showFailureSheet) {
        FailureReasonSheet(
            onSelect = { reason ->
                viewModel.submitFailure(taskId, reason) { onFailed(reason.name) }
            },
            onDismiss = { viewModel.dismissFailureSheet() }
        )
        return
    }

    // The proofs this stop needs, in the order the driver does them. When both
    // apply the tabs are two required steps, not alternatives.
    val steps = buildList {
        if (requiresOtp && !state.isPacking) add(PodStep.Pin)
        if (requiresPhoto) add(PodStep.Photo)
    }
    var tabIndex by rememberSaveable { mutableIntStateOf(0) }
    val step = steps.getOrNull(tabIndex.coerceIn(0, (steps.size - 1).coerceAtLeast(0)))

    // Once the PIN checks out, move on to the photo if that is still to do.
    val pinVerified = state.otpToken != null
    LaunchedEffect(pinVerified) {
        val photoAt = steps.indexOf(PodStep.Photo)
        if (pinVerified && photoAt >= 0 && state.photoPath == null) tabIndex = photoAt
    }

    // What is still missing, in the order the driver is told about it.
    val idleLabel = when {
        state.isSubmitting                                  -> "CLOSING THE STOP…"
        state.requiresOtp && state.otpToken == null         -> "ENTER THE PIN FIRST"
        requiresPhoto && state.photoPath == null            -> "TAKE THE PHOTO FIRST"
        requiresSignature && state.signaturePath == null    -> "SIGNATURE FIRST"
        // Cash gates only a packing delivery, which is handed over for its exact
        // fee; elsewhere the submit rule never required the toggle.
        state.isPacking && state.isCod && !state.codCollected -> "TAKE THE CASH FIRST"
        else                                                -> null
    }
    val ready = idleLabel == null && state.canSubmit

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(c.ground)
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
        ) {
            MoveScreenHeader(
                label = if (state.isPacking) "Deliver packing" else "Proof of delivery",
                title = if (state.isPacking) "Empty boxes" else "Hand it over",
                onBack = onBack,
            )

            Column(
                modifier = Modifier.padding(horizontal = 16.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                // PIN / PHOTO — each ticked once its part is done.
                if (steps.size > 1) {
                    PodTabs(
                        steps = steps,
                        selected = steps.indexOf(step).coerceAtLeast(0),
                        done = { it == PodStep.Pin && state.otpToken != null || it == PodStep.Photo && state.photoPath != null },
                        onSelect = { tabIndex = it },
                    )
                }

                when (step) {
                    PodStep.Pin -> {
                        val verified = state.otpToken != null
                        TabHeading(
                            title = if (verified) "PIN verified" else "Ask for their PIN",
                            hint = when {
                                verified -> "The recipient confirmed the handover."
                                state.pinAlreadyIssued ->
                                    "The recipient already has a PIN — from their booking or an earlier text. Ask them for it."
                                state.otpSent ->
                                    "A new PIN was texted to the recipient. Earlier PINs no longer work."
                                else ->
                                    "Ask the recipient for the 6-digit delivery PIN from their booking or text message."
                            },
                        )
                        PinSection(
                            otpToken = state.otpToken,
                            otpSent = state.otpSent,
                            isSendingOtp = state.isSendingOtp,
                            isVerifyingOtp = state.isVerifyingOtp,
                            otpError = state.otpError,
                            onSendPin = { viewModel.sendOtpToRecipient() },
                            onSendNewPin = { viewModel.sendOtpToRecipient(reissue = true) },
                            onConfirmOtp = viewModel::confirmOtp
                        )
                    }
                    PodStep.Photo -> {
                        TabHeading(
                            title = if (state.photoPath != null) "Photo taken" else "Photograph the drop",
                            hint = if (state.isPacking) "Frame the empty boxes at the door."
                                   else "Frame the parcel at the door so it can be seen where it was left.",
                        )
                        PhotoSection(
                            photoPath = state.photoPath,
                            onCaptured = { path -> viewModel.onPhotoCaptured(path) },
                            taskId = taskId,
                            context = context
                        )
                    }
                    null -> Unit
                }

                if (state.isCod) {
                    CodSection(
                        amount = state.codAmount,
                        currency = currency,
                        exact = state.isPacking,
                        collected = state.codCollected,
                        onToggle = viewModel::onCodToggled,
                        partialAmountInput = state.partialCodAmountInput,
                        onPartialAmountChanged = viewModel::onPartialCodAmountChanged,
                    )
                } else if (state.paidByCard) {
                    MovePanel(tone = MoveTone.Accent, padding = 16.dp) {
                        Text("Paid by card. Collect nothing.", color = c.ink, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
                    }
                }

                if (requiresSignature) {
                    MovePanel(tone = if (state.signaturePath != null) MoveTone.Accent else MoveTone.Neutral) {
                        Row(
                            modifier = Modifier.fillMaxWidth().padding(bottom = 10.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            MoveLabel("Signature")
                            if (state.signaturePath != null) Text("Captured ✓", color = c.success, fontSize = 13.sp, fontWeight = FontWeight.Bold)
                        }
                        SignatureCanvas(
                            onSigned = { bitmap ->
                                val path = saveBitmap(context, bitmap, "sig_$taskId.png")
                                viewModel.onSignatureSaved(path)
                            },
                            modifier = Modifier.fillMaxWidth()
                        )
                    }
                }

                MoveBigButton(
                    label = "COULDN'T DELIVER",
                    onClick = { viewModel.showFailureSheet() },
                    filled = false,
                    tone = MoveTone.Penalty,
                    height = 56.dp,
                )
            }
            // Clear of the swipe bar pinned below.
            Spacer(Modifier.height(16.dp))
        }

        Column(
            modifier = Modifier
                .padding(horizontal = 16.dp)
                .padding(top = 8.dp)
                .navigationBarsPadding()
                .padding(bottom = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // Surface submit-time failures so the user sees the real error instead
            // of the old silent-enqueue-to-sync-queue behaviour.
            state.error?.let { err ->
                MoveNotice(title = "Proof not submitted", body = err, tone = MoveTone.Penalty)
            }
            // The swipe commit is the confirmation tap: submit() samples the
            // hardware clock synchronously as it is called from here.
            MoveSwipeToConfirm(
                label = "SWIPE TO CLOSE THE STOP",
                idleLabel = idleLabel,
                enabled = ready,
                onConfirm = { viewModel.submit(taskId) },
            )
        }
    }
}

private enum class PodStep(val label: String, val icon: ImageVector) {
    Pin("PIN", Icons.Filled.Lock),
    Photo("Photo", Icons.Filled.CameraAlt),
}

/** Two 56 dp tabs; a tick once that proof is done. */
@Composable
private fun PodTabs(
    steps: List<PodStep>,
    selected: Int,
    done: (PodStep) -> Boolean,
    onSelect: (Int) -> Unit,
) {
    val c = LocalMoveColors.current
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        steps.forEachIndexed { i, s ->
            val on = i == selected
            val isDone = done(s)
            val shape = RoundedCornerShape(16.dp)
            val fg = if (on) c.accent else c.ink
            Row(
                Modifier
                    .weight(1f)
                    .height(56.dp)
                    .clip(shape)
                    .background(if (on) c.accentPanel else c.chip)
                    .border(1.dp, if (on) c.accentBorder else c.hairline, shape)
                    .selectable(selected = on, role = Role.Tab, onClick = { onSelect(i) })
                    .padding(horizontal = 10.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(s.icon, contentDescription = null, tint = fg, modifier = Modifier.size(22.dp))
                Spacer(Modifier.width(8.dp))
                Text(s.label.uppercase(), color = fg, fontSize = 14.sp, fontWeight = FontWeight.Bold, letterSpacing = 1.1.sp, maxLines = 1)
                if (isDone) {
                    Spacer(Modifier.width(8.dp))
                    Icon(Icons.Filled.Check, contentDescription = "Done", tint = c.success, modifier = Modifier.size(20.dp))
                }
            }
        }
    }
}

@Composable
private fun TabHeading(title: String, hint: String) {
    val c = LocalMoveColors.current
    Column {
        Text(title, color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 34.sp, lineHeight = 38.sp)
        Text(hint, color = c.muted, fontSize = 16.sp, lineHeight = 22.sp, modifier = Modifier.padding(top = 4.dp))
    }
}

@Composable
private fun SubmittedPane(codLine: String?, onContinue: () -> Unit) {
    val c = LocalMoveColors.current
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(c.ground)
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Box(
            modifier = Modifier
                .size(112.dp)
                .clip(CircleShape)
                .background(c.chip)
                .border(2.dp, c.success, CircleShape),
            contentAlignment = Alignment.Center
        ) {
            Icon(Icons.Filled.Check, contentDescription = null, tint = c.success, modifier = Modifier.size(56.dp))
        }
        Text("Proof submitted", color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 40.sp, modifier = Modifier.padding(top = 24.dp))
        Text("This stop is done.", color = c.muted, fontSize = 16.sp, textAlign = TextAlign.Center, modifier = Modifier.padding(top = 6.dp))
        codLine?.let {
            Text(it, color = c.amber, fontSize = 16.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(top = 10.dp))
        }
        Spacer(Modifier.height(32.dp))
        MoveBigButton(label = "CONTINUE", onClick = onContinue)
    }
}

@Composable
private fun CodSection(
    amount: Double,
    currency: String?,
    /** The exact amount or nothing: no partial collection to record. */
    exact: Boolean,
    collected: Boolean,
    onToggle: (Boolean) -> Unit,
    partialAmountInput: String,
    onPartialAmountChanged: (String) -> Unit,
) {
    val c = LocalMoveColors.current
    MovePanel(tone = if (collected) MoveTone.Amber else MoveTone.Neutral) {
        // The whole row toggles — a switch alone is too small for gloves.
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 56.dp)
                .toggleable(value = collected, onValueChange = onToggle, role = Role.Switch),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Column(Modifier.weight(1f)) {
                Text("CASH ON DELIVERY", color = c.amber, fontSize = 12.sp, letterSpacing = 2.4.sp)
                Text(formatMoney((amount * 100).roundToLong(), currency), color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 34.sp)
                Text(
                    when {
                        collected -> "Collected"
                        exact -> "Collect exactly this, then switch on"
                        else -> "Switch on once the cash is in hand"
                    },
                    color = c.muted, fontSize = 13.sp)
            }
            Switch(
                checked = collected,
                onCheckedChange = null,
                colors = SwitchDefaults.colors(
                    checkedThumbColor = c.amberInk,
                    checkedTrackColor = c.amber,
                    checkedBorderColor = c.amber,
                    uncheckedThumbColor = c.muted,
                    uncheckedTrackColor = c.chip,
                    uncheckedBorderColor = c.hairline,
                )
            )
        }
        // Partial amount input — shown when the toggle is ON so the driver can
        // record a partial collection (customer only had partial cash).
        // Blank = full amount collected; any positive value overrides the total.
        if (collected && !exact) {
            Spacer(Modifier.height(12.dp))
            MoveTextField(
                value = partialAmountInput,
                onValueChange = onPartialAmountChanged,
                label = "Amount collected (${currency ?: "cash"})",
                placeholder = "%,.2f".format(amount),
                keyboardType = KeyboardType.Decimal,
            )
            if (partialAmountInput.isNotEmpty()) {
                val partial = partialAmountInput.toDoubleOrNull()
                if (partial != null && partial < amount) {
                    Text(
                        "Partial collection — shortfall ${formatMoney(((amount - partial) * 100).roundToLong(), currency)}",
                        color = c.amber,
                        fontSize = 13.sp,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                }
            }
        }
    }
}

/**
 * Photo capture section backed by the system camera (ActivityResultContracts.TakePicture).
 *
 * Tapping the viewfinder or the capture button fires the system camera app.
 * No embedded CameraX preview inside the scrollable form.
 *
 * Flow:
 *   1. Tap  →  request CAMERA permission if not yet granted
 *   2. Permission granted  →  create a FileProvider URI in context.filesDir
 *   3. System camera launches full-screen (familiar UX, no re-implementation)
 *   4. On confirm in camera app  →  TakePicture returns true  →  onCaptured(path)
 *
 * FileProvider authority must match the `<provider>` declared in AndroidManifest.xml.
 */
@Composable
private fun PhotoSection(
    photoPath: String?,
    onCaptured: (String) -> Unit,
    taskId: String,
    context: Context
) {
    val c = LocalMoveColors.current
    // Stable file path — same name on retake so old file is overwritten cleanly.
    val photoFile = remember(taskId) { File(context.filesDir, "photo_$taskId.jpg") }
    val captured = photoPath != null
    // Bumped on every capture: a retake reuses the file name, so the preview
    // needs something that changes to decode the new shot.
    var photoVersion by remember { mutableIntStateOf(0) }
    val photo = rememberPhotoBitmap(photoPath, photoVersion)

    var cameraPermissionGranted by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED
        )
    }

    val scope = rememberCoroutineScope()

    // TakePicture writes the photo to a FileProvider URI and returns success flag.
    val photoUri = remember(taskId) {
        FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", photoFile)
    }
    val takePictureLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.TakePicture()
    ) { success ->
        if (success) {
            scope.launch(Dispatchers.IO) {
                ImageCompressor.compressToFile(photoFile)
                withContext(Dispatchers.Main) {
                    photoVersion++
                    onCaptured(photoFile.absolutePath)
                }
            }
        }
    }
    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        cameraPermissionGranted = granted
        if (granted) takePictureLauncher.launch(photoUri)
    }

    fun launchCamera() {
        if (cameraPermissionGranted) takePictureLauncher.launch(photoUri)
        else cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
    }

    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        MoveViewfinder(
            Modifier
                .height(220.dp)
                .clickable(role = Role.Button, onClickLabel = if (captured) "Retake photo" else "Take photo") { launchCamera() }
        ) {
            if (photo != null) {
                MovePhotoFill(photo, caption = "Tap to retake", contentDescription = "Photo of the drop you took")
            } else Column(
                modifier = Modifier.fillMaxSize().padding(28.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Icon(
                    Icons.Filled.CameraAlt,
                    contentDescription = null,
                    tint = if (captured) c.success else c.accent,
                    modifier = Modifier.size(44.dp)
                )
                Text(
                    if (captured) "Photo taken" else "Frame the parcel at the door",
                    color = c.ink,
                    fontSize = 17.sp,
                    fontWeight = FontWeight.SemiBold,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.padding(top = 10.dp),
                )
                Text(
                    if (captured) "Tap to retake" else "The system camera opens",
                    color = c.muted,
                    fontSize = 13.sp,
                )
            }
        }
        MoveBigButton(
            label = if (captured) "RETAKE PHOTO" else "TAKE THE PHOTO",
            onClick = { launchCamera() },
            filled = !captured,
            icon = Icons.Filled.CameraAlt,
        )
    }
}

/**
 * Delivery PIN section.
 *
 * The recipient normally has the PIN already — the customer app shows it from
 * booking — so the keypad is shown straight away and the sixth digit verifies
 * automatically (POST /v1/otps/verify). "Text one" asks pod to send a PIN; pod
 * keeps a live PIN rather than replacing it, and says so. "Send a new PIN"
 * replaces it, which is why it is its own button.
 *
 * pod's reasons (wrong with attempts left, locked, none issued) are shown
 * inline so the rest of the form stays usable.
 */
@Composable
private fun PinSection(
    otpToken: String?,
    otpSent: Boolean,
    isSendingOtp: Boolean,
    isVerifyingOtp: Boolean,
    otpError: String?,
    onSendPin: () -> Unit,
    onSendNewPin: () -> Unit,
    onConfirmOtp: (String) -> Unit,
) {
    val c = LocalMoveColors.current
    var entered by remember { mutableStateOf("") }

    // A PIN pod turned down is cleared once the check finishes, so the next
    // attempt starts from empty slots rather than six stale digits.
    LaunchedEffect(isVerifyingOtp) {
        if (!isVerifyingOtp && otpToken == null && entered.length == PIN_LENGTH) entered = ""
    }

    // Title and hint live in the tab heading; this is the entry itself.
    Column {
        if (otpToken == null) {
            // Slots
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                repeat(PIN_LENGTH) { i ->
                    val digit = entered.getOrNull(i)
                    val isCursor = i == entered.length && !isVerifyingOtp
                    val shape = RoundedCornerShape(16.dp)
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .height(96.dp)
                            .clip(shape)
                            .background(if (digit != null) c.accentPanel else c.chip)
                            .border(
                                2.dp,
                                when {
                                    digit != null -> c.accentBorder
                                    isCursor -> c.accent
                                    else -> c.hairline
                                },
                                shape
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(digit?.toString() ?: "", color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 34.sp)
                    }
                }
            }

            // Keypad — 64 dp keys, no soft keyboard to fight with gloves on.
            Column(
                modifier = Modifier.fillMaxWidth().padding(top = 16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                listOf("1", "2", "3", "4", "5", "6", "7", "8", "9", KEY_CLEAR, "0", KEY_DELETE).chunked(3).forEach { row ->
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        row.forEach { key ->
                            PinKey(key = key, enabled = !isVerifyingOtp, modifier = Modifier.weight(1f)) {
                                when (key) {
                                    KEY_CLEAR -> entered = ""
                                    KEY_DELETE -> entered = entered.dropLast(1)
                                    else -> if (entered.length < PIN_LENGTH) {
                                        entered += key
                                        // Verifies as soon as the sixth digit is in.
                                        if (entered.length == PIN_LENGTH) onConfirmOtp(entered)
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if (isVerifyingOtp) {
                Row(
                    modifier = Modifier.padding(top = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    CircularProgressIndicator(color = c.accent, modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
                    Text("Checking the PIN…", color = c.muted, fontSize = 14.sp)
                }
            }

            // Inline PIN error (wrong code, network failure, expired or locked).
            // Shown inside the section so the global error surface stays clean.
            otpError?.let { err ->
                Text(err, color = c.penalty, fontSize = 14.sp, lineHeight = 19.sp, modifier = Modifier.padding(top = 12.dp))
            }

            Spacer(Modifier.height(14.dp))
            // "Text one" keeps a live PIN; once pod has answered, the only send
            // left is a replacement.
            MoveBigButton(
                label = if (otpSent) "SEND A NEW PIN" else "NO PIN? TEXT THEM ONE",
                onClick = if (otpSent) onSendNewPin else onSendPin,
                filled = false,
                loading = isSendingOtp,
                height = 56.dp,
            )
        }
    }
}

private const val KEY_CLEAR = "CLEAR"
private const val KEY_DELETE = "DELETE"

@Composable
private fun PinKey(key: String, enabled: Boolean, modifier: Modifier, onPress: () -> Unit) {
    val c = LocalMoveColors.current
    val shape = RoundedCornerShape(18.dp)
    val fg = if (enabled) c.ink else c.muted
    Box(
        modifier = modifier
            .height(72.dp)
            .clip(shape)
            .background(c.chip)
            .border(1.dp, c.hairline, shape)
            .clickable(enabled = enabled, role = Role.Button, onClick = onPress),
        contentAlignment = Alignment.Center,
    ) {
        when (key) {
            KEY_DELETE -> Icon(Icons.AutoMirrored.Filled.Backspace, contentDescription = "Delete digit", tint = fg, modifier = Modifier.size(26.dp))
            KEY_CLEAR -> Text("CLEAR", color = c.muted, fontSize = 13.sp, fontWeight = FontWeight.Bold, letterSpacing = 1.2.sp)
            else -> Text(key, color = fg, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 30.sp)
        }
    }
}

@Composable
private fun FailureReasonSheet(
    onSelect: (FailureReason) -> Unit,
    onDismiss: () -> Unit
) {
    val c = LocalMoveColors.current
    val shape = RoundedCornerShape(topStart = 24.dp, topEnd = 24.dp)
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(c.scrim),
        contentAlignment = Alignment.BottomCenter
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(shape)
                .background(c.surface)
                .border(1.dp, c.hairline, shape)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp, vertical = 24.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Text("COULDN'T DELIVER", color = c.penalty, fontSize = 12.sp, fontWeight = FontWeight.Bold, letterSpacing = 2.4.sp)
            Text("What happened?", color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 30.sp)
            Text("Pick the reason this delivery could not be completed.", color = c.muted, fontSize = 15.sp)
            Spacer(Modifier.height(4.dp))

            FailureReason.entries.forEach { reason ->
                MoveBigButton(label = reason.displayName, onClick = { onSelect(reason) }, filled = false, tone = MoveTone.Neutral, height = 60.dp)
            }

            Spacer(Modifier.height(6.dp))
            MoveBigButton(label = "CANCEL", onClick = onDismiss, filled = false, tone = MoveTone.Neutral, height = 56.dp)
            Spacer(Modifier.navigationBarsPadding())
        }
    }
}

private fun saveBitmap(context: Context, bitmap: Bitmap, filename: String): String {
    val file = File(context.filesDir, filename)
    FileOutputStream(file).use { out -> bitmap.compress(Bitmap.CompressFormat.PNG, 90, out) }
    return file.absolutePath
}
