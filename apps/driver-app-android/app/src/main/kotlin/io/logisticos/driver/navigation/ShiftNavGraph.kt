package io.logisticos.driver.navigation

import android.app.Activity
import android.content.Intent
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Scaffold
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.hilt.navigation.compose.hiltViewModel
import androidx.navigation.NavGraphBuilder
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navigation
import io.logisticos.driver.core.common.PendingAssignmentBus
import io.logisticos.driver.core.database.entity.TaskType
import androidx.navigation.NavType
import androidx.navigation.navArgument
import io.logisticos.driver.feature.assignment.ui.AssignmentScreen
import io.logisticos.driver.feature.boxmeasure.presentation.BoxMeasureMode
import io.logisticos.driver.feature.boxmeasure.ui.BookShipmentScreen
import io.logisticos.driver.feature.boxmeasure.ui.BoxMeasureScreen
import io.logisticos.driver.feature.delivery.ui.ArrivalScreen
import io.logisticos.driver.feature.delivery.ui.ChatScreen
import io.logisticos.driver.feature.delivery.ui.LeaveScreen
import io.logisticos.driver.feature.home.ui.HomeScreen
import io.logisticos.driver.feature.home.ui.HubScreen
import io.logisticos.driver.feature.navigation.ui.NavigationScreen
import io.logisticos.driver.feature.notifications.presentation.NotificationsViewModel
import io.logisticos.driver.feature.notifications.ui.NotificationsScreen
import io.logisticos.driver.feature.pickup.presentation.BoxAuditDims
import io.logisticos.driver.feature.pickup.ui.PickupScreen
import io.logisticos.driver.feature.pod.ui.PodScreen
import io.logisticos.driver.feature.profile.presentation.ProfileViewModel
import io.logisticos.driver.feature.profile.ui.AvailabilityScreen
import io.logisticos.driver.feature.profile.ui.ComplianceScreen
import io.logisticos.driver.feature.profile.ui.EarningsScreen
import io.logisticos.driver.feature.profile.ui.HomeMovesScreen
import io.logisticos.driver.feature.profile.ui.ProfileScreen
import io.logisticos.driver.feature.profile.ui.SurveyScreen
import io.logisticos.driver.feature.route.presentation.RouteViewModel
import io.logisticos.driver.feature.route.ui.RouteScreen
import io.logisticos.driver.core.location.LocationForegroundService
import io.logisticos.driver.feature.hub.domain.HubScanType
import io.logisticos.driver.feature.hub.ui.HubScanScreen
import io.logisticos.driver.feature.scanner.ui.ScannerScreen
import io.logisticos.driver.BuildConfig
import io.logisticos.driver.move.LoadsBoardScreen
import io.logisticos.driver.move.MoveBottomBar
import io.logisticos.driver.core.designsystem.LocalMoveColors
import io.logisticos.driver.core.designsystem.LocalSunMode

// ── Route constants ───────────────────────────────────────────────────────────
private const val HOME_ROUTE             = "home"
private const val HUB_ROUTE              = "hub"
private const val ROUTE_ROUTE            = "route"
private const val SCAN_ROUTE             = "scan"
private const val NOTIFICATIONS_ROUTE    = "notifications"
private const val PROFILE_ROUTE          = "profile"
private const val COMPLIANCE_ROUTE       = "compliance"
private const val EARNINGS_ROUTE         = "earnings"
/** Move build: where a closed stop lands (the design's wallet, with a way back to the board). */
private const val WALLET_CLOSED_ROUTE    = "wallet_closed"
// Whole-home moves — the lead's reservations, the survey, working days.
private const val HOME_MOVES_ROUTE       = "home_moves"
private const val HOME_SURVEY_ROUTE      = "home_survey/{shipmentId}"
private const val AVAILABILITY_ROUTE     = "availability"
private const val NAVIGATE_TO_STOP_ROUTE = "navigate/{taskId}"
private const val ARRIVAL_ROUTE          = "arrival/{taskId}"
/** Drop or release — the server decides which. */
private const val LEAVE_ROUTE            = "leave/{taskId}"
/** The customer thread for one job. Name and phone ride along so the header
  * reads right before the first message arrives. */
private const val CHAT_ROUTE             = "chat/{shipmentId}?name={name}&phone={phone}"
private const val PICKUP_ROUTE           = "pickup/{taskId}"
/** Assignment screen uses saved state (pendingPayload) rather than nav args. */
private const val ASSIGNMENT_ROUTE       = "assignment"
// isCod and codAmount forwarded as string args to avoid ViewModel duplication
private const val POD_ROUTE =
    "pod/{taskId}/{requiresPhoto}/{requiresSignature}/{requiresOtp}/{isCod}/{codAmount}"
// Box measure: mode=verify|quote; declared dims are optional query params
private const val BOX_MEASURE_ROUTE =
    "box_measure/{mode}?sizeId={sizeId}&declL={declL}&declW={declW}&declH={declH}"
// Book-shipment: all params are passed as URL-encoded query strings so the
// BookShipmentScreen can display a pre-filled form without ViewModel coupling.
private const val BOOK_SHIPMENT_ROUTE =
    "book_shipment?sizeId={sizeId}&mode={mode}&origin={origin}&l={l}&w={w}&h={h}&total={total}&currency={currency}"

/**
 * Hub Mode scan: optional hubId + scanType args.
 * Deep-linkable from HomeScreen "Hub Mode" button or HUB_INBOUND task nav.
 */
private const val HUB_SCAN_ROUTE = "hub_scan?hubId={hubId}&scanType={scanType}"

/**
 * Top-level shift scaffold: owns the BottomNavBar and an inner NavHost.
 * Also observes [PendingAssignmentBus] — when a `task_assigned` FCM arrives,
 * navigates to [AssignmentScreen] immediately regardless of current tab.
 */
@Composable
fun ShiftScaffold(rootNavController: NavHostController) {
    val shiftNavController = rememberNavController()

    val notifVm: NotificationsViewModel = hiltViewModel()
    val unreadCount by notifVm.unreadCount.collectAsState()

    // ── FCM deeplink: task_assigned → AssignmentScreen ───────────────────────
    // Collect from PendingAssignmentBus.pending (StateFlow<AssignmentPayload?>).
    // StateFlow replays its current value on collection, so a cold-start FCM tap is
    // never lost. Navigating to AssignmentScreen only when payload transitions to
    // non-null prevents re-navigation on recomposition when payload is already null.
    val pendingPayload by PendingAssignmentBus.pending.collectAsState()

    LaunchedEffect(pendingPayload) {
        // Broadcast gig offers (isGrabOffer) stay on the Home grab card — no
        // assignment exists until a claim wins, so AssignmentScreen's
        // accept/reject calls would have nothing to act on.
        if (pendingPayload != null && pendingPayload?.isGrabOffer != true) {
            shiftNavController.navigate(ASSIGNMENT_ROUTE) {
                // Don't stack multiple assignment screens if the driver is slow to respond.
                launchSingleTop = true
            }
        }
    }

    // Sun mode (Move build) is held by AppNavGraph and read from the theme.
    val sunMode = LocalSunMode.current
    val moveColors = LocalMoveColors.current

    val jobCurrency = hiltViewModel<JobCurrencyViewModel>().currency

    androidx.compose.runtime.CompositionLocalProvider(
        io.logisticos.driver.core.designsystem.LocalJobCurrency provides jobCurrency,
    ) {
    Scaffold(
        containerColor = if (BuildConfig.MOVE_UI) moveColors.ground else NavCanvas,
        bottomBar = {
            if (BuildConfig.MOVE_UI) {
                MoveBottomBar(navController = shiftNavController)
            } else {
                BottomNavBar(navController = shiftNavController, unreadCount = unreadCount)
            }
        }
    ) { innerPadding ->
        NavHost(
            navController = shiftNavController,
            startDestination = HOME_ROUTE,
            // The scaffold's bottom bar already sits above the system nav bar.
            // Consuming its padding makes the screens' own navigationBarsPadding()
            // zero here, instead of a second, empty nav-bar-high band above the
            // tab bar; outside this scaffold those calls still pad.
            modifier = Modifier
                .padding(innerPadding)
                .consumeWindowInsets(innerPadding)
        ) {

            // ── Bottom tab destinations ───────────────────────────────────
            composable(HOME_ROUTE) {
                if (BuildConfig.MOVE_UI) {
                    LoadsBoardScreen(
                        sun = sunMode.on,
                        onToggleSun = { sunMode.toggle?.invoke() },
                        onNavigateToTask = { taskId ->
                            shiftNavController.navigate(NAVIGATE_TO_STOP_ROUTE.replace("{taskId}", taskId))
                        },
                        onOpenNotifications = { shiftNavController.navigate(NOTIFICATIONS_ROUTE) },
                        onOpenProfile = { shiftNavController.navigate(PROFILE_ROUTE) },
                        // A won claim: "REVIEW THE ROUTE" opens the Route tab.
                        onOpenRoute = { shiftNavController.navigateToMoveTab(ROUTE_ROUTE) },
                    )
                } else {
                    HomeScreen(
                        onNavigateToRoute = { shiftNavController.navigate(ROUTE_ROUTE) },
                        onNavigateToTask  = { taskId ->
                            shiftNavController.navigate(ARRIVAL_ROUTE.replace("{taskId}", taskId))
                        },
                        onNavigateToCompliance = { shiftNavController.navigate(COMPLIANCE_ROUTE) },
                        onNavigateToBoxMeasure = { shiftNavController.navigate("box_measure/quote") },
                        onNavigateToHub = { shiftNavController.navigate(HUB_ROUTE) },
                        onNavigateToHubScan = { hubId -> shiftNavController.navigateToHubScan(hubId = hubId) },
                    )
                }
            }

            composable(HUB_ROUTE) {
                // Tapping a hub task hands off to the same arrival flow used by
                // the route screen; that screen already routes HUB_DROP / RETURN
                // through PickupScreen for the custody-open confirmation.
                HubScreen(
                    onSelectTask = { taskId ->
                        shiftNavController.navigate("navigate/$taskId")
                    },
                    // A bottom tab in the Move build: no back affordance there.
                    onBack = if (BuildConfig.MOVE_UI) null else ({ shiftNavController.popBackStack() }),
                    onOpenHubScan = { shiftNavController.navigateToHubScan() },
                )
            }

            composable(ROUTE_ROUTE) {
                RouteScreen(
                    shiftId = "",
                    onNavigateToStop = { taskId ->
                        shiftNavController.navigate("navigate/$taskId")
                    },
                    onScanManifest = { shiftNavController.navigateToHubScan() },
                )
            }

            composable(SCAN_ROUTE) {
                // RouteViewModel.Factory with shiftId="" reactively resolves the active
                // shift from Room — the AWB list updates in real-time as syncs complete.
                // Previously passing emptyList() made the scanner always show 0/0.
                val routeVm: RouteViewModel = hiltViewModel<RouteViewModel, RouteViewModel.Factory>(
                    creationCallback = { factory -> factory.create("") }
                )
                val routeState by routeVm.uiState.collectAsState()
                ScannerScreen(
                    expectedAwbs = routeState.activeTasks.map { it.awb },
                    onAllScanned = { shiftNavController.popBackStack() }
                )
            }

            composable(NOTIFICATIONS_ROUTE) {
                NotificationsScreen(viewModel = hiltViewModel())
            }

            composable(PROFILE_ROUTE) {
                val vm: ProfileViewModel = hiltViewModel()
                val context = LocalContext.current
                ProfileScreen(
                    onNavigateToCompliance = {
                        shiftNavController.navigate(COMPLIANCE_ROUTE)
                    },
                    onNavigateToEarnings = {
                        shiftNavController.navigate(EARNINGS_ROUTE)
                    },
                    onNavigateToHomeMoves = {
                        shiftNavController.navigate(HOME_MOVES_ROUTE)
                    },
                    onLogout = {
                        // 1. Cancel all in-flight OkHttp calls + clear session tokens.
                        //    This unblocks any TokenAuthenticator.runBlocking threads that
                        //    are waiting on a refresh call, freeing the OkHttp dispatcher
                        //    slots before the login screen's sendOtp call is enqueued.
                        vm.logout()
                        // 2. Stop the location foreground service so it doesn't continue
                        //    publishing GPS fixes (or restart via START_STICKY) while the
                        //    driver is logged out. Clearing the persisted shift id first
                        //    stops a later restart from resuming breadcrumb recording
                        //    against the logged-out driver's shift.
                        LocationForegroundService.clearPersistedShiftId(context)
                        context.stopService(Intent(context, LocationForegroundService::class.java))
                        // 3. Restart the Activity with CLEAR_TASK so the NavController's
                        //    saved back-stack Bundle is discarded. recreate() preserves the
                        //    Bundle (treated as a rotation) and the NavHost would restore to
                        //    shift_scaffold instead of AUTH_GRAPH, leaving all API calls
                        //    unauthenticated and causing infinite spinners.
                        val intent = Intent(context, io.logisticos.driver.MainActivity::class.java).apply {
                            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
                        }
                        context.startActivity(intent)
                        (context as? Activity)?.finish()
                    },
                    viewModel = vm
                )
            }

            // Compliance and the wallet are bottom tabs in the Move build, so
            // they carry no back affordance there.
            composable(COMPLIANCE_ROUTE) {
                ComplianceScreen(onBack = if (BuildConfig.MOVE_UI) null else ({ shiftNavController.popBackStack() }))
            }

            // ── Earnings & COD cash history (Profile → Earnings) ──────────
            composable(EARNINGS_ROUTE) {
                EarningsScreen(onBack = if (BuildConfig.MOVE_UI) null else ({ shiftNavController.popBackStack() }))
            }

            // Move build: the end of a delivery (design: pin → wallet → board).
            composable(WALLET_CLOSED_ROUTE) {
                EarningsScreen(
                    onBack = null,
                    onBackToBoard = { shiftNavController.navigateToMoveTab(HOME_ROUTE) },
                )
            }

            // ── Whole-home moves (Profile → Whole-home moves) ─────────────
            composable(HOME_MOVES_ROUTE) {
                HomeMovesScreen(
                    onBack = { shiftNavController.popBackStack() },
                    onOpenSurvey = { id -> shiftNavController.navigate(HOME_SURVEY_ROUTE.replace("{shipmentId}", id)) },
                    onOpenAvailability = { shiftNavController.navigate(AVAILABILITY_ROUTE) },
                )
            }
            composable(HOME_SURVEY_ROUTE) { backStack ->
                SurveyScreen(
                    shipmentId = backStack.arguments?.getString("shipmentId") ?: "",
                    onBack = { shiftNavController.popBackStack() },
                )
            }
            composable(AVAILABILITY_ROUTE) {
                AvailabilityScreen(onBack = { shiftNavController.popBackStack() })
            }

            // ── Assignment accept/reject ──────────────────────────────────
            composable(ASSIGNMENT_ROUTE) {
                val payload = pendingPayload
                if (payload == null || payload.isGrabOffer) {
                    // Stale nav entry (e.g. back-stack restoration after process death),
                    // or a grab offer that must be acted on from the Home card —
                    // pop back rather than showing an empty/unactionable screen.
                    LaunchedEffect(Unit) { shiftNavController.popBackStack() }
                    return@composable
                }
                AssignmentScreen(
                    payload    = payload,
                    onAccepted = {
                        PendingAssignmentBus.clear()
                        shiftNavController.navigate(ROUTE_ROUTE) {
                            popUpTo(HOME_ROUTE)
                        }
                    },
                    onRejected = {
                        PendingAssignmentBus.clear()
                        shiftNavController.popBackStack()
                    }
                )
            }

            // ── Deep task destinations ────────────────────────────────────

            composable(NAVIGATE_TO_STOP_ROUTE) { backStack ->
                val taskId = backStack.arguments?.getString("taskId") ?: ""
                NavigationScreen(
                    taskId = taskId,
                    onArrived = {
                        shiftNavController.navigate(ARRIVAL_ROUTE.replace("{taskId}", taskId))
                    },
                    onBack = { shiftNavController.popBackStack() }
                )
            }

            composable(ARRIVAL_ROUTE) { backStack ->
                val taskId = backStack.arguments?.getString("taskId") ?: ""
                ArrivalScreen(
                    taskId = taskId,
                    onStartTask = { id, taskType, photo, sig, otp, isCod, codAmount ->
                        when (taskType) {
                            // PICKUP: driver collects from merchant (first-mile).
                            // RETURN / HUB_DROP: driver returns undelivered parcel to hub —
                            // same custody-open flow as pickup (scan AWB, optional photo, confirm).
                            // These must NOT go to PodScreen which expects a customer signature.
                            TaskType.PICKUP, TaskType.RETURN, TaskType.HUB_DROP ->
                                shiftNavController.navigate(PICKUP_ROUTE.replace("{taskId}", id))
                            else -> shiftNavController.navigate(
                                "pod/$id/$photo/$sig/$otp/$isCod/$codAmount"
                            )
                        }
                    },
                    onOpenChat = { shipmentId, name, phone ->
                        shiftNavController.navigate(
                            "chat/$shipmentId?name=${java.net.URLEncoder.encode(name, "UTF-8")}" +
                                "&phone=${java.net.URLEncoder.encode(phone, "UTF-8")}",
                        )
                    },
                    onLeave = { id -> shiftNavController.navigate(LEAVE_ROUTE.replace("{taskId}", id)) },
                    onBack = { shiftNavController.popBackStack() },
                )
            }

            composable(LEAVE_ROUTE) { backStack ->
                LeaveScreen(
                    taskId = backStack.arguments?.getString("taskId") ?: "",
                    // The job is gone from this driver: back to the board, not
                    // to a stop screen for a task they no longer hold.
                    onDone = { shiftNavController.popBackStack(HOME_ROUTE, inclusive = false) },
                    onBack = { shiftNavController.popBackStack() },
                )
            }

            composable(
                route = CHAT_ROUTE,
                arguments = listOf(
                    navArgument("name")  { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("phone") { type = NavType.StringType; nullable = true; defaultValue = null },
                ),
            ) { backStack ->
                ChatScreen(
                    shipmentId   = backStack.arguments?.getString("shipmentId") ?: "",
                    customerName = backStack.arguments?.getString("name").orEmpty(),
                    customerPhone = backStack.arguments?.getString("phone").orEmpty(),
                    onBack = { shiftNavController.popBackStack() },
                )
            }

            composable(PICKUP_ROUTE) { backStack ->
                val taskId = backStack.arguments?.getString("taskId") ?: ""
                // AR dimensioning returned from BoxMeasureScreen (VERIFY) is stashed in
                // this entry's SavedStateHandle; read it reactively for the POP audit panel.
                val dimsRaw = backStack.savedStateHandle
                    .getStateFlow<String?>("verified_dimensioning", null)
                    .collectAsState()
                PickupScreen(
                    taskId = taskId,
                    auditDims = BoxAuditDims.fromEncoded(dimsRaw.value),
                    onCompleted = {
                        if (BuildConfig.MOVE_UI) {
                            // Custody taken: back to the route for the next stop.
                            shiftNavController.navigateToMoveTab(ROUTE_ROUTE)
                        } else {
                            shiftNavController.navigate(HOME_ROUTE) {
                                popUpTo(HOME_ROUTE) { inclusive = true }
                            }
                        }
                    },
                    onBack = { shiftNavController.popBackStack() },
                    onNavigateToBoxMeasure = { sizeId, declL, declW, declH ->
                        val query = listOfNotNull(
                            sizeId?.let { "sizeId=$it" },
                            declL?.let { "declL=$it" },
                            declW?.let { "declW=$it" },
                            declH?.let { "declH=$it" },
                        ).joinToString("&")
                        val route = if (query.isEmpty()) "box_measure/verify" else "box_measure/verify?$query"
                        shiftNavController.navigate(route)
                    },
                )
            }

            // ── Box measurement / quote ────────────────────────────────────
            composable(
                route = BOX_MEASURE_ROUTE,
                arguments = listOf(
                    navArgument("mode") { type = NavType.StringType },
                    navArgument("sizeId") { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("declL")  { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("declW")  { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("declH")  { type = NavType.StringType; nullable = true; defaultValue = null },
                )
            ) { backStack ->
                val args    = backStack.arguments
                val modeStr = args?.getString("mode") ?: "quote"
                val mode    = if (modeStr == "verify") BoxMeasureMode.VERIFY else BoxMeasureMode.QUOTE
                val sizeId  = args?.getString("sizeId")
                val declL   = args?.getString("declL")?.toDoubleOrNull()
                val declW   = args?.getString("declW")?.toDoubleOrNull()
                val declH   = args?.getString("declH")?.toDoubleOrNull()
                BoxMeasureScreen(
                    mode               = mode,
                    declaredSizeId     = sizeId,
                    declaredL          = declL,
                    declaredW          = declW,
                    declaredH          = declH,
                    // Store verified dims in the PickupScreen's back-stack entry so
                    // PickupViewModel.confirmPickup() can include them in the POP payload
                    // (Track-A Balikbayan: verified_box_size, outer_packaging_integrity).
                    // BoxMeasureScreen calls onBack() immediately after this callback —
                    // do NOT also call popBackStack() here or the back stack pops twice.
                    onDimensionsVerified = { dim ->
                        // Encode the full AR dimensioning into the pickup back-stack so
                        // PickupScreen can render the POP audit panel (size / volumetric
                        // weight / quantity / integrity) on return.
                        shiftNavController.previousBackStackEntry?.savedStateHandle?.set(
                            "verified_dimensioning",
                            "${dim.lengthCm}|${dim.widthCm}|${dim.heightCm}|${dim.cbm}|" +
                                "${dim.volumetricWeightKg}|${dim.quantity}|${dim.integrity}",
                        )
                    },
                    // QUOTE mode only: driver taps "Book This Shipment" after getting a price.
                    // Navigate to BookShipmentScreen with all quote data as route params so the
                    // form is pre-filled and the driver just adds customer details to complete.
                    onBookShipment = { bSizeId, bMode, bOrigin, bL, bW, bH, bTotal, bCurrency ->
                        val route = "book_shipment" +
                            "?sizeId=${bSizeId}" +
                            "&mode=${bMode.name}" +
                            "&origin=${java.net.URLEncoder.encode(bOrigin, "UTF-8")}" +
                            "&l=$bL&w=$bW&h=$bH" +
                            "&total=$bTotal" +
                            "&currency=${bCurrency}"
                        shiftNavController.navigate(route)
                    },
                    onBack             = { shiftNavController.popBackStack() },
                )
            }

            // ── Book shipment (from QUOTE mode quote result) ──────────────────
            composable(
                route = BOOK_SHIPMENT_ROUTE,
                arguments = listOf(
                    navArgument("sizeId")   { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("mode")     { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("origin")   { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("l")        { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("w")        { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("h")        { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("total")    { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("currency") { type = NavType.StringType; nullable = true; defaultValue = null },
                )
            ) { backStack ->
                val args = backStack.arguments
                BookShipmentScreen(
                    prefillSizeId    = args?.getString("sizeId") ?: "",
                    prefillFreight   = args?.getString("mode") ?: "SEA",
                    prefillOrigin    = args?.getString("origin")?.let {
                        java.net.URLDecoder.decode(it, "UTF-8") } ?: "",
                    prefillL         = args?.getString("l")?.toDoubleOrNull() ?: 0.0,
                    prefillW         = args?.getString("w")?.toDoubleOrNull() ?: 0.0,
                    prefillH         = args?.getString("h")?.toDoubleOrNull() ?: 0.0,
                    prefillTotal     = args?.getString("total")?.toDoubleOrNull() ?: 0.0,
                    prefillCurrency  = args?.getString("currency") ?: "USD",
                    onBooked         = {
                        shiftNavController.navigate(HOME_ROUTE) {
                            popUpTo(HOME_ROUTE) { inclusive = true }
                        }
                    },
                    onBack           = { shiftNavController.popBackStack() },
                )
            }

            composable(POD_ROUTE) { backStack ->
                val args      = backStack.arguments
                val taskId    = args?.getString("taskId") ?: ""
                val photo     = args?.getString("requiresPhoto") == "true"
                val sig       = args?.getString("requiresSignature") == "true"
                val isCod     = args?.getString("isCod") == "true"
                val codAmount = args?.getString("codAmount")?.toDoubleOrNull() ?: 0.0
                PodScreen(
                    taskId            = taskId,
                    requiresPhoto     = photo,
                    requiresSignature = sig,
                    // Always. pod refuses every POD without the recipient's PIN, and
                    // task rows cached before driver-ops changed still carry false.
                    requiresOtp       = true,
                    isCod             = isCod,
                    codAmount         = codAmount,
                    onCompleted = {
                        if (BuildConfig.MOVE_UI) {
                            // The design closes a stop onto the wallet, then the board.
                            shiftNavController.navigateToMoveTab(WALLET_CLOSED_ROUTE)
                        } else {
                            shiftNavController.navigate(HOME_ROUTE) {
                                popUpTo(HOME_ROUTE) { inclusive = true }
                            }
                        }
                    },
                    onFailed = {
                        shiftNavController.navigate(HOME_ROUTE) {
                            popUpTo(HOME_ROUTE) { inclusive = true }
                        }
                    },
                    onBack = { shiftNavController.popBackStack() },
                )
            }

            // ── Hub Mode ──────────────────────────────────────────────────
            composable(
                route = HUB_SCAN_ROUTE,
                arguments = listOf(
                    navArgument("hubId")    { type = NavType.StringType; nullable = true; defaultValue = null },
                    navArgument("scanType") { type = NavType.StringType; nullable = true; defaultValue = null },
                ),
            ) { backStack ->
                val hubId    = backStack.arguments?.getString("hubId") ?: ""
                val typeStr  = backStack.arguments?.getString("scanType") ?: ""
                val scanType = HubScanType.entries.firstOrNull { it.name == typeStr }
                    ?: HubScanType.INBOUND_RECEIVE
                HubScanScreen(
                    initialHubId    = hubId,
                    initialScanType = scanType,
                    onBack          = { shiftNavController.popBackStack() },
                )
            }
        }
    }
    }
}

/**
 * Move build: go to a top-level destination the way the bottom bar does —
 * clear the job's screens (stop, proof) off the stack so back from there does
 * not return to a closed stop.
 */
private fun androidx.navigation.NavController.navigateToMoveTab(route: String) {
    navigate(route) {
        popUpTo(graph.startDestinationId) { inclusive = false }
        launchSingleTop = true
    }
}

/** Navigate to the Hub Mode scan screen. Convenience extension on [NavHostController]. */
fun androidx.navigation.NavController.navigateToHubScan(
    hubId:    String = "",
    scanType: HubScanType = HubScanType.INBOUND_RECEIVE,
) {
    navigate("hub_scan?hubId=${hubId}&scanType=${scanType.name}")
}

/**
 * Extension on NavGraphBuilder — registers the shift nav graph as a nested destination.
 * Called from AppNavGraph.
 */
fun NavGraphBuilder.shiftNavGraph(navController: NavHostController) {
    navigation(startDestination = "shift_scaffold", route = SHIFT_GRAPH) {
        composable("shift_scaffold") {
            ShiftScaffold(rootNavController = navController)
        }
    }
}
