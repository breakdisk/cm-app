package io.logisticos.driver.feature.navigation.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Navigation
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.hilt.navigation.compose.hiltViewModel
import io.logisticos.driver.core.designsystem.Condensed
import io.logisticos.driver.core.designsystem.LocalMoveColors
import io.logisticos.driver.core.designsystem.MoveBigButton
import io.logisticos.driver.core.designsystem.MoveScreenHeader
import io.logisticos.driver.core.designsystem.MoveStatTile
import io.logisticos.driver.feature.navigation.presentation.NavigationViewModel
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

private val MapMinHeight = 140.dp

/**
 * Turn card (~110) + tiles (~90) + gaps (24) + a ~96 dp map: below this the
 * weighted map would be a sliver, so scroll with a [MapMinHeight] map instead.
 * A 360×640 phone has ~324 dp here (status bar, header, button, tab bar and the
 * system nav bar under it), and stays weighted with the tiles in view.
 */
private val CompactNavHeight = 320.dp

/**
 * Navigation to a stop (driver design): header, a turn card, the live map in a
 * rounded frame, ETA / distance / drive tiles and a glove-sized "I've arrived".
 * Turn text is whatever the route's steps give us; with none, the card shows the
 * destination and the distance left rather than invented guidance.
 */
@Composable
fun NavigationScreen(
    taskId: String,
    onArrived: () -> Unit,
    onBack: () -> Unit = {}
) {
    val viewModel: NavigationViewModel = hiltViewModel(
        creationCallback = { factory: NavigationViewModel.Factory -> factory.create(taskId) }
    )
    val state by viewModel.uiState.collectAsState()
    val c = LocalMoveColors.current
    val task = state.task
    val route = state.route

    val street = task?.address?.substringBefore(',')?.trim().orEmpty()
    val where = street.ifEmpty { task?.recipientName.orEmpty() }
    val stopNo = task?.stopOrder?.takeIf { it > 0 }
    val title = when {
        task == null -> "Loading…"
        stopNo != null && where.isNotEmpty() -> "Stop $stopNo · $where"
        stopNo != null -> "Stop $stopNo"
        else -> where
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(c.ground)
    ) {
        MoveScreenHeader(label = "Navigating", title = title, onBack = onBack)

        BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
            // A weighted map takes what is left, which on a 360×640 phone (or at a
            // large font scale) is a ~40 dp sliver. Below this height the card, a
            // fixed-height map and the tiles scroll instead.
            val compact = maxHeight < CompactNavHeight
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .then(if (compact) Modifier.verticalScroll(rememberScrollState()) else Modifier)
                    .padding(horizontal = 16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                val hasTurn = state.nextInstruction.isNotEmpty()
                TurnCard(
                    title = if (hasTurn) state.nextInstruction else task?.address.orEmpty().ifEmpty { "Finding your destination" },
                    meta = when {
                        hasTurn -> "In ${formatMeters(state.distanceToNextM)}"
                        route != null -> "${formatKm(route.distanceMeters)} km to go"
                        else -> "Finding the route…"
                    },
                )

                val mapShape = RoundedCornerShape(22.dp)
                Box(
                    modifier = Modifier
                        .then(if (compact) Modifier.height(MapMinHeight) else Modifier.weight(1f))
                        .fillMaxWidth()
                        .clip(mapShape)
                        .border(1.dp, c.hairline, mapShape)
                ) {
                    MapboxMapView(
                        modifier = Modifier.fillMaxSize(),
                        driverLat = state.currentLat,
                        driverLng = state.currentLng,
                        driverBearing = state.currentBearing,
                        polylineEncoded = route?.polylineEncoded,
                        stopLat = task?.lat ?: 0.0,
                        stopLng = task?.lng ?: 0.0
                    )
                }

                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    MoveStatTile(
                        label = "ETA",
                        value = route?.let { formatClock(it.etaTimestamp) } ?: "—",
                        modifier = Modifier.weight(1f),
                    )
                    MoveStatTile(
                        label = "Distance",
                        value = route?.let { formatKm(it.distanceMeters) } ?: "—",
                        meta = route?.let { "km" },
                        modifier = Modifier.weight(1f),
                    )
                    MoveStatTile(
                        label = "Drive",
                        value = route?.let { (it.durationSeconds / 60).coerceAtLeast(1).toString() } ?: "—",
                        meta = route?.let { "min" },
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }

        MoveBigButton(
            label = "I'VE ARRIVED",
            onClick = onArrived,
            height = 64.dp,
            modifier = Modifier
                .navigationBarsPadding()
                .padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 12.dp),
        )
    }
}

@Composable
private fun TurnCard(title: String, meta: String) {
    val c = LocalMoveColors.current
    val shape = RoundedCornerShape(20.dp)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(c.accentPanel)
            .border(1.dp, c.accentBorder, shape)
            .padding(16.dp),
        horizontalArrangement = Arrangement.spacedBy(14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(Icons.Filled.Navigation, contentDescription = null, tint = c.accent, modifier = Modifier.size(34.dp))
        Column(Modifier.weight(1f)) {
            Text(
                title,
                color = c.ink,
                fontFamily = Condensed,
                fontWeight = FontWeight.Bold,
                fontSize = 28.sp,
                lineHeight = 30.sp,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Text(meta, color = c.muted, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

private fun formatMeters(m: Int): String =
    if (m >= 1000) "${formatKm(m)} km" else "$m m"

private fun formatKm(meters: Int): String = String.format(Locale.US, "%.1f", meters / 1000.0)

private fun formatClock(timestamp: Long): String =
    SimpleDateFormat("HH:mm", Locale.getDefault()).format(Date(timestamp))
