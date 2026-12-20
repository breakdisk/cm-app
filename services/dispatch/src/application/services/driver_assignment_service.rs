use std::sync::Arc;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Coordinates, DriverId, RouteId, TenantId, VehicleId};
use logisticos_events::{producer::KafkaProducer, topics, envelope::Event};
use tokio::sync::Mutex;
use uuid::Uuid;
use crate::infrastructure::db::{ComplianceCache, DispatchQueueRepository};

use crate::{
    application::commands::{
        CreateRouteCommand, AutoAssignDriverCommand, AcceptAssignmentCommand,
        RejectAssignmentCommand, RouteView, QuickDispatchCommand,
    },
    domain::{
        entities::{Route, DriverAssignment, RouteStatus},
        events::{RouteCreated, DriverAssigned},
        repositories::{RouteRepository, DriverAssignmentRepository, DriverAvailabilityRepository},
        value_objects::{DEFAULT_DRIVER_SEARCH_RADIUS_KM, vehicle_can_carry},
    },
};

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

    /// Create a new route for a driver. The route starts as Planned and gets stops added.
    /// Caller is responsible for verifying the driver is available before calling.
    pub async fn create_route(
        &self,
        tenant_id: TenantId,
        cmd: CreateRouteCommand,
    ) -> AppResult<Route> {
        // Validate driver doesn't already have an active route
        let driver_id = DriverId::from_uuid(cmd.driver_id);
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
            DriverId::from_uuid(preferred_id)
        } else {
            // Find nearest available driver automatically
            let candidates = self.driver_avail_repo
                .find_available_near(&tenant_id, anchor, DEFAULT_DRIVER_SEARCH_RADIUS_KM)
                .await
                .map_err(AppError::Internal)?;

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

        self.assignment_repo.save(&assignment).await.map_err(AppError::Internal)?;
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

        self.assignment_repo.save(&assignment).await.map_err(AppError::Internal)?;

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
        // 1. Load shipment from queue
        let queue_item = self.queue_repo
            .find_by_shipment(cmd.shipment_id)
            .await
            .map_err(AppError::Internal)?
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
        // A home move is a named lead's: the one who claimed it, or one ops
        // chose. Never the nearest driver, who may have no crew and no truck.
        if queue_item.service_type == "home_move" && cmd.preferred_driver_id.is_none() {
            return Err(AppError::BusinessRule(
                "A whole-home move is assigned to a named lead — broadcast it to home-move leads, or choose one".into(),
            ));
        }

        // 2. Find driver (explicit or auto-selected by proximity score)
        let driver_id = match cmd.preferred_driver_id {
            Some(id) => DriverId::from_uuid(id),
            None => {
                // Use origin (pickup point) as anchor for driver proximity — the driver
                // needs to travel to the origin first. Fall back to destination if no origin.
                // Error explicitly if neither is set — a NULL-coord default (previously Manila)
                // silently routed every undispatchable shipment to a false "no drivers nearby"
                // response, hiding the real cause: the shipment was never geocoded on create.
                let anchor = match (
                    queue_item.origin_lat.or(queue_item.dest_lat),
                    queue_item.origin_lng.or(queue_item.dest_lng),
                ) {
                    (Some(lat), Some(lng)) => Coordinates { lat, lng },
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

        // 3. Compliance gate (skipped in test environments where compliance_cache is None)
        let is_assignable = if let Some(ref cc) = self.compliance_cache {
            let mut cache = cc.lock().await;
            match cache.get_status(driver_id.inner()).await {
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
        } else {
            true
        };
        if !is_assignable {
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
        // The claim is a conditional pending->dispatched UPDATE.
        if !self.queue_repo.claim_for_dispatch(cmd.shipment_id).await.map_err(AppError::Internal)? {
            return Err(AppError::BusinessRule(format!(
                "Shipment {} is no longer pending — cannot dispatch",
                cmd.shipment_id
            )));
        }

        // If a later step fails, put the row back to pending so it is not
        // stranded as 'dispatched' with no assignment (best effort).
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
            let assignment = DriverAssignment::new(tenant_id.clone(), driver_id.clone(), route_id.clone());
            // The leg count is recorded in the same INSERT as the assignment.
            self.assignment_repo
                .save_with_expected_tasks(&assignment, super::assignment_events::expected_leg_count(&queue_item))
                .await
                .map_err(AppError::Internal)?;

            // 6+7. Emit TASK_ASSIGNED (per leg) + DRIVER_ASSIGNED via the shared
            //      helper — the same emission the gig offer claim path uses, so
            //      the two assignment flows can never drift.
            super::assignment_events::emit_assignment_events(
                &self.kafka,
                &queue_item,
                tenant_id.inner(),
                driver_id.inner(),
                assignment.id,
                route_id.inner(),
                cmd.shipment_id,
                payout_cents,
                driver_carrier_id,
            ).await.map_err(AppError::Internal)?;
            Ok::<DriverAssignment, AppError>(assignment)

        }
        .await;
        let assignment = match built {
            Ok(a) => a,
            Err(e) => {
                if let Err(re) = self.queue_repo.cancel_dispatch(cmd.shipment_id, tenant_id.inner()).await {
                    tracing::warn!(shipment_id = %cmd.shipment_id, err = %re, "could not revert claim after failed dispatch");
                }
                return Err(e);
            }
        };

        tracing::info!(
            shipment_id = %cmd.shipment_id,
            driver_id   = %driver_id,
            assignment_id = %assignment.id,
            "Quick dispatch complete"
        );
        Ok(assignment)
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
            .cancel_active_for_driver(&driver_id)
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
