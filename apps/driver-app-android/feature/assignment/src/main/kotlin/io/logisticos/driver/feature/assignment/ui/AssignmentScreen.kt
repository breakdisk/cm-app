package io.logisticos.driver.feature.assignment.ui

import io.logisticos.driver.core.common.JobKind
import io.logisticos.driver.core.common.formatMoney
import io.logisticos.driver.core.designsystem.LocalJobCurrency
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.hilt.navigation.compose.hiltViewModel
import io.logisticos.driver.core.common.AssignmentPayload
import io.logisticos.driver.core.designsystem.Condensed
import io.logisticos.driver.core.designsystem.LocalMoveColors
import io.logisticos.driver.core.designsystem.MoveBigButton
import io.logisticos.driver.core.designsystem.MoveDetailRow
import io.logisticos.driver.core.designsystem.MoveDivider
import io.logisticos.driver.core.designsystem.MoveLabel
import io.logisticos.driver.core.designsystem.MoveNotice
import io.logisticos.driver.core.designsystem.MovePanel
import io.logisticos.driver.core.designsystem.MoveScreenHeader
import io.logisticos.driver.core.designsystem.MoveStatTile
import io.logisticos.driver.core.designsystem.MoveTone
import io.logisticos.driver.feature.assignment.presentation.AssignmentViewModel

private val REJECT_REASONS = listOf(
    "ALREADY_BUSY"       to "Already on another delivery",
    "TOO_FAR"            to "Pickup too far away",
    "VEHICLE_ISSUE"      to "Vehicle issue",
    "PERSONAL_EMERGENCY" to "Personal emergency",
    "OTHER"              to "Other reason",
)

/**
 * Full-screen assignment shown when dispatch assigns a new shipment to this
 * driver via FCM. The driver must explicitly Accept or Reject before
 * navigating elsewhere. Styled on the Move design system, like the offer detail.
 *
 * [payload] is passed from [PendingAssignmentBus] via the nav graph.
 * [onAccepted] navigates to the Route tab (task is now in task list).
 * [onRejected] pops back to Home (assignment declined, re-dispatch triggered).
 */
@Composable
fun AssignmentScreen(
    payload: AssignmentPayload,
    onAccepted: () -> Unit,
    onRejected: () -> Unit,
    viewModel: AssignmentViewModel = hiltViewModel<AssignmentViewModel,
            AssignmentViewModel.Factory> { it.create(payload) }
) {
    val c = LocalMoveColors.current
    val state by viewModel.uiState.collectAsState()

    // Track which action completed so we route correctly after isDone fires.
    var accepted by remember { mutableStateOf(false) }
    LaunchedEffect(state.isDone) {
        if (state.isDone) {
            if (accepted) onAccepted() else onRejected()
        }
    }

    if (state.showRejectSheet) {
        RejectReasonSheet(
            onDismiss = { viewModel.dismissRejectSheet() },
            onSelect  = { reason -> viewModel.reject(reason) }
        )
    }

    val isPickup = state.taskType == "pickup"
    val packing = !isPickup && JobKind.isPacking(state.deliveryCategory)
    val busy = state.isAccepting || state.isRejecting
    val collects = state.codAmountCents > 0 && !isPickup

    Column(Modifier.fillMaxSize().background(c.ground)) {
        MoveScreenHeader(
            label = "New assignment",
            title = state.customerName.ifBlank { state.trackingNumber.ifBlank { "Assignment" } },
        )
        Column(
            Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, top = 6.dp, bottom = 16.dp),
        ) {
            MoveLabel(if (isPickup) "Pickup" else if (packing) "Deliver packing" else "Delivery", dot = if (isPickup) c.amber else c.accent)
            Spacer(Modifier.height(10.dp))
            Text(
                state.address.ifBlank { "Address not provided" },
                color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 28.sp, lineHeight = 32.sp,
            )

            Spacer(Modifier.height(20.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                MoveStatTile(
                    "Task", if (isPickup) "Pickup" else if (packing) "Empty boxes" else "Delivery",
                    Modifier.weight(1f), meta = "type",
                )
                MoveStatTile(
                    "Collect",
                    if (collects) formatMoney(state.codAmountCents, LocalJobCurrency.current, trimWhole = true) else "None",
                    Modifier.weight(1f), meta = "cash at door",
                    valueColor = if (collects) c.amber else null,
                )
            }

            Spacer(Modifier.height(24.dp))
            MoveLabel("Manifest")
            Spacer(Modifier.height(14.dp))
            MovePanel(padding = 17.dp) {
                MoveDetailRow("Tracking", state.trackingNumber.ifBlank { state.shipmentId.ifBlank { "—" } })
                MoveDivider(Modifier.padding(vertical = 14.dp))
                MoveDetailRow("Contact", state.customerName.ifBlank { "—" })
                MoveDivider(Modifier.padding(vertical = 14.dp))
                MoveDetailRow("Address", state.address.ifBlank { "—" })
            }

            state.error?.let { err ->
                Spacer(Modifier.height(16.dp))
                MoveNotice("Couldn't complete that", err, MoveTone.Penalty)
            }
        }

        Column(
            Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 16.dp).navigationBarsPadding(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            MoveBigButton(
                label = "ACCEPT",
                onClick = {
                    accepted = true
                    viewModel.accept()
                },
                filled = true,
                enabled = !busy,
                loading = state.isAccepting,
            )
            MoveBigButton(
                label = "REJECT",
                onClick = { viewModel.showRejectSheet() },
                filled = false,
                tone = MoveTone.Penalty,
                enabled = !busy,
                loading = state.isRejecting,
                height = 60.dp,
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun RejectReasonSheet(
    onDismiss: () -> Unit,
    onSelect:  (reason: String) -> Unit,
) {
    val c = LocalMoveColors.current
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        containerColor   = c.surface,
        tonalElevation   = 0.dp,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp)
                .padding(bottom = 32.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Text(
                text = "Reason for rejection",
                color = c.ink,
                fontFamily = Condensed,
                fontSize = 22.sp,
                fontWeight = FontWeight.Bold,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(bottom = 6.dp)
            )
            REJECT_REASONS.forEach { (code, label) ->
                MoveBigButton(
                    label = label,
                    onClick = { onSelect(code) },
                    filled = false,
                    tone = MoveTone.Neutral,
                    height = 56.dp,
                )
            }
        }
    }
}
