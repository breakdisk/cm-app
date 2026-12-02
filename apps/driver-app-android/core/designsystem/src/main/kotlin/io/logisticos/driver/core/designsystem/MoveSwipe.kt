package io.logisticos.driver.core.designsystem

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/** Fraction of the knob's travel past which a release commits. */
internal const val SWIPE_COMMIT_THRESHOLD = 0.72f

/** Drag progress in 0..1; a zero (or negative) travel yields 0 rather than dividing by zero. */
internal fun swipeProgress(offsetPx: Float, travelPx: Float): Float =
    if (travelPx <= 0f) 0f else (offsetPx / travelPx).coerceIn(0f, 1f)

/** Strictly past the threshold commits; exactly on it springs back. */
internal fun swipeCommits(progress: Float): Boolean = progress > SWIPE_COMMIT_THRESHOLD

private val TrackHeight = 76.dp
private val KnobSize = 60.dp
private val KnobInset = 8.dp
private val NudgeDistance = 7.dp

/**
 * Swipe-to-confirm for consequential driver actions. Never swipe-only: a
 * double-tap and the accessibility click action confirm too, so TalkBack and
 * switch users are not locked out.
 */
@Composable
fun MoveSwipeToConfirm(
    label: String,
    onConfirm: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    idleLabel: String? = null,
) {
    val c = LocalMoveColors.current
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val currentOnConfirm by rememberUpdatedState(onConfirm)

    val knobPx = with(density) { KnobSize.toPx() }
    val insetPx = with(density) { KnobInset.toPx() }
    var trackWidthPx by remember { mutableStateOf(0) }
    val travelPx = (trackWidthPx - knobPx - 2 * insetPx).coerceAtLeast(0f)

    val offset = remember { Animatable(0f) }
    var dragging by remember { mutableStateOf(false) }
    // True from the moment a confirm fires until the knob is back home.
    var confirming by remember { mutableStateOf(false) }

    fun confirm() {
        if (!enabled || confirming) return
        confirming = true
        currentOnConfirm()
        scope.launch {
            try {
                offset.animateTo(0f, spring(dampingRatio = 0.6f, stiffness = Spring.StiffnessMediumLow))
            } finally {
                confirming = false
            }
        }
    }

    val nudge by rememberInfiniteTransition(label = "swipeNudge").animateFloat(
        initialValue = 0f,
        targetValue = with(density) { NudgeDistance.toPx() },
        animationSpec = infiniteRepeatable(tween(1200, easing = FastOutSlowInEasing), RepeatMode.Reverse),
        label = "nudge",
    )
    val nudgePx = if (enabled && !dragging && !confirming && offset.value == 0f) nudge else 0f
    val knobX = offset.value + nudgePx

    val shape = RoundedCornerShape(22.dp)
    val knobShape = RoundedCornerShape(18.dp)
    val shownLabel = if (enabled) label else (idleLabel ?: label)

    Box(
        modifier
            .fillMaxWidth()
            .height(TrackHeight)
            .clip(shape)
            .background(if (enabled) c.accentPanel else c.chip)
            .border(1.dp, if (enabled) c.accentBorder else c.hairline, shape)
            .onSizeChanged { trackWidthPx = it.width }
            .clearAndSetSemantics {
                role = Role.Button
                contentDescription = shownLabel
                if (enabled) onClick(label = label) { confirm(); true } else disabled()
            }
            .pointerInput(enabled) {
                if (enabled) detectTapGestures(onDoubleTap = { confirm() })
            }
            .pointerInput(enabled, travelPx) {
                if (!enabled) return@pointerInput
                detectHorizontalDragGestures(
                    onDragStart = { dragging = true },
                    onDragCancel = {
                        dragging = false
                        scope.launch { offset.animateTo(0f, spring(dampingRatio = 0.6f)) }
                    },
                    onDragEnd = {
                        dragging = false
                        if (swipeCommits(swipeProgress(offset.value, travelPx))) {
                            confirm()
                        } else {
                            scope.launch { offset.animateTo(0f, spring(dampingRatio = 0.6f)) }
                        }
                    },
                    onHorizontalDrag = { change, delta ->
                        change.consume()
                        if (!confirming) {
                            scope.launch { offset.snapTo((offset.value + delta).coerceIn(0f, travelPx)) }
                        }
                    },
                )
            },
    ) {
        if (enabled) {
            Box(
                Modifier
                    .fillMaxHeight()
                    .width(with(density) { (insetPx + knobX + knobPx).toDp() })
                    .background(c.accentBorder)
            )
        }
        // "SWIPE TO THE NEXT STOP" does not fit a 360 dp phone at 16 sp, nor a
        // 393 dp one at a raised font scale: shrink to fit. TalkBack reads the
        // full label from the semantics above.
        MoveFitText(
            shownLabel,
            maxSp = 16f,
            minSp = 11f,
            color = if (enabled) c.ink else c.muted,
            fontWeight = FontWeight.Bold,
            letterSpacingEm = 0.1f,
            textAlign = TextAlign.Center,
            modifier = Modifier
                .align(Alignment.CenterStart)
                .fillMaxWidth()
                // Clear of the knob at rest; the right side needs only a margin.
                .padding(start = KnobInset + KnobSize + 8.dp, end = 16.dp),
        )
        Box(
            Modifier
                .padding(start = KnobInset, top = KnobInset)
                .offset { IntOffset(knobX.roundToInt(), 0) }
                .size(KnobSize)
                .clip(knobShape)
                .background(if (enabled) c.accent else c.chip),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                Icons.AutoMirrored.Filled.ArrowForward,
                contentDescription = null,
                tint = if (enabled) c.accentInk else c.muted,
                modifier = Modifier.size(26.dp),
            )
        }
    }
}
