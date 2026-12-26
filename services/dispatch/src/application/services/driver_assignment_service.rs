use std::sync::Arc;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Coordinates, DriverId, RouteId, TenantId, VehicleId};
use logisticos_events::{producer::KafkaProducer, topics, envelope::Event};
use tokio::sync::Mutex;
use uuid::Uuid;
use crate::infrastructure::db::{CancelOutcome, ComplianceCache, DispatchQueueRepository, ReleaseCause};
use crate::infrastructure::db::dispatch_queue_repo::OwedLegs;

use crate::{
    application::commands::{
        CreateRouteCommand, AutoAssignDriverCommand, AcceptAssignmentCommand,
        RejectAssignmentCommand, RouteView, QuickDispatchCommand, MarketplaceDispatchRequest,
    },
    domain::{
        entities::{Route, DriverAssignment, RouteStatus},
        events::{RouteCreated, DriverAssigned},
        repositories::{
            AssignmentNotPending, DriverAssignmentRepository, DriverAvailabilityRepository,
            RouteRepository,
        },
        value_objects::{DEFAULT_DRIVER_SEARCH_RADIUS_KM, vehicle_can_carry},
    },
};

/// Which queue-row state a dispatch claims, and where a failed one puts it back.
#[derive(Clone, Copy)]
enum ClaimMode {
    /// Ordinary dispatch: claims `pending`, reverts to `pending`.
    Pending,
    /// The same with nobody deciding: not a shipment a carrier was asked to take.
    Automatic,
    /// Marketplace assign: claims the `held` row owned by this booking, reverts to `held`.
    Marketplace { booking_id: Uuid },
}

/// Why a marketplace booking's driver or hold was refused. `code()` is the
/// exact string the carrier service matches on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketplaceRefusal {
    DriverNotFound,
    DriverNotCarriers,
    DriverInactive,
    DriverNotCompliant,
    DriverBusy,
    HoldMissing,
}

impl MarketplaceRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::DriverNotFound => "DRIVER_NOT_FOUND",
            Self::DriverNotCarriers => "DRIVER_NOT_CARRIERS",
            Self::DriverInactive => "DRIVER_INACTIVE",
            Self::DriverNotCompliant => "DRIVER_NOT_COMPLIANT",
            Self::DriverBusy => "DRIVER_BUSY",
            Self::HoldMissing => "HOLD_MISSING",
        }
    }
}

/// What a marketplace assign produced: the assignment and the driver actually
/// on it. The driver can differ from the one in the request on an idempotent
/// repeat, and the caller must record the one dispatch really used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketplaceAssignment {
    pub assignment_id: Uuid,
    pub driver_id:     Uuid,
}

/// A marketplace validate/assign either refuses with a reason code or fails.
#[derive(Debug)]
pub enum MarketplaceAssignError {
    Refused(MarketplaceRefusal),
    Other(AppError),
}

impl From<MarketplaceRefusal> for MarketplaceAssignError {
    fn from(r: MarketplaceRefusal) -> Self { Self::Refused(r) }
}

/// An answer to an assignment that was released in the meantime.
fn answer_error(e: anyhow::Error) -> AppError {
    if e.is::<AssignmentNotPending>() {
        AppError::BusinessRule(e.to_string())
    } else {
        AppError::Internal(e)
    }
}

/// Reads a compliance-cache lookup: a miss or an error is assignable (the
/// gate is advisory when the cache cannot answer).
fn assignable_from_cache(driver_id: &DriverId, status: anyhow::Result<Option<(String, bool)>>) -> bool {
    match status {
        Ok(Some((_, assignable))) => assignable,
        Ok(None) => true,
        Err(e) => {
            tracing::warn!(
                driver_id = %driver_id,
                "Compliance cache error — defaulting to assignable: {e}"
            );
            true
        }
    }
}

/// Said when a box's pickup is its partner's and none of its drivers can be had.
pub(crate) const NO_PARTNER_DRIVER: &str = "The chosen partner has no available driver nearby";
/// For a shipment no partner was booked for: partners' drivers are not picked for it.
pub(crate) const ONLY_PARTNER_DRIVERS: &str =
    "Only partners' drivers are nearby, and they get their own partner's jobs only. Choose a driver by hand.";

pub struct DriverAssignmentService {
    route_repo: Arc<dyn RouteRepository>,
    assignment_repo: Arc<dyn DriverAssignmentRepository>,
    driver_avail_repo: Arc<dyn DriverAvailabilityRepository>,
    kafka: Arc<KafkaProducer>,
    compliance_cache: Option<Arc<Mutex<ComplianceCache>>>,
    queue_repo: Arc<dyn DispatchQueueRepository>,
}

impl DriverAssignmentService {
    pub fn new(
        route_repo: Arc<dyn RouteRepository>,
        assignment_repo: Arc<dyn DriverAssignmentRepository>,
        driver_avail_repo: Arc<dyn DriverAvailabilityRepository>,
        kafka: Arc<KafkaProducer>,
        compliance_cache: Option<Arc<Mutex<ComplianceCache>>>,
        queue_repo: Arc<dyn DispatchQueueRepository>,
    ) -> Self {
        Self { route_repo, assignment_repo, driver_avail_repo, kafka, compliance_cache, queue_repo }
    }

    /// A driver the caller names must be an active driver of the tenant. Before
    /// their first task only dispatch's own profile tells whose they are; one
    /// known to neither is let through, as older drivers have no profile.
    async fn check_named_driver(&self, tenant_id: &TenantId, driver_id: &DriverId) -> AppResult<()> {
        let row = self.driver_avail_repo.marketplace_driver(driver_id).await.map_err(AppError::Internal)?;
        let theirs = match &row {
            Some(driver) => Some(driver.tenant_id),
            None => self.driver_avail_repo.profile_tenant(driver_id).await.map_err(AppError::Internal)?,
        };
        match theirs {
            Some(t) if t != tenant_id.inner() => {
                return Err(AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() });
            }
            Some(_) => {}
            None => tracing::warn!(%driver_id, %tenant_id, "named driver is unknown here — tenant not checked"),
        }
        if row.is_some_and(|driver| !driver.is_active) {
            return Err(AppError::BusinessRule("Driver is deactivated and cannot be assigned".into()));
        }
        Ok(())
    }

    /// Create a new route for a driver. The route starts as Planned and gets stops added.
    /// Caller is responsible for verifying the driver is available before calling.
    pub async fn create_route(
        &self,
        tenant_id: TenantId,
        cmd: CreateRouteCommand,
    ) -> AppResult<Route> {
        // Validate driver doesn't already have an active route
        let driver_id = DriverId::from_uuid(cmd.driver_id);
        self.check_named_driver(&tenant_id, &driver_id).await?;
        let existing = self.route_repo
            .find_active_by_driver(&driver_id).await
            .map_err(AppError::Internal)?;

        if existing.is_some() {
            return Err(AppError::BusinessRule(
                "Driver already has an active route — complete or cancel it first".into()
            ));
        }

        let route = Route {
            id: RouteId::new(),
            tenant_id: tenant_id.clone(),
            driver_id: driver_id.clone(),
            vehicle_id: VehicleId::from_uuid(cmd.vehicle_id),
            stops: Vec::new(),
            status: RouteStatus::Planned,
            total_distance_km: 0.0,
            estimated_duration_minutes: 0,
            created_at: chrono::Utc::now(),
            started_at: None,
            completed_at: None,
        };

        self.route_repo.save(&route).await.map_err(AppError::Internal)?;

        let event = Event::new("dispatch", "route.created", tenant_id.inner(), RouteCreated {
            route_id: route.id.inner(),
            tenant_id: tenant_id.inner(),
            driver_id: driver_id.inner(),
            stop_count: 0,
            total_distance_km: 0.0,
        });
        self.kafka.publish_event(topics::ROUTE_CREATED, &event).await
            .map_err(AppError::Internal)?;

        tracing::info!(route_id = %route.id, driver_id = %driver_id, "Route created");
        Ok(route)
    }

    /// Auto-assign the optimal driver to a route using proximity-based scoring.
    ///
    /// Algorithm:
    /// 1. Find all online, unassigned drivers within `DEFAULT_DRIVER_SEARCH_RADIUS_KM`
    ///    of the route's first stop.
    /// 2. Score by: distance (70%) + active stop load (30%).
    /// 3. Assign the highest-scoring driver; fall back to explicit `preferred_driver_id`.
    pub async fn auto_assign_driver(
        &self,
        tenant_id: TenantId,
        cmd: AutoAssignDriverCommand,
    ) -> AppResult<DriverAssignment> {
        let route_id = RouteId::from_uuid(cmd.route_id);
        let route = self.route_repo.find_by_id(&route_id).await.map_err(AppError::Internal)?
            .filter(|r| r.tenant_id.inner() == tenant_id.inner())
            .ok_or_else(|| AppError::NotFound { resource: "Route", id: cmd.route_id.to_string() })?;

        if route.status != RouteStatus::Planned {
            return Err(AppError::BusinessRule("Can only assign drivers to Planned routes".into()));
        }

        if route.stops.is_empty() {
            return Err(AppError::BusinessRule("Cannot assign driver to a route with no stops".into()));
        }

        // Anchor point = first stop's coordinates
        let anchor = route.stops[0].address.coordinates
            .ok_or_else(|| AppError::BusinessRule("Route first stop has no GPS coordinates".into()))?;

        let driver_id = if let Some(preferred_id) = cmd.preferred_driver_id {
            // Dispatcher explicitly chose a driver — still validate they're available
            let named = DriverId::from_uuid(preferred_id);
            self.check_named_driver(&tenant_id, &named).await?;
            named
        } else {
            // Find nearest available driver automatically
            let mut candidates = self.driver_avail_repo
                .find_available_near(&tenant_id, anchor, DEFAULT_DRIVER_SEARCH_RADIUS_KM)
                .await
                .map_err(AppError::Internal)?;

            let mut limited = false;
            let found = !candidates.is_empty();
            for stop in &route.stops {
                let row = self.queue_repo.find_by_shipment(stop.shipment_id).await.map_err(AppError::Internal)?;
                let Some(row) = row.filter(|r| r.tenant_id == tenant_id.inner()) else { continue };
                let legs = self.queue_repo.owed_legs(&row).await.map_err(AppError::Internal)?;
                limited |= row.partner_limit(legs).is_some();
                candidates.retain(|c| row.may_take(legs, c.carrier_id));
            }
            if limited && candidates.is_empty() {
                return Err(AppError::BusinessRule(NO_PARTNER_DRIVER.into()));
            }
            if found && candidates.is_empty() {
                return Err(AppError::BusinessRule(ONLY_PARTNER_DRIVERS.into()));
            }

            if candidates.is_empty() {
                return Err(AppError::BusinessRule(format!(
                    "No available drivers within {}km of the first stop",
                    DEFAULT_DRIVER_SEARCH_RADIUS_KM
                )));
            }

            // Score: lower is better. Formula: distance_km * 0.7 + stop_load * 0.3
            // This biases toward proximity while penalizing overloaded drivers.
            let best = candidates.iter()
                .min_by(|a, b| {
                    let score_a = a.distance_km * 0.7 + a.active_stop_count as f64 * 0.3;
                    let score_b = b.distance_km * 0.7 + b.active_stop_count as f64 * 0.3;
                    score_a.partial_cmp(&score_b).unwrap_or(std::cmp::Ordering::Equal)
                })
                .ok_or_else(|| AppError::BusinessRule(format!(
                    "No available drivers within {}km of the first stop",
                    DEFAULT_DRIVER_SEARCH_RADIUS_KM
                )))?;

            tracing::info!(
                driver_id = %best.driver_id,
                distance_km = %best.distance_km,
                stop_load = %best.active_stop_count,
                "Auto-selected driver for route"
            );

            best.driver_id.clone()
        };

        // Compliance gate — fail fast if driver is not cleared for assignment.
        // On cache miss we default to assignable; the compliance service corrects within TTL.
        // On Redis error we also default to assignable but log so operators can detect outages.
        // compliance_cache is None in test environments — skip the check entirely.
        let is_assignable = if let Some(ref cc) = self.compliance_cache {
            let mut cache = cc.lock().await;
            match cache.get_status(driver_id.inner()).await {
                Ok(Some((_, assignable))) => assignable,
                Ok(None)                  => true, // cache miss — assume compliant
                Err(e) => {
                    tracing::warn!(
                        driver_id = %driver_id,
                        "Compliance cache read error — defaulting to assignable: {e}"
                    );
                    true
                }
            }
        } else {
            true
        };

        if !is_assignable {
            return Err(AppError::BusinessRule(format!(
                "Driver {driver_id} is not compliance-cleared for assignment"
            )));
        }

        // Check driver doesn't already have a pending/accepted assignment
        let existing = self.assignment_repo
            .find_active_by_driver(&driver_id).await
            .map_err(AppError::Internal)?;

        if existing.is_some() {
            return Err(AppError::BusinessRule(
                "Selected driver already has an active assignment".into()
            ));
        }

        let assignment = DriverAssignment::new(tenant_id.clone(), driver_id.clone(), route_id.clone());
        self.assignment_repo.save(&assignment).await.map_err(AppError::Internal)?;

        // Emit one event per delivery stop so each customer is notified
        // of their driver assignment (with their customer_id for engagement service)
        for stop in &route.stops {
            // Look up the full queue row for this shipment — we need customer
            // contact fields so engagement can send "pickup_scheduled" WhatsApp
            // without a cross-service lookup at notification time.
            let queue_row = self.queue_repo
                .find_by_shipment(stop.shipment_id)
                .await
                .ok()
                .flatten();

            let (customer_id, customer_name, customer_phone, customer_email, tracking_number) =
                match queue_row {
                    Some(ref row) => (
                        row.customer_id,
                        row.customer_name.clone(),
                        row.customer_phone.clone(),
                        row.customer_email.clone().unwrap_or_default(),
                        row.tracking_number.clone().unwrap_or_default(),
                    ),
                    None => {
                        tracing::warn!(
                            shipment_id = %stop.shipment_id,
                            "Could not find shipment in dispatch_queue — contact fields unavailable"
                        );
                        (Uuid::nil(), String::new(), String::new(), String::new(), String::new())
                    }
                };

            let event = Event::new("dispatch", "driver.assigned", tenant_id.inner(), DriverAssigned {
                assignment_id: assignment.id,
                shipment_id: stop.shipment_id,
                customer_id,
                route_id: route_id.inner(),
                driver_id: driver_id.inner(),
                tenant_id: tenant_id.inner(),
                customer_name,
                customer_phone,
                customer_email,
                tracking_number,
                estimated_pickup_time: None,
            });
            self.kafka.publish_event(topics::DRIVER_ASSIGNED, &event).await
                .map_err(AppError::Internal)?;
        }

        tracing::info!(
            assignment_id = %assignment.id,
            driver_id = %driver_id,
            route_id = %route_id,
            "Driver assignment created"
        );

        Ok(assignment)
    }

    /// Driver accepts their assignment — transitions route to InProgress.
    pub async fn accept_assignment(
        &self,
        driver_id: &DriverId,
        cmd: AcceptAssignmentCommand,
    ) -> AppResult<()> {
        let mut assignment = self.assignment_repo
            .find_by_id(cmd.assignment_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Assignment", id: cmd.assignment_id.to_string() })?;

        // Verify this driver owns the assignment — prevent cross-driver tampering
        if &assignment.driver_id != driver_id {
            return Err(AppError::Forbidden { resource: "Assignment".into() });
        }

        assignment.accept()
            .map_err(|e| AppError::BusinessRule(e.to_string()))?;

        // Transition route to InProgress
        let mut route = self.route_repo.find_by_id(&assignment.route_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Route", id: assignment.route_id.inner().to_string() })?;

        route.status = RouteStatus::InProgress;
        route.started_at = Some(chrono::Utc::now());

        self.assignment_repo.save(&assignment).await.map_err(answer_error)?;
        self.route_repo.save(&route).await.map_err(AppError::Internal)?;

        tracing::info!(assignment_id = %assignment.id, route_id = %route.id, "Driver accepted route");
        Ok(())
    }

    /// Driver rejects the assignment — marks it rejected; dispatcher must re-assign.
    pub async fn reject_assignment(
        &self,
        driver_id: &DriverId,
        cmd: RejectAssignmentCommand,
    ) -> AppResult<()> {
        let mut assignment = self.assignment_repo
            .find_by_id(cmd.assignment_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Assignment", id: cmd.assignment_id.to_string() })?;

        if &assignment.driver_id != driver_id {
            return Err(AppError::Forbidden { resource: "Assignment".into() });
        }

        assignment.reject(cmd.reason)
            .map_err(|e| AppError::BusinessRule(e.to_string()))?;

        self.assignment_repo.save(&assignment).await.map_err(answer_error)?;

        // Publish the rejection so driver-ops can maintain the decline counter
        // (automatic ban at the threshold) and future consumers can re-dispatch
        // the shipment. Fire-and-forget: a Kafka outage must not block the
        // driver's decline action.
        let event = Event::new(
            "dispatch",
            "assignment.rejected",
            assignment.tenant_id.inner(),
            logisticos_events::payloads::AssignmentRejected {
                assignment_id: assignment.id,
                driver_id:     driver_id.inner(),
                tenant_id:     assignment.tenant_id.inner(),
                route_id:      assignment.route_id.inner(),
                reason:        assignment.rejection_reason.clone().unwrap_or_default(),
            },
        );
        if let Err(e) = self.kafka.publish_event(topics::ASSIGNMENT_REJECTED, &event).await {
            tracing::warn!(
                assignment_id = %assignment.id,
                err = %e,
                "AssignmentRejected event publish failed (non-fatal)"
            );
        }

        tracing::info!(
            assignment_id = %assignment.id,
            reason = ?assignment.rejection_reason,
            "Driver rejected assignment"
        );
        Ok(())
    }

    pub async fn list_routes(&self, tenant_id: &TenantId) -> AppResult<Vec<RouteView>> {
        let routes = self.route_repo.list_by_tenant(tenant_id).await.map_err(AppError::Internal)?;
        Ok(routes.into_iter().map(|r| RouteView {
            route_id: r.id.inner(),
            driver_id: r.driver_id.inner(),
            vehicle_id: r.vehicle_id.inner(),
            status: format!("{:?}", r.status),
            stop_count: r.stops.len(),
            total_distance_km: r.total_distance_km,
            estimated_duration_minutes: r.estimated_duration_minutes,
            created_at: r.created_at.to_rfc3339(),
        }).collect())
    }

    pub async fn get_route(&self, route_id: &RouteId) -> AppResult<Route> {
        self.route_repo.find_by_id(route_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Route", id: route_id.inner().to_string() })
    }

    /// Returns available drivers near the given coordinates for MCP tool use.
    pub async fn list_available_drivers(
        &self,
        tenant_id: &TenantId,
        anchor: Coordinates,
        radius_km: f64,
    ) -> AppResult<Vec<crate::domain::repositories::AvailableDriver>> {
        self.driver_avail_repo
            .find_available_near(tenant_id, anchor, radius_km)
            .await
            .map_err(AppError::Internal)
    }

    /// One-shot dispatch: find shipment in queue → create route → assign driver →
    /// emit TASK_ASSIGNED + DRIVER_ASSIGNED → mark queue item dispatched.
    pub async fn quick_dispatch(
        &self,
        tenant_id: TenantId,
        cmd: QuickDispatchCommand,
    ) -> AppResult<DriverAssignment> {
        self.quick_dispatch_paying(tenant_id, cmd, None).await
    }

    /// quick_dispatch with the job's pay already agreed: a home move's lead
    /// accepted a stated payout, so the task carries that, not their gig rate.
    pub async fn quick_dispatch_paying(
        &self,
        tenant_id: TenantId,
        cmd: QuickDispatchCommand,
        agreed_payout_cents: Option<i64>,
    ) -> AppResult<DriverAssignment> {
        self.dispatch_queued(tenant_id, cmd, agreed_payout_cents, ClaimMode::Pending).await
    }

    /// A retry over the queue: the nearest driver, unless a carrier was asked
    /// to take the shipment meanwhile.
    pub async fn auto_dispatch(&self, tenant_id: TenantId, shipment_id: Uuid) -> AppResult<DriverAssignment> {
        let cmd = QuickDispatchCommand { shipment_id, preferred_driver_id: None };
        self.dispatch_queued(tenant_id, cmd, None, ClaimMode::Automatic).await
    }

    /// The internal assign route: its callers are programs, so a driver they
    /// name is held to the partner limit, unlike one a dispatcher names.
    pub async fn assign_for_agent(
        &self,
        tenant_id: TenantId,
        cmd: QuickDispatchCommand,
    ) -> AppResult<DriverAssignment> {
        if let Some(id) = cmd.preferred_driver_id {
            let row = self.queue_repo.find_by_shipment(cmd.shipment_id).await.map_err(AppError::Internal)?;
            if let Some(row) = row.filter(|r| r.tenant_id == tenant_id.inner()) {
                let legs = self.queue_repo.owed_legs(&row).await.map_err(AppError::Internal)?;
                let carrier = self.driver_avail_repo.carrier_id(&DriverId::from_uuid(id)).await
                    .map_err(AppError::Internal)?;
                if !row.may_take(legs, carrier) {
                    let why = if row.partner_limit(legs).is_some() { NO_PARTNER_DRIVER } else { ONLY_PARTNER_DRIVERS };
                    return Err(AppError::BusinessRule(why.into()));
                }
            }
        }
        self.quick_dispatch(tenant_id, cmd).await
    }

    async fn dispatch_queued(
        &self,
        tenant_id: TenantId,
        cmd: QuickDispatchCommand,
        agreed_payout_cents: Option<i64>,
        mode: ClaimMode,
    ) -> AppResult<DriverAssignment> {
        // 1. Load shipment from queue
        let queue_item = self.queue_repo
            .find_by_shipment(cmd.shipment_id)
            .await
            .map_err(AppError::Internal)?
            // Another tenant's row answers exactly like a missing one.
            .filter(|q| q.tenant_id == tenant_id.inner())
            .ok_or_else(|| AppError::NotFound {
                resource: "Shipment in dispatch queue",
                id: cmd.shipment_id.to_string(),
            })?;

        if queue_item.status != "pending" {
            return Err(AppError::BusinessRule(format!(
                "Shipment {} is already {} — cannot dispatch again",
                cmd.shipment_id, queue_item.status
            )));
        }
        if let Some(t) = queue_item.not_before.filter(|t| *t > chrono::Utc::now()) {
            return Err(AppError::BusinessRule(format!(
                "Shipment {} is planned for {} — it cannot be dispatched before then",
                cmd.shipment_id,
                logisticos_types::local_day::day_begun_at(t)
            )));
        }
        // A home move is a named lead's: the one who claimed it, or one ops
        // chose. Never the nearest driver, who may have no crew and no truck.
        if queue_item.service_type == "home_move" && cmd.preferred_driver_id.is_none() {
            return Err(AppError::BusinessRule(
                "A whole-home move is assigned to a named lead — broadcast it to home-move leads, or choose one".into(),
            ));
        }

        // 2. Find driver (explicit or auto-selected by proximity score)
        // The legs a search was made for; none when the caller named the driver.
        let mut searched_for = None;
        let driver_id = match cmd.preferred_driver_id {
            Some(id) => {
                let named = DriverId::from_uuid(id);
                self.check_named_driver(&tenant_id, &named).await?;
                named
            }
            None => {
                // Use origin (pickup point) as anchor for driver proximity — the driver
                // needs to travel to the origin first. Fall back to destination if no origin.
                // Error explicitly if neither is set — a NULL-coord default (previously Manila)
                // silently routed every undispatchable shipment to a false "no drivers nearby"
                // response, hiding the real cause: the shipment was never geocoded on create.
                // A delivery-only job starts at the destination end.
                let legs = self.queue_repo.owed_legs(&queue_item).await.map_err(AppError::Internal)?;
                searched_for = Some(legs);
                let anchor = match queue_item.search_from(legs) {
                    Some((lat, lng)) => Coordinates { lat, lng },
                    _ => return Err(AppError::BusinessRule(
                        "Shipment has no origin/destination coordinates — cannot dispatch. \
                         Ensure the merchant address is geocoded before booking.".into(),
                    )),
                };
                let mut candidates = self.driver_avail_repo
                    .find_available_near(&tenant_id, anchor, DEFAULT_DRIVER_SEARCH_RADIUS_KM)
                    .await
                    .map_err(AppError::Internal)?;

                // Whoever dropped this shipment is not handed it back.
                let dropped = self.queue_repo
                    .dropped_drivers(cmd.shipment_id)
                    .await
                    .map_err(AppError::Internal)?;
                candidates.retain(|c| !dropped.contains(&c.driver_id.inner()));
                let found = !candidates.is_empty();
                candidates.retain(|c| queue_item.may_take(legs, c.carrier_id));
                let limited = queue_item.partner_limit(legs).is_some();

                if limited && candidates.is_empty() {
                    return Err(AppError::BusinessRule(NO_PARTNER_DRIVER.into()));
                }
                if found && candidates.is_empty() {
                    return Err(AppError::BusinessRule(ONLY_PARTNER_DRIVERS.into()));
                }
                if candidates.is_empty() {
                    return Err(AppError::BusinessRule("No available drivers nearby".into()));
                }

                // Vehicle capacity gate — drop drivers whose vehicle cannot carry
                // this shipment's weight/category. A dispatcher's explicit
                // preferred_driver_id (above) bypasses this as a manual override.
                let candidates: Vec<_> = candidates
                    .into_iter()
                    .filter(|c| vehicle_can_carry(
                        c.vehicle_type.as_deref(),
                        queue_item.weight_grams,
                        &queue_item.delivery_category,
                    ))
                    .collect();

                if limited && candidates.is_empty() {
                    return Err(AppError::BusinessRule(NO_PARTNER_DRIVER.into()));
                }
                if candidates.is_empty() {
                    return Err(AppError::BusinessRule(format!(
                        "No available drivers nearby with a vehicle that can carry {} kg ({})",
                        queue_item.weight_grams / 1000, queue_item.delivery_category
                    )));
                }

                candidates.iter()
                    .min_by(|a, b| {
                        let sa = a.distance_km * 0.7 + a.active_stop_count as f64 * 0.3;
                        let sb = b.distance_km * 0.7 + b.active_stop_count as f64 * 0.3;
                        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .ok_or_else(|| AppError::BusinessRule(format!(
                        "No available drivers nearby with a vehicle that can carry {} kg ({})",
                        queue_item.weight_grams / 1000, queue_item.delivery_category
                    )))?
                    .driver_id
                    .clone()
            }
        };

        self.dispatch_to_driver(
            tenant_id, &queue_item, driver_id, agreed_payout_cents, mode, searched_for,
        ).await
    }

    /// Whether the compliance cache lets this driver be assigned. A miss or a
    /// cache error is assignable; skipped (assignable) where there is no cache.
    pub async fn driver_is_assignable(&self, driver_id: &DriverId) -> bool {
        let Some(ref cc) = self.compliance_cache else { return true };
        let mut cache = cc.lock().await;
        assignable_from_cache(driver_id, cache.get_status(driver_id.inner()).await)
    }

    /// Shared tail of `quick_dispatch_paying` and the marketplace assign:
    /// compliance and busy guards, payout and carrier snapshot, the claim of the
    /// queue row, then route + assignment + events. `mode` picks which row state
    /// is claimed and where a failed attempt puts it back.
    async fn dispatch_to_driver(
        &self,
        tenant_id: TenantId,
        queue_item: &crate::infrastructure::db::DispatchQueueRow,
        driver_id: DriverId,
        agreed_payout_cents: Option<i64>,
        mode: ClaimMode,
        searched_for: Option<OwedLegs>,
    ) -> AppResult<DriverAssignment> {
        let shipment_id = queue_item.shipment_id;

        // 3. Compliance gate (skipped in test environments where compliance_cache is None)
        if !self.driver_is_assignable(&driver_id).await {
            return Err(AppError::BusinessRule(format!(
                "Driver {driver_id} is not compliance-cleared for assignment"
            )));
        }

        // 4a. Guard: driver must not already have an active assignment
        let existing = self.assignment_repo
            .find_active_by_driver(&driver_id).await
            .map_err(AppError::Internal)?;
        if existing.is_some() {
            return Err(AppError::BusinessRule(
                "Selected driver already has an active assignment".into()
            ));
        }

        // 4b. Snapshot the gig payout NOW — the price attached to the task is
        // contractual; later rate changes never alter accepted work. None for
        // full-time drivers (the app must never show them a price). A lookup
        // failure degrades to "no payout shown", never a dispatch failure.
        let payout_cents = match agreed_payout_cents {
            Some(agreed) => Some(agreed),
            None => self.driver_avail_repo.gig_rate_cents(&driver_id).await.unwrap_or(None),
        };

        // 4c. The driver's carrier, for order-intake's shipment-to-partner link.
        // A failed lookup is logged, not fatal: dispatch must not stop because a
        // partner link could not be resolved, and the backfill repairs it.
        let driver_carrier_id = self.driver_avail_repo.carrier_id(&driver_id).await
            .unwrap_or_else(|e| {
                tracing::warn!(driver_id = %driver_id, err = %e, "carrier lookup failed; task will not link a partner");
                None
            });

        // 4. Create a minimal single-stop route (vehicle_id = nil, stop added by driver-ops)
        // Win the row BEFORE saving a route or emitting anything: a marketplace
        // hold (or another dispatcher) may have taken it since the check above.
        // The claim is a conditional UPDATE. A marketplace claim also records the
        // assignment id on the row, so a repeated assign can return it.
        let assignment_id = Uuid::new_v4();
        let claimed = match mode {
            ClaimMode::Pending => self.queue_repo.claim_for_dispatch(shipment_id).await,
            ClaimMode::Automatic => self.queue_repo.claim_automatically(shipment_id).await,
            ClaimMode::Marketplace { booking_id } => self.queue_repo
                .claim_held_for_marketplace(tenant_id.inner(), shipment_id, booking_id, assignment_id)
                .await,
        }
        .map_err(AppError::Internal)?;
        if !claimed {
            return Err(AppError::BusinessRule(format!(
                "Shipment {shipment_id} is no longer {} — cannot dispatch",
                match mode {
                    ClaimMode::Pending | ClaimMode::Automatic => "pending",
                    ClaimMode::Marketplace { .. } => "held for this booking",
                },
            )));
        }

        // If a later step fails, put the row back so it is not stranded as
        // 'dispatched' with no assignment (best effort): to pending for a
        // platform dispatch, but to held for a marketplace one — a failed assign
        // must never release the shipment to platform auto-dispatch.
        let built = async {
            let route_id = RouteId::new();
            let route = Route {
                id: route_id.clone(),
                tenant_id: tenant_id.clone(),
                driver_id: driver_id.clone(),
                vehicle_id: VehicleId::from_uuid(Uuid::nil()),
                stops: vec![],
                status: RouteStatus::Planned,
                total_distance_km: 0.0,
                estimated_duration_minutes: 0,
                created_at: chrono::Utc::now(),
                started_at: None,
                completed_at: None,
            };
            self.route_repo.save(&route).await.map_err(AppError::Internal)?;

            // 5. Create assignment
            let mut assignment = DriverAssignment::new(tenant_id.clone(), driver_id.clone(), route_id.clone());
            // Known out here so a failed dispatch can release exactly this one.
            assignment.id = assignment_id;
            // Decided once, from the row as claimed: the count and the events agree.
            let current = self.queue_repo.find_by_shipment(shipment_id).await.map_err(AppError::Internal)?;
            let queue_item = current.as_ref().unwrap_or(queue_item);
            let legs = self.queue_repo.owed_legs(queue_item).await.map_err(AppError::Internal)?;
            // The hub or the pickup got in between: this driver may be at the
            // wrong end. The claim is given back and the next attempt searches again.
            if searched_for.is_some_and(|searched| searched != legs) {
                return Err(AppError::BusinessRule(format!(
                    "Shipment {shipment_id} moved on while a driver was being found — dispatch it again"
                )));
            }
            // The leg count is recorded in the same INSERT as the assignment.
            self.assignment_repo
                .save_with_expected_tasks(
                    &assignment,
                    shipment_id,
                    legs.count(),
                )
                .await
                .map_err(AppError::Internal)?;

            // 6+7. Emit TASK_ASSIGNED (per leg) + DRIVER_ASSIGNED via the shared
            //      helper — the same emission the gig offer claim path uses, so
            //      the two assignment flows can never drift.
            super::assignment_events::emit_assignment_events(
                &self.kafka,
                queue_item,
                tenant_id.inner(),
                driver_id.inner(),
                assignment.id,
                route_id.inner(),
                shipment_id,
                payout_cents,
                driver_carrier_id,
                legs,
            ).await.map_err(AppError::Internal)?;
            Ok::<DriverAssignment, AppError>(assignment)

        }
        .await;
        let assignment = match built {
            Ok(a) => a,
            Err(e) => {
                let reverted = match mode {
                    ClaimMode::Pending | ClaimMode::Automatic => self.queue_repo
                        .cancel_dispatch(shipment_id, tenant_id.inner(), ReleaseCause::DispatchFailed(assignment_id))
                        .await
                        .map(|outcome| matches!(outcome, CancelOutcome::Released(_))),
                    ClaimMode::Marketplace { booking_id } => self.queue_repo
                        .revert_marketplace_claim(tenant_id.inner(), shipment_id, booking_id).await,
                };
                if let Err(re) = reverted {
                    tracing::warn!(shipment_id = %shipment_id, err = %re, "could not revert claim after failed dispatch");
                }
                return Err(e);
            }
        };

        tracing::info!(
            shipment_id = %shipment_id,
            driver_id   = %driver_id,
            assignment_id = %assignment.id,
            "Quick dispatch complete"
        );
        Ok(assignment)
    }

    /// Checks a carrier-chosen driver can take a marketplace booking's held
    /// shipment, without changing anything. Tenant-safe: the queue row and the
    /// driver must both belong to `tenant_id`, else they read as absent.
    pub async fn validate_marketplace_driver(
        &self,
        tenant_id: TenantId,
        req: &MarketplaceDispatchRequest,
    ) -> Result<(), MarketplaceAssignError> {
        let driver_uuid = req.driver_id.ok_or(MarketplaceRefusal::DriverNotFound)?;
        let driver_id = DriverId::from_uuid(driver_uuid);

        let driver = self.driver_avail_repo.marketplace_driver(&driver_id).await
            .map_err(|e| MarketplaceAssignError::Other(AppError::Internal(e)))?
            .ok_or(MarketplaceRefusal::DriverNotFound)?;
        if driver.tenant_id != tenant_id.inner() {
            return Err(MarketplaceRefusal::DriverNotFound.into());
        }
        match (driver.carrier_id, req.carrier_id) {
            (Some(have), Some(want)) if have == want => {}
            _ => return Err(MarketplaceRefusal::DriverNotCarriers.into()),
        }
        if !driver.is_active {
            return Err(MarketplaceRefusal::DriverInactive.into());
        }
        if !self.driver_is_assignable(&driver_id).await {
            return Err(MarketplaceRefusal::DriverNotCompliant.into());
        }
        let busy = self.assignment_repo.find_active_by_driver(&driver_id).await
            .map_err(|e| MarketplaceAssignError::Other(AppError::Internal(e)))?;
        if busy.is_some() {
            return Err(MarketplaceRefusal::DriverBusy.into());
        }

        let row = self.queue_repo.find_by_shipment(req.shipment_id).await
            .map_err(|e| MarketplaceAssignError::Other(AppError::Internal(e)))?;
        match row {
            Some(r) if r.tenant_id == tenant_id.inner()
                && r.status == "held"
                && r.marketplace_booking_id == Some(req.booking_id) => Ok(()),
            _ => Err(MarketplaceRefusal::HoldMissing.into()),
        }
    }

    /// Dispatches a marketplace booking's held shipment to the carrier's own
    /// driver as a zero-payout truck job. Idempotent per booking: a repeat
    /// returns the assignment already made, emitting nothing.
    pub async fn assign_marketplace_driver(
        &self,
        tenant_id: TenantId,
        req: &MarketplaceDispatchRequest,
    ) -> Result<MarketplaceAssignment, MarketplaceAssignError> {
        let internal = |e: anyhow::Error| MarketplaceAssignError::Other(AppError::Internal(e));
        let retry = || MarketplaceAssignError::Other(AppError::ServiceUnavailable(
            "marketplace assignment for this booking is in flight — retry".into(),
        ));

        // The assignment this booking already has, once it truly exists. The
        // claim commits before route/assignment/events, so an id on the row
        // alone is not proof; a half-done assign is "in flight", not done.
        if let Some(done) = self.finished_marketplace_assignment(&tenant_id, req).await.map_err(internal)? {
            return Ok(done);
        }
        if self.marketplace_claimed(&tenant_id, req).await.map_err(internal)? {
            return Err(retry());
        }

        if let Err(e) = self.validate_marketplace_driver(tenant_id.clone(), req).await {
            // A concurrent assign for this booking may have won between the
            // read above and validate (row now dispatched, driver now busy).
            if matches!(
                e,
                MarketplaceAssignError::Refused(MarketplaceRefusal::HoldMissing)
                    | MarketplaceAssignError::Refused(MarketplaceRefusal::DriverBusy)
            ) {
                if let Some(done) = self.finished_marketplace_assignment(&tenant_id, req).await.map_err(internal)? {
                    return Ok(done);
                }
                if self.marketplace_claimed(&tenant_id, req).await.map_err(internal)? {
                    return Err(retry());
                }
            }
            return Err(e);
        }
        let driver_uuid = req.driver_id.ok_or(MarketplaceRefusal::DriverNotFound)?;

        let queue_item = self.queue_repo.find_by_shipment(req.shipment_id).await
            .map_err(internal)?
            .ok_or(MarketplaceRefusal::HoldMissing)?;
        // Truck job: the carrier is paid through the booking, not a gig rate.
        let result = self.dispatch_to_driver(
            tenant_id.clone(),
            &queue_item,
            DriverId::from_uuid(driver_uuid),
            Some(0),
            ClaimMode::Marketplace { booking_id: req.booking_id },
            None,
        ).await;
        match result {
            Ok(assignment) => Ok(MarketplaceAssignment {
                assignment_id: assignment.id,
                driver_id:     assignment.driver_id.inner(),
            }),
            Err(e) => {
                // Lost the claim or the busy guard to a concurrent assign for
                // this same booking: hand back the winner's id, or say retry.
                if let Some(done) = self.finished_marketplace_assignment(&tenant_id, req).await.map_err(internal)? {
                    return Ok(done);
                }
                match e {
                    AppError::BusinessRule(_) => Err(retry()),
                    other => Err(MarketplaceAssignError::Other(other)),
                }
            }
        }
    }

    /// The booking's assignment id, only once the assignment itself is saved.
    async fn finished_marketplace_assignment(
        &self,
        tenant_id: &TenantId,
        req: &MarketplaceDispatchRequest,
    ) -> anyhow::Result<Option<MarketplaceAssignment>> {
        let Some(id) = self.queue_repo
            .marketplace_assignment_id(tenant_id.inner(), req.shipment_id, req.booking_id)
            .await?
        else {
            return Ok(None);
        };
        Ok(self.assignment_repo.find_by_id(id).await?.map(|a| MarketplaceAssignment {
            assignment_id: a.id,
            driver_id:     a.driver_id.inner(),
        }))
    }

    /// True while the row is dispatched for this booking (claim won, so an
    /// assign is running or just finished).
    async fn marketplace_claimed(
        &self,
        tenant_id: &TenantId,
        req: &MarketplaceDispatchRequest,
    ) -> anyhow::Result<bool> {
        Ok(self.queue_repo.find_by_shipment(req.shipment_id).await?.is_some_and(|r| {
            r.tenant_id == tenant_id.inner()
                && r.status == "dispatched"
                && r.marketplace_booking_id == Some(req.booking_id)
        }))
    }

    /// Admin operation: take a dispatched shipment off its driver and put it
    /// back in the queue.
    pub async fn cancel_dispatch(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<CancelOutcome> {
        let outcome = self.queue_repo
            .cancel_dispatch(shipment_id, tenant_id.inner(), ReleaseCause::Ops)
            .await
            .map_err(AppError::Internal)?;
        if let CancelOutcome::Released(drivers) = &outcome {
            for d in drivers {
                super::assignment_events::announce_job_dropped(
                    &self.kafka, tenant_id.inner(), d.driver_id, d.route_id, vec![shipment_id], "ops_cancelled",
                ).await;
            }
        }
        Ok(outcome)
    }

    /// Admin operation: cancel a planned or in-progress route.
    /// Returns `true` if the route was found and cancelled.
    /// Validates tenant ownership before cancelling.
    pub async fn cancel_route(
        &self,
        route_id: &RouteId,
        tenant_id: &TenantId,
    ) -> AppResult<bool> {
        let cancelled = self.route_repo
            .cancel(route_id, tenant_id)
            .await
            .map_err(AppError::Internal)?;

        // Always attempted, not only when this call flipped the route: if an
        // earlier attempt cancelled the route and then failed here, the retry
        // sees `cancelled == false` and must still free the rider. The
        // repository only touches a route that is already cancelled (G16).
        let freed = self.assignment_repo
            .cancel_active_for_route(tenant_id.inner(), route_id.inner())
            .await
            .map_err(AppError::Internal)?;

        if cancelled {
            tracing::info!(
                route_id = %route_id,
                tenant_id = %tenant_id,
                assignment_closed = freed,
                "Route cancelled by admin"
            );
        }
        Ok(cancelled)
    }

    /// Admin operation: cancel any active (`pending`/`accepted`) assignment
    /// for the given driver, re-entering them into the auto-dispatch pool.
    /// Returns `true` if an assignment was cancelled.
    pub async fn admin_cancel_driver_assignment(
        &self,
        driver_id: DriverId,
        tenant_id: &TenantId,
    ) -> AppResult<bool> {
        let cancelled = self.assignment_repo
            .cancel_active_for_driver(tenant_id.inner(), &driver_id)
            .await
            .map_err(AppError::Internal)?;

        tracing::info!(
            driver_id = %driver_id,
            tenant_id = %tenant_id,
            cancelled,
            "Admin cancelled driver assignment"
        );
        Ok(cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compliance_cache_says_not_assignable_is_refused_but_miss_and_error_are_not() {
        let d = DriverId::new();
        assert!(!assignable_from_cache(&d, Ok(Some(("suspended".into(), false)))));
        assert!(assignable_from_cache(&d, Ok(Some(("cleared".into(), true)))));
        assert!(assignable_from_cache(&d, Ok(None)));
        assert!(assignable_from_cache(&d, Err(anyhow::anyhow!("redis down"))));
    }

    #[test]
    fn task_assigned_event_has_required_fields() {
        // Validate that TaskAssigned payload compiles and has all fields
        let _ = logisticos_events::payloads::TaskAssigned {
            task_id:             uuid::Uuid::new_v4(),
            assignment_id:       uuid::Uuid::new_v4(),
            shipment_id:         uuid::Uuid::new_v4(),
            route_id:            uuid::Uuid::new_v4(),
            driver_id:           uuid::Uuid::new_v4(),
            tenant_id:           uuid::Uuid::new_v4(),
            sequence:            1i32,
            task_type:           "delivery".into(),
            address_line1:       "123 Test St".into(),
            address_city:        "Manila".into(),
            address_province:    "Metro Manila".into(),
            address_postal_code: "1000".into(),
            address_lat:         Some(14.5995),
            address_lng:         Some(120.9842),
            customer_name:       "Test Customer".into(),
            customer_phone:      "+63912345678".into(),
            cod_amount_cents:    None,
            special_instructions: None,
            tracking_number:     "CM-PH1-S0001234X".into(),
            customer_email:      "test@example.com".into(),
            customer_id:         Some(uuid::Uuid::new_v4()),
            merchant_name:       "Test Merchant".into(),
            delivery_category:   "parcel".into(),
            weight_grams:        1_000,
            pickup_lat:          Some(14.6760),
            pickup_lng:          Some(121.0437),
            delivery_lat:        Some(14.5995),
            delivery_lng:        Some(120.9842),
            payout_cents:        Some(15_000),
            driver_carrier_id:   None,
        };
    }
}
