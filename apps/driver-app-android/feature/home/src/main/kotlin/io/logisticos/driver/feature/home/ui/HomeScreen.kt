package io.logisticos.driver.feature.home.ui

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.hilt.navigation.compose.hiltViewModel
import io.logisticos.driver.feature.home.presentation.DECLINE_BAN_LIMIT
import io.logisticos.driver.feature.home.presentation.HomeViewModel
import io.logisticos.driver.feature.home.presentation.SyncItemStatus
import io.logisticos.driver.feature.home.presentation.SyncItemUiModel

private val Canvas = Color(0xFF050810)
private val Cyan = Color(0xFF00E5FF)
private val Purple = Color(0xFFA855F7)
private val Amber = Color(0xFFFFAB00)
private val Green = Color(0xFF00FF88)
private val Glass = Color(0x0AFFFFFF)
private val Border = Color(0x14FFFFFF)

@Composable
fun HomeScreen(
    onNavigateToRoute: () -> Unit,
    onNavigateToTask: (taskId: String) -> Unit = {},
    onNavigateToCompliance: () -> Unit,
    onNavigateToBoxMeasure: () -> Unit = {},
    onNavigateToHub: () -> Unit = {},
    onNavigateToHubScan: (hubId: String) -> Unit = {},
    viewModel: HomeViewModel = hiltViewModel()
) {
    val state by viewModel.uiState.collectAsState()

    // Permissions checklist on Home entry:
    //   ACCESS_FINE / COARSE_LOCATION — dispatch proximity scoring + GPS
    //     heartbeat. Without a runtime grant, FusedLocationProvider throws
    //     SecurityException and pushFreshLocation silently no-ops, leaving
    //     driver_locations empty and the driver un-discoverable by dispatch.
    //   POST_NOTIFICATIONS (API 33+) — FCM pushes for new task assignments
    //     fail silently without it. Driver wouldn't know about new dispatches
    //     until they manually pull-to-refresh.
    //   ACCESS_BACKGROUND_LOCATION — must be requested SEPARATELY after
    //     foreground is granted (Android 10+ rule). Skipped here in the
    //     initial bundle; requested at end of LaunchedEffect once foreground
    //     is confirmed.
    val context = LocalContext.current
    val permissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestMultiplePermissions()
    ) { grants ->
        val fineGranted = grants[Manifest.permission.ACCESS_FINE_LOCATION] == true
        val coarseGranted = grants[Manifest.permission.ACCESS_COARSE_LOCATION] == true
        if (fineGranted || coarseGranted) {
            viewModel.onLocationPermissionGranted()
        } else if (grants.containsKey(Manifest.permission.ACCESS_FINE_LOCATION)
                || grants.containsKey(Manifest.permission.ACCESS_COARSE_LOCATION)) {
            // Driver was prompted for location specifically and said no —
            // surface a rationale card. (Skip when only POST_NOTIFICATIONS
            // was requested.)
            viewModel.onLocationPermissionDenied()
        }
        // POST_NOTIFICATIONS not actionable from the VM yet; the FCM token
        // pipeline (DriverMessagingService) handles delivery once granted.
    }
    val backgroundLocationLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { _ /* granted */ ->
        // Background grant is best-effort. If denied, GPS pings stop when
        // the screen locks; foreground heartbeat still works. No retry —
        // the OS auto-denies subsequent prompts after one rejection.
    }
    LaunchedEffect(Unit) {
        val fine = ContextCompat.checkSelfPermission(
            context, Manifest.permission.ACCESS_FINE_LOCATION
        ) == PackageManager.PERMISSION_GRANTED
        val coarse = ContextCompat.checkSelfPermission(
            context, Manifest.permission.ACCESS_COARSE_LOCATION
        ) == PackageManager.PERMISSION_GRANTED

        // Build the initial bundle: foreground location always, +
        // POST_NOTIFICATIONS on API 33+.
        val needed = mutableListOf<String>()
        if (!fine && !coarse) {
            needed += Manifest.permission.ACCESS_FINE_LOCATION
            needed += Manifest.permission.ACCESS_COARSE_LOCATION
        }
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.TIRAMISU) {
            val notif = ContextCompat.checkSelfPermission(
                context, Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
            if (!notif) needed += Manifest.permission.POST_NOTIFICATIONS
        }

        if (needed.isNotEmpty()) {
            permissionLauncher.launch(needed.toTypedArray())
        } else {
            viewModel.onLocationPermissionGranted()
        }

        // Background-location escalation, after foreground is granted.
        // Android 10+ rule: cannot bundle background with foreground in one
        // dialog — must be a follow-up request, and the OS shows a separate
        // settings-style screen rather than a popup.
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.Q) {
            val foregroundOk = ContextCompat.checkSelfPermission(
                context, Manifest.permission.ACCESS_FINE_LOCATION
            ) == PackageManager.PERMISSION_GRANTED
            val backgroundOk = ContextCompat.checkSelfPermission(
                context, Manifest.permission.ACCESS_BACKGROUND_LOCATION
            ) == PackageManager.PERMISSION_GRANTED
            if (foregroundOk && !backgroundOk) {
                backgroundLocationLauncher.launch(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
            }
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Canvas)
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        // ── Online / Offline toggle ───────────────────────────────────────────
        val statusColor = if (state.isOnline) Green else Color.White.copy(alpha = 0.4f)
        val statusLabel = if (state.isOnline) "ONLINE" else "OFFLINE"
        Card(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(16.dp),
            colors = CardDefaults.cardColors(
                containerColor = if (state.isOnline) Green.copy(alpha = 0.10f) else Glass
            ),
            border = androidx.compose.foundation.BorderStroke(
                1.dp,
                if (state.isOnline) Green.copy(alpha = 0.5f) else Border
            )
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 16.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column {
                    Text(
                        text = statusLabel,
                        color = statusColor,
                        fontSize = 18.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 2.sp
                    )
                    Text(
                        text = if (state.isOnline) "Accepting jobs" else "Not accepting jobs",
                        color = Color.White.copy(alpha = 0.5f),
                        fontSize = 12.sp
                    )
                }
                if (state.isTogglingStatus) {
                    CircularProgressIndicator(
                        color = if (state.isOnline) Green else Cyan,
                        modifier = Modifier.size(28.dp),
                        strokeWidth = 2.dp
                    )
                } else {
                    Switch(
                        checked = state.isOnline,
                        onCheckedChange = { viewModel.toggleOnlineStatus() },
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = Canvas,
                            checkedTrackColor = Green,
                            uncheckedThumbColor = Color.White.copy(alpha = 0.6f),
                            uncheckedTrackColor = Color.White.copy(alpha = 0.15f)
                        )
                    )
                }
            }
        }

        // \u2500\u2500 Hub Mode quick-access \u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500
        // Placed above all conditional banners so it is always visible above the
        // fold regardless of how many warning cards are showing below.
        if (state.isHubScanner) {
            Button(
                onClick = { onNavigateToHubScan(state.hubId) },
                modifier = Modifier
                    .fillMaxWidth()
                    .height(52.dp),
                shape  = RoundedCornerShape(14.dp),
                colors = ButtonDefaults.buttonColors(
                    containerColor = Cyan.copy(alpha = 0.15f),
                    contentColor   = Cyan,
                ),
            ) {
                Text("\ud83c\udfed  Hub Mode", fontWeight = FontWeight.Bold, fontSize = 15.sp)
            }
        }

        // Compliance warning \u2014 surfaces when the driver's documents are missing,
        // rejected, or the profile has been suspended. Blocked drivers won't
        // receive dispatch assignments until compliance is resolved.
        val complianceStatus = state.complianceStatus
        if (complianceStatus == "pending_submission" || complianceStatus == "rejected" || complianceStatus == "suspended") {
            val isBlocked = complianceStatus == "rejected" || complianceStatus == "suspended"
            val bannerColor = if (isBlocked) Color(0xFFFF3B5C) else Amber
            val bannerTitle = when (complianceStatus) {
                "rejected"   -> "Documents rejected \u2014 action required"
                "suspended"  -> "Account suspended \u2014 contact support"
                else         -> "Documents required before receiving jobs"
            }
            val bannerBody = when (complianceStatus) {
                "rejected"  -> "One or more documents were rejected. Re-upload via Profile \u2192 Verification."
                "suspended" -> "Your compliance profile has been suspended. Contact your fleet manager."
                else        -> "Submit your required documents via Profile \u2192 Verification Documents."
            }
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = bannerColor.copy(alpha = 0.12f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, bannerColor.copy(alpha = 0.40f))
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(bannerTitle, color = bannerColor, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                    Text(bannerBody, color = Color.White.copy(alpha = 0.6f), fontSize = 12.sp)
                    if (complianceStatus != "suspended") {
                        TextButton(
                            onClick = onNavigateToCompliance,
                            contentPadding = androidx.compose.foundation.layout.PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                        ) {
                            Text("Go to Verification", color = bannerColor, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                        }
                    }
                }
            }
        }

        // GPS unavailable \u2014 driver is online but no location fix was acquired.
        // Dispatch's proximity query cannot find the driver until driver_locations
        // has at least one recent row. Show a warning so the driver knows to move
        // to an open area. The banner auto-dismisses when the next fix is pushed.
        if (state.gpsUnavailable && state.isOnline) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = Amber.copy(alpha = 0.15f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, Amber.copy(alpha = 0.4f))
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("\ud83d\udccd", fontSize = 18.sp)
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            "GPS signal not found",
                            color = Amber,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold
                        )
                        Text(
                            "Dispatch can't see your location. Move to an open area \u2014 " +
                                "this banner disappears once a GPS fix is acquired.",
                            color = Color.White.copy(alpha = 0.55f),
                            fontSize = 11.sp
                        )
                    }
                }
            }
        }

        // Pending sync items \u2014 interactive expandable card so the driver can
        // see exactly what's queued and retry failed items manually.
        val syncItems    = state.syncItems
        val syncExpanded = state.syncExpanded
        val syncDone     = state.syncJustCompleted
        if (syncItems.isNotEmpty() || syncDone) {
            val hasFailures  = syncItems.any { it.status == SyncItemStatus.FAILED }
            val cardBg       = if (syncDone) Green.copy(alpha = 0.10f) else Cyan.copy(alpha = 0.10f)
            val cardBorder   = if (syncDone) Green.copy(alpha = 0.35f) else Cyan.copy(alpha = 0.35f)
            val accentColor  = if (syncDone) Green else Cyan

            Card(
                modifier = Modifier.fillMaxWidth(),
                onClick = { if (syncItems.isNotEmpty()) viewModel.toggleSyncExpanded() },
                colors = CardDefaults.cardColors(containerColor = cardBg),
                border = androidx.compose.foundation.BorderStroke(1.dp, cardBorder)
            ) {
                Column(modifier = Modifier.padding(12.dp)) {
                    // \u2500\u2500 Header row: [icon] [title]  [Retry?] [chevron] \u2500\u2500\u2500\u2500\u2500\u2500\u2500
                    // Title + controls always on ONE line \u2014 subtitle is a
                    // separate row below so it can wrap freely without pushing
                    // the controls off-screen.
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        // Left: status icon + count label
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            if (syncDone) {
                                Icon(
                                    Icons.Default.CheckCircle,
                                    contentDescription = null,
                                    tint = Green,
                                    modifier = Modifier.size(14.dp)
                                )
                            } else {
                                CircularProgressIndicator(
                                    color = if (hasFailures) Color(0xFFFF3B5C) else Cyan,
                                    modifier = Modifier.size(14.dp),
                                    strokeWidth = 1.5.dp,
                                )
                            }
                            Text(
                                text = when {
                                    syncDone            -> "All synced!"
                                    syncItems.size == 1 -> "1 item syncing"
                                    else                -> "${syncItems.size} items syncing"
                                },
                                color = when {
                                    syncDone     -> Green
                                    hasFailures  -> Color(0xFFFF3B5C)
                                    else         -> Cyan
                                },
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                        }
                        // Right: Retry button (failures only) + chevron
                        if (syncItems.isNotEmpty()) {
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(0.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                if (hasFailures) {
                                    TextButton(
                                        onClick = { viewModel.retrySyncNow() },
                                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                                    ) {
                                        Icon(
                                            Icons.Default.Refresh,
                                            contentDescription = "Retry now",
                                            tint = Cyan,
                                            modifier = Modifier.size(13.dp)
                                        )
                                        Spacer(Modifier.width(3.dp))
                                        Text("Retry", color = Cyan, fontSize = 11.sp)
                                    }
                                }
                                Icon(
                                    imageVector = if (syncExpanded) Icons.Default.ExpandLess
                                                  else Icons.Default.ExpandMore,
                                    contentDescription = if (syncExpanded) "Collapse" else "Expand",
                                    tint = Color.White.copy(alpha = 0.4f),
                                    modifier = Modifier.size(18.dp)
                                )
                            }
                        }
                    }
                    // \u2500\u2500 Subtitle row (separate so it never displaces controls) \u2500
                    if (!syncDone) {
                        Text(
                            text = if (hasFailures) "Server unreachable \u2014 tap to expand, Retry to force sync"
                                   else "Will sync automatically when online",
                            color = Color.White.copy(alpha = 0.45f),
                            fontSize = 11.sp,
                            modifier = Modifier.padding(start = 22.dp, top = 2.dp)
                        )
                    }

                    // \u2500\u2500 Per-item detail rows (shown when expanded) \u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500
                    AnimatedVisibility(visible = syncExpanded && syncItems.isNotEmpty()) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(top = 10.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            syncItems.forEach { item ->
                                val itemColor = when (item.status) {
                                    SyncItemStatus.SYNCING  -> Cyan
                                    SyncItemStatus.RETRYING -> Amber
                                    SyncItemStatus.FAILED   -> Color(0xFFFF3B5C)
                                }
                                val statusText = when (item.status) {
                                    SyncItemStatus.SYNCING  -> "Syncing"
                                    SyncItemStatus.RETRYING -> "Retry ${item.retryCount}\u00d7"
                                    SyncItemStatus.FAILED   -> "Failed \u00b7 ${item.retryCount} tries"
                                }
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .background(Color.White.copy(alpha = 0.04f), RoundedCornerShape(8.dp))
                                        .padding(horizontal = 10.dp, vertical = 8.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text(
                                        item.label,
                                        color = Color.White.copy(alpha = 0.80f),
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Medium,
                                        modifier = Modifier.weight(1f)
                                    )
                                    Column(horizontalAlignment = Alignment.End) {
                                        Text(
                                            statusText,
                                            color = itemColor,
                                            fontSize = 11.sp,
                                            fontWeight = FontWeight.Medium
                                        )
                                        // Surface the last error message so ops/driver
                                        // can tell "401 Unauthorized" from "timeout" etc.
                                        if (item.status == SyncItemStatus.FAILED && !item.lastError.isNullOrBlank()) {
                                            Text(
                                                text = item.lastError
                                                    .removePrefix("HTTP ")
                                                    .take(36)
                                                    .let { if (item.lastError.length > 36) "$it\u2026" else it },
                                                color = Color(0xFFFF3B5C).copy(alpha = 0.55f),
                                                fontSize = 9.sp,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Location permission denied \u2014 link to OS settings; the OS won't show
        // an in-app prompt again after one rejection on Android 11+.
        if (state.locationDenied) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = Color(0xFFFF3B5C).copy(alpha = 0.12f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFFFF3B5C).copy(alpha = 0.40f))
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        "Location access required",
                        color = Color(0xFFFF3B5C),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        "Dispatch can't see you without location. " +
                            "Open Settings to grant access \u2014 without it you won't receive new tasks.",
                        color = Color.White.copy(alpha = 0.6f), fontSize = 12.sp
                    )
                    TextButton(
                        onClick = {
                            val intent = android.content.Intent(
                                android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                                android.net.Uri.fromParts("package", context.packageName, null),
                            )
                            context.startActivity(intent)
                        },
                        contentPadding = androidx.compose.foundation.layout.PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        Text("Open Settings", color = Color(0xFFFF3B5C), fontSize = 12.sp, fontWeight = FontWeight.Medium)
                    }
                }
            }
        }

        if (state.isOfflineMode) {
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = Amber.copy(alpha = 0.15f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, Amber.copy(alpha = 0.4f))
            ) {
                Row(
                    modifier = Modifier.padding(12.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("\u26a0", fontSize = 16.sp)
                    Text(
                        "Offline Mode Active — reconnect to sync",
                        color = Amber, fontSize = 13.sp, fontWeight = FontWeight.Medium
                    )
                }
            }
        }

        state.reservedMoveDate?.let { day ->
            Card(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable(onClickLabel = "Dismiss") { viewModel.dismissReservation() },
                colors = CardDefaults.cardColors(containerColor = Color(0xFF00E5FF).copy(alpha = 0.10f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF00E5FF).copy(alpha = 0.4f))
            ) {
                Column(Modifier.padding(12.dp)) {
                    Text("Home move reserved", color = Color(0xFF00E5FF), fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                    Text(
                        io.logisticos.driver.feature.home.presentation.reservationLine(day, state.reservedRole),
                        color = Color.White.copy(alpha = 0.7f), fontSize = 12.sp,
                    )
                }
            }
        }

        state.error?.let { err ->
            Card(
                modifier = Modifier.fillMaxWidth(),
                colors = CardDefaults.cardColors(containerColor = Color(0xFFFF3B5C).copy(alpha = 0.12f)),
                border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFFFF3B5C).copy(alpha = 0.4f))
            ) {
                Text(
                    text = err,
                    color = Color(0xFFFF3B5C),
                    fontSize = 12.sp,
                    modifier = Modifier.padding(12.dp)
                )
            }
        }

        // ── Incoming task offer — Accept / Decline ───────────────────────────
        // Mirrors the FCM-driven AssignmentScreen flow so the offer is still
        // actionable from Home after the full-screen card was dismissed or the
        // app restarted. Gig (part-time) drivers see the payout; full-time
        // drivers never see a price.
        state.pendingOffer?.let { offer ->
            if (offer.isGrabOffer) {
                // Contended broadcast offer — first atomic claim wins.
                GrabOfferCard(
                    offer       = offer,
                    driverLat   = state.lastLat,
                    driverLng   = state.lastLng,
                    secondsLeft = state.offerSecondsLeft,
                    taken       = state.offerTaken,
                    isActing    = state.isActingOnOffer,
                    onGrab      = { viewModel.claimOffer() },
                    onPass      = { viewModel.passOffer() },
                )
            } else {
                TaskOfferCard(
                    offer          = offer,
                    gigPayoutCents = state.gigRateCents,
                    driverLat      = state.lastLat,
                    driverLng      = state.lastLng,
                    isActing       = state.isActingOnOffer,
                    onAccept       = { viewModel.acceptOffer() },
                    onDecline      = { reason -> viewModel.declineOffer(reason) },
                )
            }
        }

        // ── Driver performance: rating + gig acceptance rate ────────────────
        PerformanceStrip(
            ratingAvg     = state.ratingAvg,
            ratingCount   = state.ratingCount,
            declineCount  = state.declineCount,
            banLimit      = DECLINE_BAN_LIMIT,
            isGigWorker   = state.isGigWorker,
            offersSeen    = state.offersSeen,
            offersClaimed = state.offersClaimed,
        )

        // ── Active task cards ────────────────────────────────────────────────
        if (state.tasks.isNotEmpty()) {
            Text(
                text = "MY TASKS",
                color = Color.White.copy(alpha = 0.5f),
                fontSize = 11.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = 2.sp,
            )
            state.tasks.forEach { task ->
                TaskCard(
                    task      = task,
                    driverLat = state.lastLat,
                    driverLng = state.lastLng,
                    onClick   = { onNavigateToTask(task.taskId) },
                )
            }
        }

        val shift = state.shift
        Card(
            modifier = Modifier.fillMaxWidth(),
            colors = CardDefaults.cardColors(containerColor = Glass),
            border = androidx.compose.foundation.BorderStroke(1.dp, Border)
        ) {
            Column(modifier = Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text("Today's Shift", color = Color.White.copy(alpha = 0.6f), fontSize = 13.sp)
                    IconButton(
                        onClick = { viewModel.syncShift() },
                        modifier = Modifier.size(28.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Default.Refresh,
                            contentDescription = "Refresh",
                            tint = Cyan.copy(alpha = 0.7f),
                            modifier = Modifier.size(18.dp)
                        )
                    }
                }
                if (shift != null) {
                    Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                        StatItem(label = "Total", value = shift.totalStops.toString(), color = Color.White)
                        StatItem(label = "Done", value = shift.completedStops.toString(), color = Green)
                        StatItem(label = "Failed", value = shift.failedStops.toString(), color = Color(0xFFFF3B5C))
                        StatItem(label = "COD", value = "\u20b1${shift.totalCodCollected.toInt()}", color = Cyan)
                    }
                } else if (state.isLoading) {
                    CircularProgressIndicator(color = Cyan, modifier = Modifier.size(24.dp))
                } else {
                    Text("No active shift", color = Color.White.copy(alpha = 0.4f), fontSize = 14.sp)
                }
            }
        }

        Button(
            onClick = onNavigateToRoute,
            enabled = shift != null,
            modifier = Modifier
                .fillMaxWidth()
                .height(52.dp),
            colors = ButtonDefaults.buttonColors(containerColor = Cyan)
        ) {
            Text("View Route", color = Canvas, fontWeight = FontWeight.Bold, fontSize = 16.sp)
        }

        // ── Quick-access: Balikbayan box quote ───────────────────────────────
        // Drivers frequently quote walk-in customers on the spot; this shortcut
        // jumps directly into the AR-measure + quote flow without needing a task.
        OutlinedButton(
            onClick = onNavigateToBoxMeasure,
            modifier = Modifier
                .fillMaxWidth()
                .height(48.dp),
            shape = RoundedCornerShape(12.dp),
            border = androidx.compose.foundation.BorderStroke(1.dp, Purple.copy(alpha = 0.5f)),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = Purple)
        ) {
            Text("📦  Measure & Quote Box", fontWeight = FontWeight.Medium, fontSize = 15.sp)
        }

        // ── Quick-access: Hub operations ─────────────────────────────────────
        // Surfaces the driver's pending HUB_DROP and RETURN tasks in one tap so
        // they don't have to scroll the full route looking for hub stops when
        // they pull up to the dock.
        OutlinedButton(
            onClick = onNavigateToHub,
            modifier = Modifier
                .fillMaxWidth()
                .height(48.dp),
            shape = RoundedCornerShape(12.dp),
            border = androidx.compose.foundation.BorderStroke(1.dp, Amber.copy(alpha = 0.5f)),
            colors = ButtonDefaults.outlinedButtonColors(contentColor = Amber)
        ) {
            Text("🏢  Hub Operations", fontWeight = FontWeight.Medium, fontSize = 15.sp)
        }
    }

    // End-of-shift summary — fires once on the online → offline toggle.
    if (state.showShiftSummary && state.shift != null) {
        val s = state.shift!!
        AlertDialog(
            onDismissRequest = { viewModel.dismissShiftSummary() },
            confirmButton = {
                TextButton(onClick = { viewModel.dismissShiftSummary() }) {
                    Text("Done", color = Cyan, fontWeight = FontWeight.SemiBold)
                }
            },
            containerColor = Color(0xFF0A0E1A),
            title = {
                Text("Shift summary", color = Color.White, fontWeight = FontWeight.Bold, fontSize = 18.sp)
            },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                        StatItem(label = "Total",  value = s.totalStops.toString(),     color = Color.White)
                        StatItem(label = "Done",   value = s.completedStops.toString(), color = Green)
                        StatItem(label = "Failed", value = s.failedStops.toString(),    color = Color(0xFFFF3B5C))
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                        StatItem(label = "COD", value = io.logisticos.driver.core.common.formatMoney(Math.round(s.totalCodCollected * 100), io.logisticos.driver.core.designsystem.LocalJobCurrency.current, trimWhole = true), color = Cyan)
                        val rate = if (s.totalStops > 0)
                            (s.completedStops * 100 / s.totalStops) else 0
                        StatItem(label = "Success rate", value = "${rate}%", color = Green)
                    }
                    Text(
                        "You're now offline. Toggle Online when you're ready to receive new tasks.",
                        color = Color.White.copy(alpha = 0.5f), fontSize = 12.sp,
                    )
                }
            },
        )
    }
}

@Composable
private fun StatItem(label: String, value: String, color: Color) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        Text(value, color = color, fontSize = 22.sp, fontWeight = FontWeight.Bold)
        Text(label, color = Color.White.copy(alpha = 0.5f), fontSize = 11.sp)
    }
}
