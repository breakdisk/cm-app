package io.logisticos.driver.feature.delivery.ui

import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Chat
import androidx.compose.material.icons.filled.Phone
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.hilt.navigation.compose.hiltViewModel
import android.os.SystemClock
import io.logisticos.driver.core.common.JobKind
import io.logisticos.driver.core.common.formatMoney
import io.logisticos.driver.core.database.entity.TaskType
import kotlin.math.roundToLong
import io.logisticos.driver.core.designsystem.*
import io.logisticos.driver.core.network.service.LeaveQuoteData
import io.logisticos.driver.feature.delivery.presentation.ArrivalViewModel
import io.logisticos.driver.feature.delivery.presentation.GraceClock
import io.logisticos.driver.feature.delivery.presentation.GraceTone
import io.logisticos.driver.feature.delivery.presentation.formatGrace
import io.logisticos.driver.feature.delivery.presentation.graceTone
import kotlinx.coroutines.delay

/**
 * At the stop: who, where, what to collect, and the one button that starts the
 * handover. Pickups and hub drops go on to PickupScreen, deliveries to PodScreen.
 */
@Composable
fun ArrivalScreen(
    taskId: String,
    /** Carries the taskType so the nav graph can route pickups to PickupScreen
     *  and deliveries (or returns / hub-drops) to PodScreen. Without this
     *  branch, pickup tasks landed on PodScreen with all requires-* false
     *  and the driver saw a screen with no capture UI — the "no POD prompt"
     *  bug operations reported. */
    onStartTask: (taskId: String, taskType: TaskType, requiresPhoto: Boolean, requiresSignature: Boolean, requiresOtp: Boolean, isCod: Boolean, codAmount: Double) -> Unit,
    /** Opens the thread with the customer on this job; hidden when null. */
    onOpenChat: ((shipmentId: String, customerName: String, customerPhone: String) -> Unit)? = null,
    /** Opens the drop / release sheet; hidden when null or the server says no. */
    onLeave: ((taskId: String) -> Unit)? = null,
    onBack: () -> Unit = {},
    viewModel: ArrivalViewModel = hiltViewModel()
) {
    val state by viewModel.uiState.collectAsState()
    val context = LocalContext.current
    val c = LocalMoveColors.current
    val currency = LocalJobCurrency.current

    LaunchedEffect(taskId) { viewModel.load(taskId) }

    // "I'm here", repeated while the driver is on this screen: the server
    // starts the clock once their fix is inside the stop's geofence (they may
    // still be walking up), and the answer flips to release when it runs out.
    LaunchedEffect(taskId) {
        while (true) {
            viewModel.arrive(taskId)
            delay(ARRIVE_EVERY_MS)
        }
    }

    val task = state.task
    val packing = task != null && task.taskType == TaskType.DELIVERY && JobKind.isPacking(task.deliveryCategory)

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
        // Back affordance — drivers who tap the wrong stop must always have
        // a way out.
        MoveScreenHeader(
            label = when (task?.taskType) {
                null              -> "Arriving"
                TaskType.PICKUP   -> "Arrived · pickup"
                TaskType.RETURN,
                TaskType.HUB_DROP -> "Arrived · hub"
                else              -> if (packing) "Arrived · deliver packing" else "Arrived · stop"
            },
            title = task?.recipientName ?: "Loading the stop",
            onBack = onBack,
        )

        if (task == null) {
            if (!state.isTransitioning) {
                Box(Modifier.fillMaxWidth().padding(top = 64.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(color = c.accent)
                }
            }
            return@Column
        }

        val tone = when (task.taskType) {
            TaskType.RETURN, TaskType.HUB_DROP -> MoveTone.Amber
            else -> MoveTone.Accent
        }
        val typeLabel = when (task.taskType) {
            TaskType.PICKUP   -> "Pickup"
            TaskType.RETURN   -> "Return"
            TaskType.HUB_DROP -> "Hub drop"
            else              -> if (packing) "Empty boxes" else "Delivery"
        }
        val address = remember(task.address) { splitAddress(task.address) }

        Column(
            modifier = Modifier.padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            // Kicker + address headline: the house number is what the driver
            // reads from the cab, so it is the biggest thing on the screen.
            Column {
                Text(
                    when (task.taskType) {
                        TaskType.PICKUP   -> "STOP · PICKUP"
                        TaskType.RETURN,
                        TaskType.HUB_DROP -> "STOP · HUB DROP"
                        else              -> if (packing) "STOP · DELIVER PACKING" else "STOP · DROP-OFF"
                    },
                    color = c.tone(tone), fontSize = 13.sp, fontWeight = FontWeight.Bold, letterSpacing = 2.4.sp,
                )
                address.number?.let { number ->
                    Text(
                        number,
                        color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold,
                        fontSize = 88.sp, lineHeight = 84.sp, maxLines = 1,
                        modifier = Modifier.padding(top = 6.dp),
                    )
                }
                Text(
                    address.headline,
                    color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold,
                    fontSize = 30.sp, lineHeight = 34.sp,
                    modifier = Modifier.padding(top = if (address.number == null) 6.dp else 0.dp),
                )
                val detail = task.notes?.takeIf { it.isNotBlank() }
                    ?: address.rest?.takeIf { it.isNotBlank() }
                    ?: task.recipientName.takeIf { it.isNotBlank() }
                detail?.let {
                    Text(it, color = c.muted, fontSize = 17.sp, lineHeight = 24.sp, modifier = Modifier.padding(top = 8.dp))
                }
            }

            // Real fields only.
            MoveStatTile(label = "AWB", value = task.awb, modifier = Modifier.fillMaxWidth())
            val tiles = buildList<@Composable (Modifier) -> Unit> {
                if (task.taskType == TaskType.DELIVERY) {
                    add { m ->
                        if (task.isCod) MoveStatTile("Collect", formatMoney((task.codAmount * 100).roundToLong(), currency), m, valueColor = c.amber)
                        else MoveStatTile("Collect", "None", m)
                    }
                }
                add { m -> MoveStatTile("Type", typeLabel, m) }
                val proof = buildList {
                    if (task.requiresOtp && !packing) add("PIN")
                    if (task.requiresPhoto) add("Photo")
                    if (task.requiresSignature) add("Signature")
                }
                if (proof.isNotEmpty()) add { m -> MoveStatTile("Proof", proof.joinToString(" + "), m) }
                if (task.stopOrder > 0) add { m -> MoveStatTile("Stop", "#${task.stopOrder}", m) }
            }
            tiles.chunked(2).forEach { pair ->
                Row(
                    Modifier.fillMaxWidth().height(IntrinsicSize.Min),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    pair.forEach { tile -> tile(Modifier.weight(1f).fillMaxHeight()) }
                    if (pair.size == 1) Spacer(Modifier.weight(1f))
                }
            }

            state.leave?.let { quote ->
                GracePanel(quote = quote, onExpired = { viewModel.arrive(taskId) })
            }

            // Contact card: who to reach, and the two ways to do it. Chat keeps
            // the thread on the job; call dials the recipient directly.
            val canChat = onOpenChat != null && task.shipmentId.isNotBlank()
            val canCall = task.recipientPhone.isNotBlank()
            MovePanel {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                    Box(
                        Modifier.size(52.dp).clip(CircleShape).background(c.accentPanel).border(1.dp, c.accentBorder, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(initialsOf(task.recipientName), color = c.accent, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 20.sp)
                    }
                    Column(Modifier.weight(1f)) {
                        Text(task.recipientName, color = c.ink, fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 22.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
                        Text(
                            when (task.taskType) {
                                TaskType.PICKUP -> "Pickup contact"
                                TaskType.RETURN, TaskType.HUB_DROP -> "Hub contact"
                                else -> "Customer"
                            },
                            color = c.muted, fontSize = 14.sp,
                        )
                    }
                }
                if (canChat || canCall) {
                    Row(Modifier.fillMaxWidth().padding(top = 14.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        if (canCall) {
                            MoveBigButton(
                                label = "CALL",
                                onClick = {
                                    context.startActivity(Intent(Intent.ACTION_DIAL, Uri.parse("tel:${task.recipientPhone}")))
                                },
                                modifier = Modifier.weight(1f),
                                filled = false,
                                icon = Icons.Filled.Phone,
                                height = 68.dp,
                            )
                        }
                        if (canChat) {
                            MoveBigButton(
                                label = "CHAT",
                                onClick = { onOpenChat?.invoke(task.shipmentId, task.recipientName, task.recipientPhone) },
                                modifier = Modifier.weight(1f),
                                icon = Icons.AutoMirrored.Filled.Chat,
                                height = 68.dp,
                            )
                        }
                    }
                }
            }

            // Leaving: the server has already said whether it is a drop or a
            // release. Nothing shows when it says neither (the load is aboard
            // and the customer is not late — that is a failed delivery).
            val mode = state.leave?.mode
            if (onLeave != null && mode != null) {
                MoveBigButton(
                    label = if (mode == "release") "RELEASE THIS STOP" else "LEAVE THIS JOB",
                    onClick = { onLeave(taskId) },
                    filled = false,
                    tone = if (mode == "release") MoveTone.Accent else MoveTone.Penalty,
                    height = 60.dp,
                )
            }
        }
        // Clear of the swipe bar pinned below.
        Spacer(Modifier.height(16.dp))
      }

      // The one action that starts the handover — pinned, outside the scroll.
      if (task != null) {
        MoveSwipeToConfirm(
            label = when (task.taskType) {
                TaskType.PICKUP   -> "SWIPE TO START THE PICKUP"
                TaskType.RETURN,
                TaskType.HUB_DROP -> "SWIPE TO START THE HUB DROP"
                else              -> "SWIPE WHEN UNLOADED"
            },
            idleLabel = "STARTING…",
            enabled = !state.isTransitioning,
            onConfirm = {
                viewModel.startTask(taskId) {
                    onStartTask(
                        taskId,
                        task.taskType,
                        task.requiresPhoto,
                        task.requiresSignature,
                        task.requiresOtp,
                        task.isCod,
                        task.codAmount
                    )
                }
            },
            modifier = Modifier
                .padding(horizontal = 16.dp)
                .padding(top = 8.dp)
                .navigationBarsPadding()
                .padding(bottom = 12.dp),
        )
      }
    }
}

/** An address split for the headline: the house/building number apart from the street. */
internal data class AddressParts(val number: String?, val headline: String, val rest: String?)

private val HOUSE_NUMBER = Regex("""^(\d{1,5}[A-Za-z]?)[\s,]+(\S.*)$""")

/**
 * "12B Rizal St, Makati" -> number "12B", headline "Rizal St, Makati".
 * Without a leading house number the first line is the headline and later
 * lines become [AddressParts.rest].
 */
internal fun splitAddress(raw: String): AddressParts {
    val lines = raw.trim().lines().map { it.trim() }.filter { it.isNotEmpty() }
    val first = lines.firstOrNull() ?: return AddressParts(null, raw.trim(), null)
    val rest = lines.drop(1).joinToString("\n").ifBlank { null }
    val m = HOUSE_NUMBER.matchEntire(first)
    return if (m != null) AddressParts(m.groupValues[1], m.groupValues[2], rest)
    else AddressParts(null, first, rest)
}

internal fun initialsOf(name: String): String {
    val parts = name.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
    return when {
        parts.isEmpty() -> "?"
        parts.size == 1 -> parts[0].take(1).uppercase()
        else -> (parts.first().take(1) + parts.last().take(1)).uppercase()
    }
}

/** How often the stop screen tells the server the driver is still here. */
private const val ARRIVE_EVERY_MS = 30_000L

/**
 * The design's "free time left": the server's deadline, counted down on the
 * phone's monotonic clock from the server's own `as_of`. Amber in the last ten
 * minutes, red past it. Absent until the server starts the clock.
 */
@Composable
private fun GracePanel(quote: LeaveQuoteData, onExpired: () -> Unit) {
    val c = LocalMoveColors.current
    val fetchedAt = remember(quote) { SystemClock.elapsedRealtime() }
    val clock = remember(quote, fetchedAt) { GraceClock.from(quote.graceExpiresAt, quote.asOf, fetchedAt) } ?: return

    var now by remember { mutableLongStateOf(SystemClock.elapsedRealtime()) }
    LaunchedEffect(clock) {
        while (true) {
            now = SystemClock.elapsedRealtime()
            delay(1_000)
        }
    }
    val remaining = clock.remainingMs(now)
    val tone = graceTone(remaining)

    // The moment it runs out, ask the server: its answer turns the leave
    // button from a drop into a release.
    LaunchedEffect(tone == GraceTone.Over) {
        if (tone == GraceTone.Over && quote.mode != "release") onExpired()
    }

    val moveTone = when (tone) {
        GraceTone.Running -> MoveTone.Accent
        GraceTone.Closing -> MoveTone.Amber
        GraceTone.Over    -> MoveTone.Penalty
    }
    MovePanel(tone = moveTone) {
        Text(
            if (tone == GraceTone.Over) "PAST THE FREE TIME" else "FREE TIME LEFT",
            color = c.tone(moveTone), fontSize = 12.sp, letterSpacing = 2.4.sp,
        )
        Text(
            formatGrace(remaining),
            color = c.tone(moveTone), fontFamily = Condensed, fontWeight = FontWeight.Bold, fontSize = 44.sp,
        )
        Text(
            when (tone) {
                GraceTone.Running -> "The customer has until then. Leaving before it runs out is a drop."
                GraceTone.Closing -> "Nearly out. After that you can release this stop with nothing on you."
                GraceTone.Over    -> "The customer is late. You can release this stop with nothing on you."
            },
            color = c.muted, fontSize = 14.sp, lineHeight = 20.sp,
        )
    }
}
