/// Integration tests for the dispatch service.
///
/// All tests use in-memory mock repositories — no real database or Kafka broker
/// is required. Each test builds its own `Router` via `build_test_app()` so
/// there is zero shared mutable state between test cases.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    Router,
};
use chrono::Utc;
use tower::ServiceExt; // for `oneshot`
use uuid::Uuid;

use async_trait::async_trait;
use logisticos_auth::{
    claims::Claims,
    jwt::JwtService,
    rbac::permissions,
};
use logisticos_types::{Coordinates, DriverId, RouteId, TenantId, VehicleId};

use logisticos_dispatch::{
    api::http::{router, AppState},
    infrastructure::db::{CancelOutcome, ReleaseCause},
    application::services::{DriverAssignmentService, OfferService},
    domain::{
        entities::{
            route::{DeliveryStop, Route, RouteStatus, StopType},
            driver_assignment::{AssignmentStatus, DriverAssignment},
        },
        repositories::{
            AvailableDriver, DriverAssignmentRepository, DriverAvailabilityRepository,
            RouteRepository,
        },
    },
    infrastructure::db::{
        DispatchQueueRepository, DispatchQueueRow,
        DriverProfilesRepository, DriverProfileRow, PgTaskOfferRepository,
    },
};

// ---------------------------------------------------------------------------
// Mock Kafka producer
// ---------------------------------------------------------------------------

// Build a noop `KafkaProducer` backed by rdkafka's in-process `MockCluster`.
//
// `DriverAssignmentService` accepts `Arc<KafkaProducer>` (a concrete struct),
// so we cannot substitute a trait object. rdkafka's `MockCluster` (enabled via
// the `"mock"` feature) provides a fully in-process broker whose
// `bootstrap_servers()` address we pass to `KafkaProducer::new()`.  All
// publish calls complete instantly without network I/O.
//
// The dispatch service `Cargo.toml` `[dev-dependencies]` must include:
//   `rdkafka = { workspace = true, features = ["mock"] }`
// ---------------------------------------------------------------------------

// The `DriverAssignmentService` holds a concrete `Arc<KafkaProducer>`.
// We construct the mock cluster using rdkafka's built-in mock support.
fn create_noop_kafka() -> Arc<logisticos_events::producer::KafkaProducer> {
    use rdkafka::mocking::MockCluster;
    let cluster = MockCluster::new(1).expect("mock kafka cluster");
    let brokers = cluster.bootstrap_servers();
    // Leak the cluster so it outlives the producer for the duration of the test.
    // This is acceptable for short-lived tests — each test creates its own cluster.
    Box::leak(Box::new(cluster));
    Arc::new(
        logisticos_events::producer::KafkaProducer::new(&brokers)
            .expect("noop kafka producer"),
    )
}

// ---------------------------------------------------------------------------
// In-memory mock repositories
// ---------------------------------------------------------------------------

/// In-memory route repository keyed by (TenantId, RouteId).
#[derive(Default, Clone)]
struct MockRouteRepo {
    store: Arc<Mutex<HashMap<Uuid, Route>>>,
}

#[async_trait]
impl RouteRepository for MockRouteRepo {
    async fn find_by_id(&self, id: &RouteId) -> anyhow::Result<Option<Route>> {
        let guard = self.store.lock().unwrap();
        Ok(guard.get(&id.inner()).cloned())
    }

    async fn find_active_by_driver(&self, driver_id: &DriverId) -> anyhow::Result<Option<Route>> {
        let guard = self.store.lock().unwrap();
        let route = guard.values().find(|r| {
            r.driver_id.inner() == driver_id.inner()
                && matches!(r.status, RouteStatus::Planned | RouteStatus::InProgress)
        });
        Ok(route.cloned())
    }

    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<Route>> {
        let guard = self.store.lock().unwrap();
        let routes = guard
            .values()
            .filter(|r| r.tenant_id.inner() == tenant_id.inner())
            .cloned()
            .collect();
        Ok(routes)
    }

    async fn save(&self, route: &Route) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        guard.insert(route.id.inner(), route.clone());
        Ok(())
    }

    async fn cancel(&self, id: &RouteId, tenant_id: &TenantId) -> anyhow::Result<bool> {
        let mut guard = self.store.lock().unwrap();
        if let Some(route) = guard.get_mut(&id.inner()) {
            if route.tenant_id.inner() == tenant_id.inner()
                && matches!(route.status, RouteStatus::Planned | RouteStatus::InProgress)
            {
                route.status = RouteStatus::Cancelled;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// In-memory driver assignment repository.
#[derive(Default, Clone)]
struct MockAssignmentRepo {
    store: Arc<Mutex<HashMap<Uuid, DriverAssignment>>>,
}

#[async_trait]
impl DriverAssignmentRepository for MockAssignmentRepo {
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<DriverAssignment>> {
        let guard = self.store.lock().unwrap();
        Ok(guard.get(&id).cloned())
    }

    async fn find_active_by_driver(
        &self,
        driver_id: &DriverId,
    ) -> anyhow::Result<Option<DriverAssignment>> {
        let guard = self.store.lock().unwrap();
        let assignment = guard
            .values()
            .find(|a| a.driver_id.inner() == driver_id.inner() && a.is_active());
        Ok(assignment.cloned())
    }

    async fn save(&self, assignment: &DriverAssignment) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        guard.insert(assignment.id, assignment.clone());
        Ok(())
    }

    async fn cancel_active_for_driver(&self, tenant_id: Uuid, driver_id: &DriverId) -> anyhow::Result<bool> {
        let mut guard = self.store.lock().unwrap();
        if let Some(assignment) = guard.values_mut().find(|a| a.tenant_id.inner() == tenant_id && a.driver_id.inner() == driver_id.inner() && a.is_active()) {
            assignment.cancel().ok();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn cancel_active_for_route(&self, _tenant_id: Uuid, _route_id: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn find_route_for_outcome(
        &self,
        _tenant_id: Uuid,
        _task_id: Option<Uuid>,
        _shipment_id: Option<Uuid>,
    ) -> anyhow::Result<Option<Uuid>> {
        Ok(None)
    }

    async fn close_if_finished(&self, _tenant_id: Uuid, _route_id: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn close_finished_assignments(&self, _limit: i64) -> anyhow::Result<u64> {
        Ok(0)
    }

    async fn save_with_expected_tasks(&self, assignment: &DriverAssignment, _shipment_id: Uuid, _expected: i32) -> anyhow::Result<()> {
        self.save(assignment).await
    }
}

/// In-memory driver availability repository.
/// The `drivers` vec is injected at construction time so each test can
/// control the pool of available drivers.
#[derive(Default, Clone)]
struct MockDriverAvailRepo {
    drivers: Arc<Mutex<Vec<AvailableDriver>>>,
    /// user_id -> marketplace view of the driver (tenant, carrier, active).
    marketplace: Arc<Mutex<HashMap<Uuid, logisticos_dispatch::domain::repositories::MarketplaceDriverRow>>>,
    /// driver id -> tenant of dispatch's own driver profile.
    profiles: Arc<Mutex<HashMap<Uuid, Uuid>>>,
}

impl MockDriverAvailRepo {
    fn with_drivers(drivers: Vec<AvailableDriver>) -> Self {
        Self {
            drivers: Arc::new(Mutex::new(drivers)),
            marketplace: Arc::default(),
            profiles: Arc::default(),
        }
    }
}

#[async_trait]
impl DriverAvailabilityRepository for MockDriverAvailRepo {
    async fn find_available_near(
        &self,
        _tenant_id: &TenantId,
        coords: Coordinates,
        radius_km: f64,
    ) -> anyhow::Result<Vec<AvailableDriver>> {
        let guard = self.drivers.lock().unwrap();
        let nearby = guard
            .iter()
            .filter(|d| d.location.distance_km(&coords) <= radius_km)
            .cloned()
            .collect();
        Ok(nearby)
    }

    async fn gig_rate_cents(&self, _driver_id: &DriverId) -> anyhow::Result<Option<i64>> {
        // Mock fleet is full-time — no payout snapshot.
        Ok(None)
    }

    async fn carrier_id(&self, driver_id: &DriverId) -> anyhow::Result<Option<Uuid>> {
        Ok(self.drivers.lock().unwrap().iter().find(|d| &d.driver_id == driver_id).and_then(|d| d.carrier_id))
    }

    async fn marketplace_driver(
        &self,
        driver_id: &DriverId,
    ) -> anyhow::Result<Option<logisticos_dispatch::domain::repositories::MarketplaceDriverRow>> {
        Ok(self.marketplace.lock().unwrap().get(&driver_id.inner()).cloned())
    }

    async fn profile_tenant(&self, driver_id: &DriverId) -> anyhow::Result<Option<Uuid>> {
        Ok(self.profiles.lock().unwrap().get(&driver_id.inner()).copied())
    }
}

// ---------------------------------------------------------------------------
// Mock repositories — dispatch queue and driver profiles
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct MockDispatchQueueRepo {
    store: Arc<Mutex<HashMap<Uuid, DispatchQueueRow>>>,
    /// shipment_id → drivers who dropped it.
    dropped: Arc<Mutex<HashMap<Uuid, Vec<Uuid>>>>,
    /// shipment_id → assignment id recorded by a marketplace claim.
    assignments: Arc<Mutex<HashMap<Uuid, Uuid>>>,
    /// Test hook: when set, the next marketplace claim LOSES to a concurrent
    /// winner that has fully finished (row dispatched, assignment saved).
    race_winner: Arc<Mutex<Option<(MockAssignmentRepo, DriverAssignment)>>>,
    /// Scripted answer of the ended-booking release.
    ended: Arc<Mutex<Option<logisticos_dispatch::infrastructure::db::EndedRelease>>>,
    can_end: Arc<Mutex<Option<logisticos_dispatch::infrastructure::db::CanEnd>>>,
}

#[async_trait]
impl DispatchQueueRepository for MockDispatchQueueRepo {
    async fn can_end_marketplace_booking(
        &self, _t: Uuid, _s: Uuid, _b: Uuid,
    ) -> anyhow::Result<logisticos_dispatch::infrastructure::db::CanEnd> {
        Ok(self.can_end.lock().unwrap().unwrap_or(logisticos_dispatch::infrastructure::db::CanEnd::Clear))
    }

    async fn release_ended_marketplace_booking(
        &self, _t: Uuid, _s: Uuid, _b: Uuid,
    ) -> anyhow::Result<logisticos_dispatch::infrastructure::db::EndedRelease> {
        Ok(self.ended.lock().unwrap().unwrap_or(logisticos_dispatch::infrastructure::db::EndedRelease::NothingHeld))
    }

    async fn dropped_drivers(&self, shipment_id: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(self.dropped.lock().unwrap().get(&shipment_id).cloned().unwrap_or_default())
    }

    async fn upsert(&self, row: &DispatchQueueRow) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        guard.insert(row.shipment_id, row.clone());
        Ok(())
    }

    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<DispatchQueueRow>> {
        let guard = self.store.lock().unwrap();
        Ok(guard.get(&shipment_id).cloned())
    }

    async fn list_pending(&self, tenant_id: Uuid) -> anyhow::Result<Vec<DispatchQueueRow>> {
        self.list_by_status(tenant_id, Some("pending")).await
    }

    async fn list_by_status(
        &self,
        tenant_id: Uuid,
        status: Option<&str>,
    ) -> anyhow::Result<Vec<DispatchQueueRow>> {
        let guard = self.store.lock().unwrap();
        let rows = guard
            .values()
            .filter(|r| {
                r.tenant_id == tenant_id
                    && status.is_none_or(|s| r.status == s)
            })
            .cloned()
            .collect();
        Ok(rows)
    }

    async fn mark_dispatched(&self, shipment_id: Uuid) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        if let Some(row) = guard.get_mut(&shipment_id) {
            row.status = "dispatched".to_string();
            Ok(())
        } else {
            anyhow::bail!("mark_dispatched: shipment_id {} not found in mock", shipment_id)
        }
    }

    async fn claim_for_dispatch(&self, shipment_id: Uuid) -> anyhow::Result<bool> {
        let mut guard = self.store.lock().unwrap();
        match guard.get_mut(&shipment_id) {
            Some(row) if row.status == "pending" => {
                row.status = "dispatched".to_string();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn record_failed_attempt(&self, shipment_id: Uuid, error: &str) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        if let Some(row) = guard.get_mut(&shipment_id) {
            row.auto_dispatch_attempts += 1;
            row.last_dispatch_error = Some(error.to_owned());
            row.last_attempt_at = Some(chrono::Utc::now());
        }
        Ok(())
    }

    async fn reset_to_pending(&self, shipment_id: Uuid) -> anyhow::Result<()> {
        let mut guard = self.store.lock().unwrap();
        if let Some(row) = guard.get_mut(&shipment_id) {
            row.status = "pending".to_string();
            Ok(())
        } else {
            anyhow::bail!("reset_to_pending: shipment_id {} not found in mock", shipment_id)
        }
    }

    async fn cancel_dispatch(&self, shipment_id: Uuid, tenant_id: Uuid, _cause: ReleaseCause) -> anyhow::Result<CancelOutcome> {
        let mut guard = self.store.lock().unwrap();
        if let Some(row) = guard.get_mut(&shipment_id) {
            if row.tenant_id == tenant_id && row.status == "dispatched" {
                row.status = "pending".to_string();
                row.dispatched_at = None;
                return Ok(CancelOutcome::Released(Vec::new()));
            }
        }
        Ok(CancelOutcome::NotDispatched)
    }

    async fn list_all_pending(&self) -> anyhow::Result<Vec<DispatchQueueRow>> {
        let guard = self.store.lock().unwrap();
        let rows = guard
            .values()
            .filter(|r| r.status == "pending")
            .cloned()
            .collect();
        Ok(rows)
    }

    async fn claim_held_for_marketplace(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<bool> {
        let mut guard = self.store.lock().unwrap();
        if let Some((repo, winner)) = self.race_winner.lock().unwrap().take() {
            if let Some(row) = guard.get_mut(&shipment_id) {
                row.status = "dispatched".to_string();
            }
            self.assignments.lock().unwrap().insert(shipment_id, winner.id);
            repo.store.lock().unwrap().insert(winner.id, winner);
            return Ok(false);
        }
        match guard.get_mut(&shipment_id) {
            Some(row)
                if row.tenant_id == tenant_id
                    && row.status == "held"
                    && row.marketplace_booking_id == Some(booking_id) =>
            {
                row.status = "dispatched".to_string();
                self.assignments.lock().unwrap().insert(shipment_id, assignment_id);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn revert_marketplace_claim(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<bool> {
        let mut guard = self.store.lock().unwrap();
        match guard.get_mut(&shipment_id) {
            Some(row)
                if row.tenant_id == tenant_id
                    && row.status == "dispatched"
                    && row.marketplace_booking_id == Some(booking_id) =>
            {
                row.status = "held".to_string();
                self.assignments.lock().unwrap().remove(&shipment_id);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn marketplace_assignment_id(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let guard = self.store.lock().unwrap();
        Ok(match guard.get(&shipment_id) {
            Some(r) if r.tenant_id == tenant_id
                && r.status == "dispatched"
                && r.marketplace_booking_id == Some(booking_id) =>
                self.assignments.lock().unwrap().get(&shipment_id).copied(),
            _ => None,
        })
    }
}

#[derive(Default, Clone)]
struct MockDriverProfilesRepo;

#[async_trait]
impl DriverProfilesRepository for MockDriverProfilesRepo {
    async fn upsert(&self, _row: &DriverProfileRow) -> anyhow::Result<()> {
        Ok(())
    }

    async fn list_by_tenant(&self, _tenant_id: Uuid) -> anyhow::Result<Vec<DriverProfileRow>> {
        Ok(vec![])
    }
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

const TEST_JWT_SECRET: &str = "test-secret-for-integration-tests-must-be-long-enough";
const TEST_TENANT_ID: Uuid = Uuid::from_u128(0x_dead_beef_0000_0000_0000_0000_0000_0001);

/// Mint a HS256 JWT for the given user_id with admin permissions.
fn mint_jwt_token(user_id: Uuid, permissions: Vec<String>) -> String {
    mint_jwt_with_roles(user_id, &["admin"], permissions)
}

fn mint_jwt_with_roles(user_id: Uuid, roles: &[&str], permissions: Vec<String>) -> String {
    let jwt = JwtService::new(TEST_JWT_SECRET, 3600, 86400);
    let claims = Claims::new(
        user_id,
        TEST_TENANT_ID,
        "test-tenant".to_owned(),
        "business".to_owned(),
        "test@logisticos.io".to_owned(),
        roles.iter().map(|r| (*r).to_owned()).collect(),
        permissions,
        3600,
    );
    jwt.issue_access_token(claims)
        .expect("test JWT must be mintable")
}

/// Convenience: mint a token with all dispatch permissions.
fn dispatcher_token(user_id: Uuid) -> String {
    mint_jwt_token(
        user_id,
        vec![
            permissions::DISPATCH_ASSIGN.to_owned(),
            permissions::DISPATCH_VIEW.to_owned(),
            permissions::DISPATCH_REROUTE.to_owned(),
        ],
    )
}

/// A token carrying exactly what identity grants these roles.
fn role_token(user_id: Uuid, roles: &[&str]) -> String {
    let permissions = roles
        .iter()
        .flat_map(|r| logisticos_auth::rbac::default_permissions_for_role(r))
        .map(str::to_owned)
        .collect();
    mint_jwt_with_roles(user_id, roles, permissions)
}

/// Convenience: mint a token for a driver.
fn driver_token(driver_id: Uuid) -> String {
    role_token(driver_id, &["driver"])
}

/// Build a test `Router` wired up to the provided mock repositories.
fn build_test_app(
    route_repo: MockRouteRepo,
    assignment_repo: MockAssignmentRepo,
    avail_repo: MockDriverAvailRepo,
) -> Router {
    build_test_app_with_queue(
        route_repo,
        assignment_repo,
        avail_repo,
        MockDispatchQueueRepo::default(),
    )
}

/// Build a test `Router` with a custom dispatch queue (for quick_dispatch tests).
fn build_test_app_with_queue(
    route_repo: MockRouteRepo,
    assignment_repo: MockAssignmentRepo,
    avail_repo: MockDriverAvailRepo,
    queue_repo: MockDispatchQueueRepo,
) -> Router {
    let jwt = Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400));
    let kafka = create_noop_kafka();
    let queue_arc: Arc<dyn DispatchQueueRepository> = Arc::new(queue_repo);
    let profiles_arc: Arc<dyn DriverProfilesRepository> = Arc::new(MockDriverProfilesRepo);
    let avail_arc: Arc<dyn DriverAvailabilityRepository> = Arc::new(avail_repo);

    let dispatch_service = Arc::new(DriverAssignmentService::new(
        Arc::new(route_repo) as _,
        Arc::new(assignment_repo.clone()) as _,
        Arc::clone(&avail_arc),
        Arc::clone(&kafka),
        None,               // compliance_cache: None = always assignable in tests
        Arc::clone(&queue_arc),
    ));

    // OfferService takes a concrete Pg repo; a lazy pool never connects and
    // the offer endpoints are not exercised by these mock-backed tests.
    let offer_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
        .expect("lazy pool construction is infallible");
    let offer_service = Arc::new(OfferService::new(
        Arc::new(PgTaskOfferRepository::new(offer_pool)),
        Arc::clone(&queue_arc),
        avail_arc,
        kafka,
        None,
    ));

    let state = Arc::new(AppState {
        home: None,
        partner: None,
        dispatch_service,
        offer_service,
        jwt,
        queue_repo:   queue_arc,
        drivers_repo: profiles_arc,
    });
    router(state)
}

/// Build a test app with empty repositories and a configurable driver pool.
fn build_app_with_drivers(drivers: Vec<AvailableDriver>) -> Router {
    build_test_app(
        MockRouteRepo::default(),
        MockAssignmentRepo::default(),
        MockDriverAvailRepo::with_drivers(drivers),
    )
}

/// Build a `Route` fixture in `Planned` status with one stop.
fn planned_route_with_stop(tenant_id: Uuid, driver_id: Uuid, vehicle_id: Uuid) -> Route {
    let stop = DeliveryStop {
        sequence: 1,
        shipment_id: Uuid::new_v4(),
        address: logisticos_types::Address {
            line1: "123 Test St".to_owned(),
            line2: None,
            barangay: None,
            city: "Manila".to_owned(),
            province: "Metro Manila".to_owned(),
            postal_code: "1000".to_owned(),
            country_code: "PH".to_owned(),
            coordinates: Some(Coordinates { lat: 14.5995, lng: 120.9842 }),
        },
        time_window_start: None,
        time_window_end: None,
        estimated_arrival: None,
        actual_arrival: None,
        stop_type: StopType::Delivery,
    };
    Route {
        id: RouteId::new(),
        tenant_id: TenantId::from_uuid(tenant_id),
        driver_id: DriverId::from_uuid(driver_id),
        vehicle_id: VehicleId::from_uuid(vehicle_id),
        stops: vec![stop],
        status: RouteStatus::Planned,
        total_distance_km: 5.2,
        estimated_duration_minutes: 30,
        created_at: Utc::now(),
        started_at: None,
        completed_at: None,
    }
}

/// Helper: send a request and return the response.
async fn send(app: Router, req: Request<Body>) -> axum::response::Response {
    app.oneshot(req).await.expect("service call must not fail")
}

/// Helper: build a JSON request.
fn json_request(method: Method, uri: &str, body: serde_json::Value, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", token))
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

/// Helper: build an empty-body authenticated request.
fn auth_request(method: Method, uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap()
}

/// Deserialise the response body to `serde_json::Value`.
async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("response body must be readable");
    serde_json::from_slice(&bytes).expect("response body must be valid JSON")
}

// ===========================================================================
// Tests: Route creation  (POST /v1/routes)
// ===========================================================================

mod route_creation {
    use super::*;

    #[tokio::test]
    async fn create_route_returns_201_with_route_id() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let app = build_app_with_drivers(vec![]);

        let body = serde_json::json!({
            "driver_id":    driver_id,
            "vehicle_id":   vehicle_id,
            "shipment_ids": []
        });

        let resp = send(
            app,
            json_request(Method::POST, "/v1/routes", body, &token),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK); // handler returns 200 with JSON data
        let json = body_json(resp).await;
        let route_id = json["data"]["route_id"].as_str().expect("route_id must be present");
        Uuid::parse_str(route_id).expect("route_id must be a valid UUID");
        assert_eq!(json["data"]["status"], "planned");
    }

    #[tokio::test]
    async fn create_route_conflicts_when_driver_has_active_route() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        // Pre-seed an active route for this driver.
        let route_repo = MockRouteRepo::default();
        let existing = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        {
            let mut guard = route_repo.store.lock().unwrap();
            guard.insert(existing.id.inner(), existing);
        }

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let body = serde_json::json!({
            "driver_id":    driver_id,
            "vehicle_id":   vehicle_id,
            "shipment_ids": []
        });

        let resp = send(
            app,
            json_request(Method::POST, "/v1/routes", body, &token),
        )
        .await;

        // BusinessRule error → 422 (UNPROCESSABLE_ENTITY) per AppError mapping.
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "BUSINESS_RULE_VIOLATION");
    }

    #[tokio::test]
    async fn create_route_requires_auth() {
        let app = build_app_with_drivers(vec![]);

        let body = serde_json::json!({
            "driver_id":    Uuid::new_v4(),
            "vehicle_id":   Uuid::new_v4(),
            "shipment_ids": []
        });

        let resp = send(
            app,
            Request::builder()
                .method(Method::POST)
                .uri("/v1/routes")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}

// ===========================================================================
// Tests: Driver auto-assignment  (POST /v1/routes/:id/assign)
// ===========================================================================

mod auto_assign {
    use super::*;

    /// Creates a route in the route_repo and returns the repo + route_id.
    fn seeded_route_repo(
        driver_id: Uuid,
        vehicle_id: Uuid,
    ) -> (MockRouteRepo, Uuid) {
        let repo = MockRouteRepo::default();
        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        let route_id = route.id.inner();
        {
            let mut guard = repo.store.lock().unwrap();
            guard.insert(route_id, route);
        }
        (repo, route_id)
    }

    #[tokio::test]
    async fn assigns_nearest_available_driver_within_25km() {
        let vehicle_id = Uuid::new_v4();
        let route_driver = Uuid::new_v4(); // the driver already assigned to the route fixture
        let available_driver_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let (route_repo, route_id) = seeded_route_repo(route_driver, vehicle_id);

        // Place an available driver 5km from Manila (14.5995, 120.9842)
        let drivers = vec![AvailableDriver {
            driver_id: DriverId::from_uuid(available_driver_id),
            name: "Juan Dela Cruz".to_owned(),
            distance_km: 5.0,
            location: Coordinates { lat: 14.6400, lng: 120.9900 },
            active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
        }];

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(drivers),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(
            json["data"]["driver_id"].as_str().unwrap(),
            available_driver_id.to_string()
        );
        assert!(json["data"]["assignment_id"].as_str().is_some());
        assert_eq!(json["data"]["status"], "pending");
    }

    #[tokio::test]
    async fn returns_422_when_no_drivers_in_radius() {
        let vehicle_id = Uuid::new_v4();
        let route_driver = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let (route_repo, route_id) = seeded_route_repo(route_driver, vehicle_id);

        // Place the only driver well outside 25km radius.
        let drivers = vec![AvailableDriver {
            driver_id: DriverId::from_uuid(Uuid::new_v4()),
            name: "Far Driver".to_owned(),
            distance_km: 50.0,
            location: Coordinates { lat: 15.5000, lng: 120.9842 }, // ~100km north
            active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
        }];

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(drivers),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "BUSINESS_RULE_VIOLATION");
    }

    #[tokio::test]
    async fn returns_404_for_nonexistent_route() {
        let token = dispatcher_token(Uuid::new_v4());
        let nonexistent_id = Uuid::new_v4();

        let app = build_app_with_drivers(vec![]);

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{nonexistent_id}/assign"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn selects_closest_when_multiple_drivers_available() {
        let vehicle_id = Uuid::new_v4();
        let route_driver = Uuid::new_v4();
        let close_driver_id = Uuid::new_v4();
        let far_driver_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let (route_repo, route_id) = seeded_route_repo(route_driver, vehicle_id);

        // Scoring formula: distance_km * 0.7 + stop_load * 0.3
        // close: 2.0 * 0.7 + 0 * 0.3 = 1.4  (wins)
        // far:   8.0 * 0.7 + 0 * 0.3 = 5.6
        let drivers = vec![
            AvailableDriver {
                driver_id: DriverId::from_uuid(far_driver_id),
                name: "Far Driver".to_owned(),
                distance_km: 8.0,
                location: Coordinates { lat: 14.6700, lng: 120.9842 },
                active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
            },
            AvailableDriver {
                driver_id: DriverId::from_uuid(close_driver_id),
                name: "Close Driver".to_owned(),
                distance_km: 2.0,
                location: Coordinates { lat: 14.6100, lng: 120.9842 },
                active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
            },
        ];

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(drivers),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(
            json["data"]["driver_id"].as_str().unwrap(),
            close_driver_id.to_string()
        );
    }

    #[tokio::test]
    async fn honours_preferred_driver_id() {
        let vehicle_id = Uuid::new_v4();
        let route_driver = Uuid::new_v4();
        let preferred_driver_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let (route_repo, route_id) = seeded_route_repo(route_driver, vehicle_id);

        // Only the preferred driver is in the pool; they are within radius.
        let drivers = vec![AvailableDriver {
            driver_id: DriverId::from_uuid(preferred_driver_id),
            name: "Preferred Driver".to_owned(),
            distance_km: 3.0,
            location: Coordinates { lat: 14.6200, lng: 120.9842 },
            active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
        }];

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(drivers),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({ "preferred_driver_id": preferred_driver_id }),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(
            json["data"]["driver_id"].as_str().unwrap(),
            preferred_driver_id.to_string()
        );
    }
}

// ===========================================================================
// Tests: Route status transitions
// ===========================================================================

mod route_status_transitions {
    use super::*;


    // -----------------------------------------------------------------------
    // Accept assignment → route InProgress
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn accept_assignment_transitions_route_to_in_progress() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token_driver = driver_token(driver_id);

        let route_repo = MockRouteRepo::default();
        let assignment_repo = MockAssignmentRepo::default();

        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        let route_id = route.id.inner();
        {
            route_repo.store.lock().unwrap().insert(route_id, route.clone());
        }

        let assignment = DriverAssignment::new(
            TenantId::from_uuid(TEST_TENANT_ID),
            DriverId::from_uuid(driver_id),
            route.id.clone(),
        );
        let assignment_id = assignment.id;
        {
            assignment_repo.store.lock().unwrap().insert(assignment_id, assignment);
        }

        let app = build_test_app(
            route_repo.clone(),
            assignment_repo.clone(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            auth_request(Method::PUT, &format!("/v1/assignments/{assignment_id}/accept"), &token_driver),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Verify route status changed to InProgress in the repo.
        let guard = route_repo.store.lock().unwrap();
        let updated_route = guard.get(&route_id).unwrap();
        assert_eq!(updated_route.status, RouteStatus::InProgress);
        assert!(updated_route.started_at.is_some());
    }

    #[tokio::test]
    async fn accept_returns_404_for_nonexistent_assignment() {
        let driver_id = Uuid::new_v4();
        let token = driver_token(driver_id);
        let nonexistent_id = Uuid::new_v4();

        let app = build_test_app(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            auth_request(
                Method::PUT,
                &format!("/v1/assignments/{nonexistent_id}/accept"),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn accept_twice_returns_422() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = driver_token(driver_id);

        let route_repo = MockRouteRepo::default();
        let assignment_repo = MockAssignmentRepo::default();

        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        let route_id = route.id.inner();
        route_repo.store.lock().unwrap().insert(route_id, route.clone());

        // Already accepted assignment.
        let mut assignment = DriverAssignment::new(
            TenantId::from_uuid(TEST_TENANT_ID),
            DriverId::from_uuid(driver_id),
            route.id.clone(),
        );
        assignment.accept().unwrap();
        let assignment_id = assignment.id;
        assignment_repo.store.lock().unwrap().insert(assignment_id, assignment);

        let app = build_test_app(route_repo, assignment_repo, MockDriverAvailRepo::default());

        let resp = send(
            app,
            auth_request(
                Method::PUT,
                &format!("/v1/assignments/{assignment_id}/accept"),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "BUSINESS_RULE_VIOLATION");
    }

    // -----------------------------------------------------------------------
    // Reject assignment
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn reject_assignment_stores_rejection_reason() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = driver_token(driver_id);

        let route_repo = MockRouteRepo::default();
        let assignment_repo = MockAssignmentRepo::default();

        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        route_repo.store.lock().unwrap().insert(route.id.inner(), route.clone());

        let assignment = DriverAssignment::new(
            TenantId::from_uuid(TEST_TENANT_ID),
            DriverId::from_uuid(driver_id),
            route.id,
        );
        let assignment_id = assignment.id;
        assignment_repo.store.lock().unwrap().insert(assignment_id, assignment);

        let app = build_test_app(
            route_repo,
            assignment_repo.clone(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            json_request(
                Method::PUT,
                &format!("/v1/assignments/{assignment_id}/reject"),
                serde_json::json!({ "reason": "Fuel issue" }),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Verify assignment status is Rejected and reason is stored.
        let guard = assignment_repo.store.lock().unwrap();
        let updated = guard.get(&assignment_id).unwrap();
        assert_eq!(updated.status, AssignmentStatus::Rejected);
        assert_eq!(
            updated.rejection_reason.as_deref(),
            Some("Fuel issue")
        );
    }

    #[tokio::test]
    async fn reject_returns_404_for_nonexistent_assignment() {
        let driver_id = Uuid::new_v4();
        let token = driver_token(driver_id);

        let app = build_test_app(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            json_request(
                Method::PUT,
                &format!("/v1/assignments/{}/reject", Uuid::new_v4()),
                serde_json::json!({ "reason": "Too far" }),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn reject_by_wrong_driver_returns_403() {
        let driver_id = Uuid::new_v4();
        let other_driver_id = Uuid::new_v4(); // impersonator
        let vehicle_id = Uuid::new_v4();
        let token = driver_token(other_driver_id); // token for a different driver

        let route_repo = MockRouteRepo::default();
        let assignment_repo = MockAssignmentRepo::default();

        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        route_repo.store.lock().unwrap().insert(route.id.inner(), route.clone());

        let assignment = DriverAssignment::new(
            TenantId::from_uuid(TEST_TENANT_ID),
            DriverId::from_uuid(driver_id),
            route.id,
        );
        let assignment_id = assignment.id;
        assignment_repo.store.lock().unwrap().insert(assignment_id, assignment);

        let app = build_test_app(route_repo, assignment_repo, MockDriverAvailRepo::default());

        let resp = send(
            app,
            json_request(
                Method::PUT,
                &format!("/v1/assignments/{assignment_id}/reject"),
                serde_json::json!({ "reason": "Impersonation attempt" }),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // -----------------------------------------------------------------------
    // Reject → auto-re-assign: after rejection a new assignment should be
    // creatable for a different driver (business contract check).
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn after_rejection_new_assignment_can_be_created() {
        let driver_id = Uuid::new_v4();
        let second_driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let dispatcher_token = dispatcher_token(Uuid::new_v4());
        let driver_token = driver_token(driver_id);

        let route_repo = MockRouteRepo::default();
        let assignment_repo = MockAssignmentRepo::default();

        // Planned route with one stop.
        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        let route_id = route.id.inner();
        route_repo.store.lock().unwrap().insert(route_id, route.clone());

        // Original assignment for driver_id.
        let original_assignment = DriverAssignment::new(
            TenantId::from_uuid(TEST_TENANT_ID),
            DriverId::from_uuid(driver_id),
            route.id.clone(),
        );
        let original_assignment_id = original_assignment.id;
        assignment_repo.store.lock().unwrap().insert(original_assignment_id, original_assignment);

        // Second available driver is nearby.
        let avail_repo = MockDriverAvailRepo::with_drivers(vec![AvailableDriver {
            driver_id: DriverId::from_uuid(second_driver_id),
            name: "Second Driver".to_owned(),
            distance_km: 4.0,
            location: Coordinates { lat: 14.6200, lng: 120.9842 },
            active_stop_count: 0,
            vehicle_type: None,
            carrier_id:        None,
        }]);

        let app = build_test_app(route_repo.clone(), assignment_repo.clone(), avail_repo);

        // Step 1: Driver rejects the assignment.
        let reject_resp = send(
            app.clone(),
            json_request(
                Method::PUT,
                &format!("/v1/assignments/{original_assignment_id}/reject"),
                serde_json::json!({ "reason": "Vehicle breakdown" }),
                &driver_token,
            ),
        )
        .await;
        assert_eq!(reject_resp.status(), StatusCode::NO_CONTENT);

        // Step 2: Dispatcher triggers a new auto-assignment for the same route.
        let reassign_resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({}),
                &dispatcher_token,
            ),
        )
        .await;
        assert_eq!(reassign_resp.status(), StatusCode::OK);
        let json = body_json(reassign_resp).await;
        let new_driver = json["data"]["driver_id"].as_str().unwrap();
        assert_eq!(new_driver, second_driver_id.to_string());
    }
}

// ===========================================================================
// Tests: List routes  (GET /v1/routes)
// ===========================================================================

mod list_routes {
    use super::*;

    #[tokio::test]
    async fn returns_routes_for_calling_tenant() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let route_repo = MockRouteRepo::default();
        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        {
            route_repo.store.lock().unwrap().insert(route.id.inner(), route);
        }

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(app, auth_request(Method::GET, "/v1/routes", &token)).await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        let routes = json["data"].as_array().expect("data must be an array");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["status"], "Planned");
    }

    #[tokio::test]
    async fn returns_empty_list_when_no_routes() {
        let token = dispatcher_token(Uuid::new_v4());
        let app = build_app_with_drivers(vec![]);

        let resp = send(app, auth_request(Method::GET, "/v1/routes", &token)).await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        let routes = json["data"].as_array().expect("data must be an array");
        assert!(routes.is_empty());
    }

    #[tokio::test]
    async fn returns_401_without_token() {
        let app = build_app_with_drivers(vec![]);

        let resp = send(
            app,
            Request::builder()
                .method(Method::GET)
                .uri("/v1/routes")
                .body(Body::empty())
                .unwrap(),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}

// ===========================================================================
// Tests: Get single route  (GET /v1/routes/:id)
// ===========================================================================

mod get_route {
    use super::*;

    #[tokio::test]
    async fn returns_route_by_id() {
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4());

        let route_repo = MockRouteRepo::default();
        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, vehicle_id);
        let route_id = route.id.inner();
        {
            route_repo.store.lock().unwrap().insert(route_id, route);
        }

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            auth_request(Method::GET, &format!("/v1/routes/{route_id}"), &token),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(
            json["data"]["id"].as_str().unwrap(),
            route_id.to_string()
        );
    }

    #[tokio::test]
    async fn returns_404_for_nonexistent_route() {
        let token = dispatcher_token(Uuid::new_v4());
        let app = build_app_with_drivers(vec![]);
        let fake_id = Uuid::new_v4();

        let resp = send(
            app,
            auth_request(Method::GET, &format!("/v1/routes/{fake_id}"), &token),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn returns_404_for_route_belonging_to_different_tenant() {
        let other_tenant_id = Uuid::new_v4(); // different from TEST_TENANT_ID
        let driver_id = Uuid::new_v4();
        let vehicle_id = Uuid::new_v4();
        let token = dispatcher_token(Uuid::new_v4()); // token has TEST_TENANT_ID

        let route_repo = MockRouteRepo::default();
        let mut route = planned_route_with_stop(other_tenant_id, driver_id, vehicle_id);
        route.tenant_id = TenantId::from_uuid(other_tenant_id);
        let route_id = route.id.inner();
        {
            route_repo.store.lock().unwrap().insert(route_id, route);
        }

        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );

        let resp = send(
            app,
            auth_request(Method::GET, &format!("/v1/routes/{route_id}"), &token),
        )
        .await;

        // Tenant isolation: route exists but belongs to another tenant → 404.
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}

// ===========================================================================
// Tests: Health endpoint  (GET /health)
// ===========================================================================

mod health {
    use super::*;

    #[tokio::test]
    async fn health_returns_200() {
        let app = build_app_with_drivers(vec![]);

        let resp = send(
            app,
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
    }
}

// ===========================================================================
// Tests: Quick dispatch  (POST /v1/queue/:shipment_id/dispatch)
// ===========================================================================

mod quick_dispatch {
    use super::*;
    use logisticos_auth::rbac::permissions;

    pub(super) fn make_queue_item(tenant_id: Uuid, shipment_id: Uuid) -> DispatchQueueRow {
        DispatchQueueRow {
            id:                   Uuid::new_v4(),
            tenant_id,
            shipment_id,
            customer_id:          Uuid::new_v4(),
            customer_name:        "Test Customer".into(),
            customer_phone:       "+63912345678".into(),
            customer_email:       None,
            tracking_number:      None,
            dest_address_line1:   "456 Delivery St".into(),
            dest_city:            "Manila".into(),
            dest_province:        "Metro Manila".into(),
            dest_postal_code:     "1000".into(),
            dest_lat:             Some(14.5995),
            dest_lng:             Some(120.9842),
            origin_address_line1: "123 Pickup Ave".into(),
            origin_city:          "Quezon City".into(),
            origin_province:      "Metro Manila".into(),
            origin_postal_code:   "1100".into(),
            origin_lat:           Some(14.6760),
            origin_lng:           Some(121.0437),
            cod_amount_cents:     None,
            special_instructions: None,
            service_type:         "standard".into(),
            merchant_name:        "Test Merchant".into(),
            delivery_category:    "parcel".into(),
            weight_grams:         1_000,
            status:               "pending".into(),
            auto_dispatch_attempts: 0,
            last_dispatch_error:    None,
            last_attempt_at:        None,
            queued_at:              None,
            dispatched_at:          None,
            marketplace_booking_id: None,
            not_before: None,
            cross_border: false,
            at_hub: false,
            partner_carrier_id: None,
        }
    }

    #[tokio::test]
    async fn dispatches_shipment_with_origin_and_marks_queue_item_dispatched() {
        let shipment_id = Uuid::new_v4();
        let driver_id   = Uuid::new_v4();
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );

        let queue_repo = MockDispatchQueueRepo::default();
        queue_repo.store.lock().unwrap().insert(
            shipment_id,
            make_queue_item(TEST_TENANT_ID, shipment_id),
        );

        let driver = AvailableDriver {
            driver_id:         DriverId::from_uuid(driver_id),
            name:              String::new(),
            location:          Coordinates { lat: 14.60, lng: 120.98 },
            active_stop_count: 0,
            vehicle_type:      None,
            carrier_id:        None,
            distance_km:       0.5,
        };

        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(vec![driver]),
            queue_repo.clone(),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/queue/{shipment_id}/dispatch"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert!(json["data"]["assignment_id"].as_str().is_some(), "assignment_id missing");
        assert_eq!(json["data"]["driver_id"].as_str().unwrap(), driver_id.to_string());

        // Queue item must be marked dispatched
        let status = queue_repo.store.lock().unwrap()
            .get(&shipment_id)
            .map(|r| r.status.clone());
        assert_eq!(status, Some("dispatched".into()));
    }

    /// A driver who dropped a shipment is free again and usually still the
    /// nearest. The sweep must not hand it straight back to them.
    #[tokio::test]
    async fn a_driver_who_dropped_the_shipment_is_passed_over() {
        let shipment_id = Uuid::new_v4();
        let dropper     = Uuid::new_v4();
        let next        = Uuid::new_v4();
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );

        let queue_repo = MockDispatchQueueRepo::default();
        queue_repo.store.lock().unwrap().insert(
            shipment_id,
            make_queue_item(TEST_TENANT_ID, shipment_id),
        );
        queue_repo.dropped.lock().unwrap().insert(shipment_id, vec![dropper]);

        let driver = |id: Uuid, distance_km: f64| AvailableDriver {
            driver_id:         DriverId::from_uuid(id),
            name:              String::new(),
            location:          Coordinates { lat: 14.60, lng: 120.98 },
            active_stop_count: 0,
            vehicle_type:      None,
            carrier_id:        None,
            distance_km,
        };

        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(vec![driver(dropper, 0.2), driver(next, 5.0)]),
            queue_repo,
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/queue/{shipment_id}/dispatch"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["data"]["driver_id"].as_str().unwrap(), next.to_string());
    }

    #[tokio::test]
    async fn dispatches_shipment_without_origin_succeeds_delivery_only() {
        let shipment_id = Uuid::new_v4();
        let driver_id   = Uuid::new_v4();
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );

        let queue_repo = MockDispatchQueueRepo::default();
        let mut item = make_queue_item(TEST_TENANT_ID, shipment_id);
        item.origin_address_line1 = String::new();
        item.origin_lat           = None;
        item.origin_lng           = None;
        queue_repo.store.lock().unwrap().insert(shipment_id, item);

        let driver = AvailableDriver {
            driver_id:         DriverId::from_uuid(driver_id),
            name:              String::new(),
            location:          Coordinates { lat: 14.60, lng: 120.98 },
            active_stop_count: 0,
            vehicle_type:      None,
            carrier_id:        None,
            distance_km:       0.5,
        };

        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(vec![driver]),
            queue_repo.clone(),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/queue/{shipment_id}/dispatch"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn returns_404_when_shipment_not_in_queue() {
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );
        let unknown_id = Uuid::new_v4();

        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
            MockDispatchQueueRepo::default(),
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/queue/{unknown_id}/dispatch"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// Another tenant's shipment answers exactly like one that does not exist,
    /// whatever state it is in, and nothing is written.
    #[tokio::test]
    async fn another_tenants_shipment_is_not_found_and_untouched() {
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );

        for status in ["pending", "dispatched"] {
            let shipment_id = Uuid::new_v4();
            let queue_repo = MockDispatchQueueRepo::default();
            let mut item = make_queue_item(Uuid::new_v4(), shipment_id);
            item.status = status.into();
            queue_repo.store.lock().unwrap().insert(shipment_id, item);

            let driver = AvailableDriver {
                driver_id:         DriverId::from_uuid(Uuid::new_v4()),
                name:              String::new(),
                location:          Coordinates { lat: 14.60, lng: 120.98 },
                active_stop_count: 0,
                vehicle_type:      None,
                carrier_id:        None,
                distance_km:       0.5,
            };
            let route_repo = MockRouteRepo::default();
            let assignment_repo = MockAssignmentRepo::default();
            let app = build_test_app_with_queue(
                route_repo.clone(),
                assignment_repo.clone(),
                MockDriverAvailRepo::with_drivers(vec![driver]),
                queue_repo.clone(),
            );

            let resp = send(
                app,
                json_request(
                    Method::POST,
                    &format!("/v1/queue/{shipment_id}/dispatch"),
                    serde_json::json!({}),
                    &token,
                ),
            )
            .await;

            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{status}");
            let json = body_json(resp).await;
            assert_eq!(json["error"]["code"], "NOT_FOUND", "{status}");
            assert_eq!(
                json["error"]["message"],
                format!("Not found: Shipment in dispatch queue with id {shipment_id}"),
                "{status}"
            );
            assert_eq!(queue_repo.store.lock().unwrap()[&shipment_id].status, status);
            assert!(route_repo.store.lock().unwrap().is_empty(), "no route, {status}");
            assert!(assignment_repo.store.lock().unwrap().is_empty(), "no assignment, {status}");
        }
    }

    #[tokio::test]
    async fn returns_422_when_no_driver_available() {
        let shipment_id = Uuid::new_v4();
        let token = mint_jwt_token(
            Uuid::new_v4(),
            vec![permissions::DISPATCH_ASSIGN.to_owned()],
        );

        let queue_repo = MockDispatchQueueRepo::default();
        queue_repo.store.lock().unwrap().insert(
            shipment_id,
            make_queue_item(TEST_TENANT_ID, shipment_id),
        );

        // No drivers in the pool
        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
            queue_repo,
        );

        let resp = send(
            app,
            json_request(
                Method::POST,
                &format!("/v1/queue/{shipment_id}/dispatch"),
                serde_json::json!({}),
                &token,
            ),
        )
        .await;

        // "No available drivers nearby" is a BusinessRule → 422
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

// ---------------------------------------------------------------------------
// Tests: the queue and roster are tenant operations, not a partner's view
//
// A store's rider holds the plain `driver` role, and `driver` holds
// `dispatch:view`. Without a pid check that is enough to read every pending
// parcel and its recipient, and every driver, in the tenant.
// ---------------------------------------------------------------------------

mod partner_scope {
    use super::*;

    /// A driver-role token, optionally bound to a partner (a store's rider).
    fn rider_token(pid: Option<Uuid>) -> String {
        let jwt = JwtService::new(TEST_JWT_SECRET, 3600, 86400);
        let claims = Claims::new(
            Uuid::new_v4(),
            TEST_TENANT_ID,
            "test-tenant".to_owned(),
            "business".to_owned(),
            "rider@logisticos.io".to_owned(),
            vec!["driver".to_owned()],
            vec![permissions::DISPATCH_VIEW.to_owned()],
            3600,
        )
        .with_partner(pid);
        jwt.issue_access_token(claims).expect("mintable")
    }

    #[tokio::test]
    async fn rider_with_pid_gets_403_on_queue() {
        let app = build_app_with_drivers(vec![]);
        let token = rider_token(Some(Uuid::new_v4()));
        let resp = send(app, auth_request(Method::GET, "/v1/queue", &token)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn rider_with_pid_gets_403_on_dispatch_drivers() {
        let app = build_app_with_drivers(vec![]);
        let token = rider_token(Some(Uuid::new_v4()));
        let resp = send(app, auth_request(Method::GET, "/v1/drivers", &token)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }


    #[tokio::test]
    async fn dispatcher_keeps_queue_and_roster_access() {
        let token = dispatcher_token(Uuid::new_v4());
        for uri in ["/v1/queue", "/v1/drivers"] {
            let resp = send(build_app_with_drivers(vec![]), auth_request(Method::GET, uri, &token)).await;
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        }
    }
}

// ---------------------------------------------------------------------------
// A token that is only a driver reads its own work, not the tenant's.
// ---------------------------------------------------------------------------

mod driver_only {
    use super::*;

    fn app_with_route(driver_id: Uuid) -> (Router, Uuid) {
        let route_repo = MockRouteRepo::default();
        let route = planned_route_with_stop(TEST_TENANT_ID, driver_id, Uuid::new_v4());
        let route_id = route.id.inner();
        route_repo.store.lock().unwrap().insert(route_id, route);
        let app = build_test_app(
            route_repo,
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::default(),
        );
        (app, route_id)
    }

    async fn get(app: Router, uri: &str, token: &str) -> StatusCode {
        send(app, auth_request(Method::GET, uri, token)).await.status()
    }

    #[tokio::test]
    async fn is_refused_the_tenant_wide_lists() {
        let token = driver_token(Uuid::new_v4());
        for uri in ["/v1/queue", "/v1/queue?status=all", "/v1/drivers", "/v1/routes"] {
            let status = get(build_app_with_drivers(vec![]), uri, &token).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
    }

    #[tokio::test]
    async fn reads_its_own_route() {
        let me = Uuid::new_v4();
        let (app, route_id) = app_with_route(me);
        let status = get(app, &format!("/v1/routes/{route_id}"), &driver_token(me)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn does_not_find_another_drivers_route() {
        let (app, route_id) = app_with_route(Uuid::new_v4());
        let token = driver_token(Uuid::new_v4());
        let status = get(app, &format!("/v1/routes/{route_id}"), &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn office_roles_keep_every_read() {
        let office: [&[&str]; 6] = [
            &["admin"],
            &["tenant_admin"],
            &["dispatcher"],
            &["readonly"],
            &["driver", "dispatcher"],
            &["driver", "readonly"],
        ];
        for roles in office {
            let token = role_token(Uuid::new_v4(), roles);
            for uri in ["/v1/queue", "/v1/drivers", "/v1/routes"] {
                let status = get(build_app_with_drivers(vec![]), uri, &token).await;
                assert_eq!(status, StatusCode::OK, "{roles:?} {uri}");
            }
            let (app, id) = app_with_route(Uuid::new_v4());
            let status = get(app, &format!("/v1/routes/{id}"), &token).await;
            assert_eq!(status, StatusCode::OK, "{roles:?} route");
        }
    }
}

// ---------------------------------------------------------------------------
// Marketplace internal assign — service level
// ---------------------------------------------------------------------------

mod marketplace_assign {
    use super::*;
    use logisticos_dispatch::application::{
        commands::MarketplaceDispatchRequest,
        services::{MarketplaceAssignError, MarketplaceRefusal},
    };
    use logisticos_dispatch::domain::repositories::MarketplaceDriverRow;
    use rdkafka::consumer::{BaseConsumer, Consumer};
    use rdkafka::{ClientConfig, Message};

    const OTHER_TENANT: Uuid = Uuid::from_u128(0x_dead_beef_0000_0000_0000_0000_0000_0002);

    struct Fixture {
        svc: DriverAssignmentService,
        queue: MockDispatchQueueRepo,
        assignments: MockAssignmentRepo,
        avail: MockDriverAvailRepo,
        brokers: String,
        req: MarketplaceDispatchRequest,
    }

    fn held_row(tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> DispatchQueueRow {
        DispatchQueueRow {
            id: Uuid::new_v4(),
            tenant_id,
            shipment_id,
            customer_id: Uuid::new_v4(),
            customer_name: "Test Customer".into(),
            customer_phone: "+63912345678".into(),
            customer_email: None,
            tracking_number: Some("CM-PH1-T0000001X".into()),
            dest_address_line1: "456 Delivery St".into(),
            dest_city: "Manila".into(),
            dest_province: "Metro Manila".into(),
            dest_postal_code: "1000".into(),
            dest_lat: Some(14.5995),
            dest_lng: Some(120.9842),
            origin_address_line1: "123 Pickup Ave".into(),
            origin_city: "Quezon City".into(),
            origin_province: "Metro Manila".into(),
            origin_postal_code: "1100".into(),
            origin_lat: Some(14.6760),
            origin_lng: Some(121.0437),
            cod_amount_cents: None,
            special_instructions: None,
            service_type: "standard".into(),
            merchant_name: "Test Merchant".into(),
            delivery_category: "truck".into(),
            weight_grams: 500_000,
            status: "held".into(),
            auto_dispatch_attempts: 0,
            last_dispatch_error: None,
            last_attempt_at: None,
            queued_at: None,
            dispatched_at: None,
            marketplace_booking_id: Some(booking_id),
            not_before: None,
            cross_border: false,
            at_hub: false,
            partner_carrier_id: None,
        }
    }

    fn fixture() -> Fixture {
        let tenant = TEST_TENANT_ID;
        let (shipment_id, booking_id, carrier_id, driver_id) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

        let cluster = rdkafka::mocking::MockCluster::new(1).expect("mock kafka cluster");
        let brokers = cluster.bootstrap_servers();
        Box::leak(Box::new(cluster));
        let kafka = Arc::new(logisticos_events::producer::KafkaProducer::new(&brokers).expect("producer"));

        let queue = MockDispatchQueueRepo::default();
        queue.store.lock().unwrap().insert(shipment_id, held_row(tenant, shipment_id, booking_id));
        let assignments = MockAssignmentRepo::default();
        let avail = MockDriverAvailRepo::default();
        avail.marketplace.lock().unwrap().insert(
            driver_id,
            MarketplaceDriverRow { tenant_id: tenant, carrier_id: Some(carrier_id), is_active: true },
        );

        let svc = DriverAssignmentService::new(
            Arc::new(MockRouteRepo::default()) as _,
            Arc::new(assignments.clone()) as _,
            Arc::new(avail.clone()) as _,
            kafka,
            None,
            Arc::new(queue.clone()) as _,
        );
        let req = MarketplaceDispatchRequest {
            tenant_id: tenant,
            shipment_id,
            booking_id,
            carrier_id: Some(carrier_id),
            driver_id: Some(driver_id),
            include_dispatched: false,
        };
        Fixture { svc, queue, assignments, avail, brokers, req }
    }

    fn tenant() -> TenantId { TenantId::from_uuid(TEST_TENANT_ID) }

    fn refused(r: Result<(), MarketplaceAssignError>) -> MarketplaceRefusal {
        match r {
            Err(MarketplaceAssignError::Refused(x)) => x,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn status(f: &Fixture) -> String {
        f.queue.store.lock().unwrap().get(&f.req.shipment_id).map(|r| r.status.clone()).unwrap_or_default()
    }

    /// Everything on `topic` from the start of the mock cluster.
    fn read_topic(brokers: &str, topic: &str) -> Vec<serde_json::Value> {
        let consumer: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", Uuid::new_v4().to_string())
            .set("auto.offset.reset", "earliest")
            .set("enable.auto.commit", "false")
            .create()
            .expect("consumer");
        consumer.subscribe(&[topic]).expect("subscribe");
        let mut out = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut quiet_since = std::time::Instant::now();
        while std::time::Instant::now() < deadline {
            match consumer.poll(std::time::Duration::from_millis(200)) {
                Some(Ok(m)) => {
                    if let Some(p) = m.payload() {
                        out.push(serde_json::from_slice(p).expect("json"));
                    }
                    quiet_since = std::time::Instant::now();
                }
                _ => {
                    if !out.is_empty() && quiet_since.elapsed() > std::time::Duration::from_secs(1) { break; }
                }
            }
        }
        out
    }

    #[tokio::test]
    async fn validate_accepts_a_good_driver() {
        let f = fixture();
        f.svc.validate_marketplace_driver(tenant(), &f.req).await.expect("valid");
        assert_eq!(status(&f), "held", "validate must not change anything");
    }

    #[tokio::test]
    async fn validate_refuses_a_driver_of_another_carrier() {
        let mut f = fixture();
        f.req.carrier_id = Some(Uuid::new_v4());
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverNotCarriers);
        // A driver with no carrier at all is a platform driver, never a carrier's.
        let d = f.req.driver_id.unwrap();
        f.avail.marketplace.lock().unwrap().get_mut(&d).unwrap().carrier_id = None;
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverNotCarriers);
    }

    #[tokio::test]
    async fn validate_refuses_unknown_and_other_tenant_drivers_as_not_found() {
        let mut f = fixture();
        let d = f.req.driver_id.unwrap();
        f.avail.marketplace.lock().unwrap().get_mut(&d).unwrap().tenant_id = OTHER_TENANT;
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverNotFound);
        f.req.driver_id = Some(Uuid::new_v4());
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverNotFound);
    }

    #[tokio::test]
    async fn validate_refuses_an_inactive_driver() {
        let f = fixture();
        let d = f.req.driver_id.unwrap();
        f.avail.marketplace.lock().unwrap().get_mut(&d).unwrap().is_active = false;
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverInactive);
    }

    #[tokio::test]
    async fn validate_refuses_a_driver_with_an_active_assignment() {
        let f = fixture();
        let d = DriverId::from_uuid(f.req.driver_id.unwrap());
        let a = DriverAssignment::new(tenant(), d, RouteId::new());
        f.assignments.save(&a).await.unwrap();
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::DriverBusy);
    }

    #[tokio::test]
    async fn validate_refuses_when_the_hold_is_not_this_bookings() {
        let f = fixture();
        // Other booking holds it.
        let mut other = f.req.clone();
        other.booking_id = Uuid::new_v4();
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &other).await), MarketplaceRefusal::HoldMissing);
        // Row back to pending (hold released).
        f.queue.store.lock().unwrap().get_mut(&f.req.shipment_id).unwrap().status = "pending".into();
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::HoldMissing);
        // Row belongs to another tenant.
        {
            let mut g = f.queue.store.lock().unwrap();
            let r = g.get_mut(&f.req.shipment_id).unwrap();
            r.status = "held".into();
            r.tenant_id = OTHER_TENANT;
        }
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::HoldMissing);
        // No row at all.
        f.queue.store.lock().unwrap().clear();
        assert_eq!(refused(f.svc.validate_marketplace_driver(tenant(), &f.req).await), MarketplaceRefusal::HoldMissing);
    }

    #[tokio::test]
    async fn assign_creates_one_assignment_with_zero_payout() {
        let f = fixture();
        let id = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("assigned").assignment_id;

        assert_eq!(status(&f), "dispatched");
        let stored = f.assignments.store.lock().unwrap().clone();
        assert_eq!(stored.len(), 1);
        let a = stored.get(&id).expect("assignment saved under the returned id");
        assert_eq!(a.driver_id.inner(), f.req.driver_id.unwrap());

        let tasks = read_topic(&f.brokers, logisticos_events::topics::TASK_ASSIGNED);
        assert_eq!(tasks.len(), 2, "pickup + delivery legs");
        for t in &tasks {
            let p = &t["data"];
            assert_eq!(p["payout_cents"], serde_json::json!(0), "{t}");
            assert_eq!(p["driver_id"], serde_json::json!(f.req.driver_id.unwrap().to_string()));
            assert_eq!(p["assignment_id"], serde_json::json!(id.to_string()));
            assert_eq!(p["driver_carrier_id"], serde_json::Value::Null, "mock driver repo has no carrier link");
        }
    }

    #[tokio::test]
    async fn assign_is_idempotent_per_booking() {
        let f = fixture();
        let first = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("first");
        let second = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("second");
        assert_eq!(first, second);
        assert_eq!(f.assignments.store.lock().unwrap().len(), 1);
        let tasks = read_topic(&f.brokers, logisticos_events::topics::TASK_ASSIGNED);
        assert_eq!(tasks.len(), 2, "the repeat emitted nothing new");
        let assigned = read_topic(&f.brokers, logisticos_events::topics::DRIVER_ASSIGNED);
        assert_eq!(assigned.len(), 1);
    }

    #[tokio::test]
    async fn an_idempotent_repeat_with_another_driver_reports_the_original_driver() {
        let mut f = fixture();
        let first = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("first");
        assert_eq!(first.driver_id, f.req.driver_id.unwrap());
        f.req.driver_id = Some(Uuid::new_v4());
        let repeat = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("repeat");
        assert_eq!(repeat.assignment_id, first.assignment_id);
        assert_eq!(repeat.driver_id, first.driver_id, "the driver actually on the assignment");
        assert_eq!(f.assignments.store.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_refused_assign_changes_nothing() {
        let mut f = fixture();
        f.req.carrier_id = Some(Uuid::new_v4());
        match f.svc.assign_marketplace_driver(tenant(), &f.req).await {
            Err(MarketplaceAssignError::Refused(MarketplaceRefusal::DriverNotCarriers)) => {}
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(status(&f), "held");
        assert!(f.assignments.store.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn assign_does_not_touch_an_ordinary_pending_row() {
        let f = fixture();
        {
            let mut g = f.queue.store.lock().unwrap();
            let r = g.get_mut(&f.req.shipment_id).unwrap();
            r.status = "pending".into();
            r.marketplace_booking_id = None;
        }
        assert_eq!(
            refused(f.svc.assign_marketplace_driver(tenant(), &f.req).await.map(|_| ())),
            MarketplaceRefusal::HoldMissing
        );
        assert_eq!(status(&f), "pending");
    }

    #[tokio::test]
    async fn a_failed_assign_returns_the_row_to_held_not_pending() {
        // Make the assignment save fail after the claim.
        struct FailingAssignments(MockAssignmentRepo);
        #[async_trait]
        impl DriverAssignmentRepository for FailingAssignments {
            async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<DriverAssignment>> { self.0.find_by_id(id).await }
            async fn find_active_by_driver(&self, d: &DriverId) -> anyhow::Result<Option<DriverAssignment>> { self.0.find_active_by_driver(d).await }
            async fn save(&self, a: &DriverAssignment) -> anyhow::Result<()> { self.0.save(a).await }
            async fn cancel_active_for_driver(&self, t: Uuid, d: &DriverId) -> anyhow::Result<bool> { self.0.cancel_active_for_driver(t, d).await }
            async fn cancel_active_for_route(&self, t: Uuid, r: Uuid) -> anyhow::Result<bool> { self.0.cancel_active_for_route(t, r).await }
            async fn find_route_for_outcome(&self, t: Uuid, a: Option<Uuid>, b: Option<Uuid>) -> anyhow::Result<Option<Uuid>> { self.0.find_route_for_outcome(t, a, b).await }
            async fn close_if_finished(&self, t: Uuid, r: Uuid) -> anyhow::Result<bool> { self.0.close_if_finished(t, r).await }
            async fn close_finished_assignments(&self, l: i64) -> anyhow::Result<u64> { self.0.close_finished_assignments(l).await }
            async fn save_with_expected_tasks(&self, _a: &DriverAssignment, _s: Uuid, _e: i32) -> anyhow::Result<()> {
                anyhow::bail!("db down")
            }
        }
        let f = fixture();
        let svc = DriverAssignmentService::new(
            Arc::new(MockRouteRepo::default()) as _,
            Arc::new(FailingAssignments(f.assignments.clone())) as _,
            Arc::new(f.avail.clone()) as _,
            Arc::new(logisticos_events::producer::KafkaProducer::new(&f.brokers).expect("producer")),
            None,
            Arc::new(f.queue.clone()) as _,
        );
        match svc.assign_marketplace_driver(tenant(), &f.req).await {
            Err(MarketplaceAssignError::Other(_)) => {}
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(status(&f), "held", "a failed assign must not release the shipment to platform dispatch");
        assert!(f.queue.assignments.lock().unwrap().is_empty());
        // And the same booking can retry successfully afterwards.
        f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("retry");
    }
    #[tokio::test]
    async fn losing_the_claim_to_a_finished_concurrent_assign_returns_the_winners_id() {
        let f = fixture();
        let driver = DriverId::from_uuid(f.req.driver_id.unwrap());
        let winner = DriverAssignment::new(tenant(), driver, RouteId::new());
        let winner_id = winner.id;
        *f.queue.race_winner.lock().unwrap() = Some((f.assignments.clone(), winner));
        let got = f.svc.assign_marketplace_driver(tenant(), &f.req).await.expect("winner's id, not a refusal");
        assert_eq!(got.assignment_id, winner_id);
        assert_eq!(f.assignments.store.lock().unwrap().len(), 1, "the loser created nothing");
    }

    #[tokio::test]
    async fn an_in_flight_claim_is_retryable_never_a_refusal_or_a_phantom_id() {
        let f = fixture();
        // Winner claimed (row dispatched, id recorded) but has not saved the assignment yet.
        {
            f.queue.store.lock().unwrap().get_mut(&f.req.shipment_id).unwrap().status = "dispatched".into();
            f.queue.assignments.lock().unwrap().insert(f.req.shipment_id, Uuid::new_v4());
        }
        match f.svc.assign_marketplace_driver(tenant(), &f.req).await {
            Err(MarketplaceAssignError::Other(logisticos_errors::AppError::ServiceUnavailable(_))) => {}
            other => panic!("expected a retryable 503, got {other:?}"),
        }
        assert!(f.assignments.store.lock().unwrap().is_empty());
    }

    // -- internal secret on the route --------------------------------------

    fn marketplace_app(f: &Fixture, secret: &str, report_only: bool) -> Router {
        let kafka = create_noop_kafka();
        let queue_arc: Arc<dyn DispatchQueueRepository> = Arc::new(f.queue.clone());
        let avail_arc: Arc<dyn DriverAvailabilityRepository> = Arc::new(f.avail.clone());
        let offer_pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy");
        let svc = Arc::new(DriverAssignmentService::new(
            Arc::new(MockRouteRepo::default()) as _,
            Arc::new(f.assignments.clone()) as _,
            Arc::clone(&avail_arc),
            Arc::clone(&kafka),
            None,
            Arc::clone(&queue_arc),
        ));
        let state = Arc::new(AppState {
            home: None,
            partner: None,
            dispatch_service: svc,
            offer_service: Arc::new(OfferService::new(
                Arc::new(PgTaskOfferRepository::new(offer_pool)),
                Arc::clone(&queue_arc),
                avail_arc,
                kafka,
                None,
            )),
            jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
            queue_repo: queue_arc,
            drivers_repo: Arc::new(MockDriverProfilesRepo),
        });
        logisticos_dispatch::api::http::marketplace_router(
            logisticos_auth::internal::InternalGuard::new(secret, report_only),
        ).with_state(state)
    }

    fn post_release(f: &Fixture, header: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/v1/internal/marketplace/holds/release")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(h) = header {
            b = b.header(logisticos_auth::internal::HEADER, h);
        }
        b.body(Body::from(serde_json::json!({
            "tenant_id": f.req.tenant_id, "shipment_id": f.req.shipment_id, "booking_id": f.req.booking_id,
        }).to_string())).unwrap()
    }

    #[tokio::test]
    async fn ended_release_route_maps_driver_active_to_409_and_the_rest_to_200() {
        use logisticos_dispatch::infrastructure::db::EndedRelease;
        let f = fixture();
        let app = marketplace_app(&f, "s3cret", false);
        let req = |f: &Fixture| Request::builder()
            .method(Method::POST)
            .uri("/v1/internal/marketplace/holds/release")
            .header(header::CONTENT_TYPE, "application/json")
            .header(logisticos_auth::internal::HEADER, "s3cret")
            .body(Body::from(serde_json::json!({
                "tenant_id": f.req.tenant_id, "shipment_id": f.req.shipment_id,
                "booking_id": f.req.booking_id, "include_dispatched": true,
            }).to_string())).unwrap();
        for (outcome, status, body) in [
            (EndedRelease::DriverActive, StatusCode::CONFLICT, "DRIVER_ACTIVE"),
            (EndedRelease::Released, StatusCode::OK, r#""released":true"#),
            (EndedRelease::NothingHeld, StatusCode::OK, r#""released":false"#),
        ] {
            *f.queue.ended.lock().unwrap() = Some(outcome);
            let resp = send(app.clone(), req(&f)).await;
            assert_eq!(resp.status(), status, "{outcome:?}");
            let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains(body), "{outcome:?}: {text}");
        }
    }

    #[tokio::test]
    async fn can_end_route_maps_each_outcome_and_needs_the_secret() {
        use logisticos_dispatch::infrastructure::db::CanEnd;
        let f = fixture();
        let app = marketplace_app(&f, "s3cret", false);
        let req = |f: &Fixture, secret: &str| Request::builder()
            .method(Method::POST)
            .uri("/v1/internal/marketplace/holds/can-end")
            .header(header::CONTENT_TYPE, "application/json")
            .header(logisticos_auth::internal::HEADER, secret)
            .body(Body::from(serde_json::json!({
                "tenant_id": f.req.tenant_id, "shipment_id": f.req.shipment_id, "booking_id": f.req.booking_id,
            }).to_string())).unwrap();
        for (outcome, status, body) in [
            (CanEnd::Clear, StatusCode::OK, r#""can_end":true"#),
            (CanEnd::DriverActive, StatusCode::CONFLICT, "DRIVER_ACTIVE"),
            (CanEnd::AlreadyCollected, StatusCode::CONFLICT, "ALREADY_COLLECTED"),
        ] {
            *f.queue.can_end.lock().unwrap() = Some(outcome);
            let resp = send(app.clone(), req(&f, "s3cret")).await;
            assert_eq!(resp.status(), status, "{outcome:?}");
            let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains(body), "{outcome:?}: {text}");
        }
        assert_eq!(send(app, req(&f, "wrong")).await.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn marketplace_routes_need_the_internal_secret_even_in_report_mode() {
        let f = fixture();
        // Enforced even when the guard is built report-only? No: the router is
        // built enforcing by `router()`; here the guard itself is enforcing.
        let app = marketplace_app(&f, "s3cret", false);
        assert_eq!(send(app.clone(), post_release(&f, None)).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(app.clone(), post_release(&f, Some("wrong"))).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(app, post_release(&f, Some("s3cret"))).await.status(), StatusCode::OK);
        // An unset secret refuses everyone.
        let app = marketplace_app(&f, "", false);
        assert_eq!(send(app.clone(), post_release(&f, None)).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(app, post_release(&f, Some(""))).await.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_real_router_refuses_marketplace_calls_when_report_mode_is_on() {
        // internal_router uses InternalGuard::from_env (honours report mode);
        // the marketplace routes must not. Report mode set, no header, no secret.
        std::env::set_var(logisticos_auth::internal::MODE_ENV, "report");
        std::env::remove_var(logisticos_auth::internal::SECRET_ENV);
        let f = fixture();
        let state_app = {
            let jwt = Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400));
            let kafka = create_noop_kafka();
            let queue_arc: Arc<dyn DispatchQueueRepository> = Arc::new(f.queue.clone());
            let avail_arc: Arc<dyn DriverAvailabilityRepository> = Arc::new(f.avail.clone());
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy");
            router(Arc::new(AppState {
                home: None,
                partner: None,
                dispatch_service: Arc::new(DriverAssignmentService::new(
                    Arc::new(MockRouteRepo::default()) as _,
                    Arc::new(f.assignments.clone()) as _,
                    Arc::clone(&avail_arc), Arc::clone(&kafka), None, Arc::clone(&queue_arc))),
                offer_service: Arc::new(OfferService::new(
                    Arc::new(PgTaskOfferRepository::new(pool)), Arc::clone(&queue_arc), avail_arc, kafka, None)),
                jwt,
                queue_repo: queue_arc,
                drivers_repo: Arc::new(MockDriverProfilesRepo),
            }))
        };
        let status = send(state_app, post_release(&f, None)).await.status();
        std::env::remove_var(logisticos_auth::internal::MODE_ENV);
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

// ===========================================================================
// Tests: a driver the caller names must be the tenant's
// ===========================================================================

mod named_driver {
    use super::*;
    use logisticos_dispatch::application::commands::{
        AutoAssignDriverCommand, CreateRouteCommand, QuickDispatchCommand,
    };
    use logisticos_dispatch::domain::repositories::MarketplaceDriverRow;
    use logisticos_errors::AppError;

    #[derive(Default)]
    struct World {
        routes: MockRouteRepo,
        assignments: MockAssignmentRepo,
        avail: MockDriverAvailRepo,
        queue: MockDispatchQueueRepo,
    }

    impl World {
        fn service(&self) -> DriverAssignmentService {
            DriverAssignmentService::new(
                Arc::new(self.routes.clone()),
                Arc::new(self.assignments.clone()),
                Arc::new(self.avail.clone()),
                create_noop_kafka(),
                None,
                Arc::new(self.queue.clone()),
            )
        }

        fn driver_of(&self, tenant_id: Uuid) -> Uuid {
            let id = Uuid::new_v4();
            self.avail.marketplace.lock().unwrap().insert(
                id,
                MarketplaceDriverRow { tenant_id, carrier_id: None, is_active: true },
            );
            id
        }

        fn planned_route(&self, tenant: Uuid) -> Uuid {
            let route = planned_route_with_stop(tenant, Uuid::new_v4(), Uuid::new_v4());
            let id = route.id.inner();
            self.routes.store.lock().unwrap().insert(id, route);
            id
        }

        fn pending_shipment(&self, tenant: Uuid) -> Uuid {
            let shipment = Uuid::new_v4();
            let row = super::quick_dispatch::make_queue_item(tenant, shipment);
            self.queue.store.lock().unwrap().insert(shipment, row);
            shipment
        }

        fn assignment_count(&self) -> usize {
            self.assignments.store.lock().unwrap().len()
        }
    }

    fn assert_no_such_driver(err: AppError) {
        assert!(matches!(err, AppError::NotFound { resource: "Driver", .. }), "{err:?}");
    }

    fn route_for(driver_id: Uuid) -> CreateRouteCommand {
        CreateRouteCommand { driver_id, vehicle_id: Uuid::new_v4(), shipment_ids: vec![] }
    }

    #[tokio::test]
    async fn create_route_refuses_another_tenants_driver() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        let theirs = w.driver_of(Uuid::new_v4());

        let err = w.service().create_route(TenantId::from_uuid(tenant), route_for(theirs)).await.unwrap_err();

        assert_no_such_driver(err);
        assert!(w.routes.store.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_route_takes_an_own_driver_and_one_with_no_row() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        for driver in [w.driver_of(tenant), Uuid::new_v4()] {
            w.service().create_route(TenantId::from_uuid(tenant), route_for(driver)).await.expect("route");
        }
        assert_eq!(w.routes.store.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn auto_assign_refuses_another_tenants_driver() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        let cmd = AutoAssignDriverCommand {
            route_id: w.planned_route(tenant),
            preferred_driver_id: Some(w.driver_of(Uuid::new_v4())),
        };

        let err = w.service().auto_assign_driver(TenantId::from_uuid(tenant), cmd).await.unwrap_err();

        assert_no_such_driver(err);
        assert_eq!(w.assignment_count(), 0);
    }

    #[tokio::test]
    async fn auto_assign_takes_an_own_driver_and_one_with_no_row() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        for driver in [w.driver_of(tenant), Uuid::new_v4()] {
            let cmd = AutoAssignDriverCommand { route_id: w.planned_route(tenant), preferred_driver_id: Some(driver) };
            w.service().auto_assign_driver(TenantId::from_uuid(tenant), cmd).await.expect("assigned");
        }
        assert_eq!(w.assignment_count(), 2);
    }

    #[tokio::test]
    async fn quick_dispatch_refuses_another_tenants_driver() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        let shipment = w.pending_shipment(tenant);
        let cmd = QuickDispatchCommand {
            shipment_id: shipment,
            preferred_driver_id: Some(w.driver_of(Uuid::new_v4())),
        };

        let err = w.service().quick_dispatch(TenantId::from_uuid(tenant), cmd).await.unwrap_err();

        assert_no_such_driver(err);
        assert_eq!(w.assignment_count(), 0);
        assert!(w.routes.store.lock().unwrap().is_empty());
        assert_eq!(w.queue.store.lock().unwrap()[&shipment].status, "pending");
    }

    #[tokio::test]
    async fn quick_dispatch_takes_an_own_driver_and_one_with_no_row() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        for driver in [w.driver_of(tenant), Uuid::new_v4()] {
            let cmd = QuickDispatchCommand { shipment_id: w.pending_shipment(tenant), preferred_driver_id: Some(driver) };
            w.service().quick_dispatch(TenantId::from_uuid(tenant), cmd).await.expect("dispatched");
        }
        assert_eq!(w.assignment_count(), 2);
    }

    /// Before their first task a driver has only dispatch's own profile.
    #[tokio::test]
    async fn a_driver_with_only_a_profile_is_checked_by_it() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        let (theirs, own) = (Uuid::new_v4(), Uuid::new_v4());
        w.avail.profiles.lock().unwrap().extend([(theirs, Uuid::new_v4()), (own, tenant)]);

        let err = w.service().create_route(TenantId::from_uuid(tenant), route_for(theirs)).await.unwrap_err();
        assert_no_such_driver(err);
        assert!(w.routes.store.lock().unwrap().is_empty());

        w.service().create_route(TenantId::from_uuid(tenant), route_for(own)).await.expect("route");
    }

    #[tokio::test]
    async fn a_deactivated_driver_is_refused_everywhere() {
        let (w, tenant) = (World::default(), Uuid::new_v4());
        let gone = w.driver_of(tenant);
        w.avail.marketplace.lock().unwrap().get_mut(&gone).expect("driver").is_active = false;
        let (route_id, shipment_id) = (w.planned_route(tenant), w.pending_shipment(tenant));
        let t = || TenantId::from_uuid(tenant);

        let refusals = [
            w.service().create_route(t(), route_for(gone)).await.err(),
            w.service()
                .auto_assign_driver(t(), AutoAssignDriverCommand { route_id, preferred_driver_id: Some(gone) })
                .await.err(),
            w.service()
                .quick_dispatch(t(), QuickDispatchCommand { shipment_id, preferred_driver_id: Some(gone) })
                .await.err(),
        ];

        for refusal in refusals {
            assert!(matches!(refusal, Some(AppError::BusinessRule(_))), "{refusal:?}");
        }
        assert_eq!(w.assignment_count(), 0);
    }
}

// ---------------------------------------------------------------------------
// A box booked at a partner's rate: its drivers collect it
// ---------------------------------------------------------------------------

mod partner_box {
    use super::quick_dispatch::make_queue_item;
    use super::*;
    use logisticos_auth::rbac::permissions;

    const NOBODY: &str = "The chosen partner has no available driver nearby";

    fn driver(id: Uuid, carrier_id: Option<Uuid>, distance_km: f64) -> AvailableDriver {
        AvailableDriver {
            driver_id: DriverId::from_uuid(id),
            name: String::new(),
            location: Coordinates { lat: 14.676, lng: 121.0437 },
            active_stop_count: 0,
            vehicle_type: None,
            distance_km,
            carrier_id,
        }
    }

    fn queued(partner: Uuid) -> (Uuid, MockDispatchQueueRepo) {
        let shipment = Uuid::new_v4();
        let queue = MockDispatchQueueRepo::default();
        let mut row = make_queue_item(TEST_TENANT_ID, shipment);
        row.partner_carrier_id = Some(partner);
        queue.store.lock().unwrap().insert(shipment, row);
        (shipment, queue)
    }

    async fn dispatch(
        queue: &MockDispatchQueueRepo,
        drivers: Vec<AvailableDriver>,
        path: String,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let app = build_test_app_with_queue(
            MockRouteRepo::default(),
            MockAssignmentRepo::default(),
            MockDriverAvailRepo::with_drivers(drivers),
            queue.clone(),
        );
        let token = mint_jwt_token(Uuid::new_v4(), vec![permissions::DISPATCH_ASSIGN.to_owned()]);
        let resp = send(app, json_request(Method::POST, &path, body, &token)).await;
        let status = resp.status();
        (status, body_json(resp).await)
    }

    fn quick(shipment: Uuid) -> String {
        format!("/v1/queue/{shipment}/dispatch")
    }

    #[tokio::test]
    async fn the_partners_driver_is_picked_over_nearer_ones() {
        let (partner, theirs) = (Uuid::new_v4(), Uuid::new_v4());
        let (shipment, queue) = queued(partner);
        let drivers = vec![
            driver(Uuid::new_v4(), None, 0.1),
            driver(Uuid::new_v4(), Some(Uuid::new_v4()), 0.2),
            driver(theirs, Some(partner), 9.0),
        ];

        let (status, json) = dispatch(&queue, drivers, quick(shipment), serde_json::json!({})).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["data"]["driver_id"].as_str().unwrap(), theirs.to_string());
    }

    #[tokio::test]
    async fn with_none_of_the_partners_drivers_the_job_stays_queued() {
        let (shipment, queue) = queued(Uuid::new_v4());
        for drivers in [vec![], vec![driver(Uuid::new_v4(), None, 0.1)]] {
            let (status, json) = dispatch(&queue, drivers, quick(shipment), serde_json::json!({})).await;

            assert_ne!(status, StatusCode::OK);
            assert!(json.to_string().contains(NOBODY), "{json}");
        }
        assert_eq!(queue.store.lock().unwrap()[&shipment].status, "pending");
    }

    #[tokio::test]
    async fn the_last_mile_alone_goes_to_anybody() {
        let (shipment, queue) = queued(Uuid::new_v4());
        queue.store.lock().unwrap().get_mut(&shipment).unwrap().at_hub = true;

        let (status, json) =
            dispatch(&queue, vec![driver(Uuid::new_v4(), None, 0.1)], quick(shipment), serde_json::json!({})).await;

        assert_eq!(status, StatusCode::OK, "{json}");
    }

    #[tokio::test]
    async fn an_ordinary_parcel_passes_over_partners_drivers() {
        let (shipment, queue) = queued(Uuid::new_v4());
        queue.store.lock().unwrap().get_mut(&shipment).unwrap().partner_carrier_id = None;
        let linked = || driver(Uuid::new_v4(), Some(Uuid::new_v4()), 0.1);

        let (status, json) = dispatch(&queue, vec![linked()], quick(shipment), serde_json::json!({})).await;
        assert_ne!(status, StatusCode::OK);
        assert!(json.to_string().contains("Only partners' drivers are nearby"), "{json}");
        assert_eq!(queue.store.lock().unwrap()[&shipment].status, "pending");

        let ours = Uuid::new_v4();
        let drivers = vec![linked(), driver(ours, None, 9.0)];
        let (status, json) = dispatch(&queue, drivers, quick(shipment), serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["data"]["driver_id"].as_str().unwrap(), ours.to_string());
    }

    #[tokio::test]
    async fn a_dispatcher_naming_a_driver_is_not_restricted() {
        let (shipment, queue) = queued(Uuid::new_v4());
        let body = serde_json::json!({ "preferred_driver_id": Uuid::new_v4() });

        let (status, json) = dispatch(&queue, vec![], quick(shipment), body).await;

        assert_eq!(status, StatusCode::OK, "{json}");
    }

    #[tokio::test]
    async fn the_dispatch_agent_may_only_name_the_partners_driver() {
        let (partner, theirs, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (shipment, queue) = queued(partner);
        let drivers = vec![driver(theirs, Some(partner), 1.0), driver(other, None, 0.1)];
        let cluster = rdkafka::mocking::MockCluster::new(1).expect("mock kafka cluster");
        let kafka = Arc::new(
            logisticos_events::producer::KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"),
        );
        let service = DriverAssignmentService::new(
            Arc::new(MockRouteRepo::default()) as _,
            Arc::new(MockAssignmentRepo::default()) as _,
            Arc::new(MockDriverAvailRepo::with_drivers(drivers)) as _,
            kafka,
            None,
            Arc::new(queue.clone()) as _,
        );
        let named = |id| logisticos_dispatch::application::commands::QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: Some(id) };
        let tenant = || TenantId::from_uuid(TEST_TENANT_ID);

        let refused = service.assign_for_agent(tenant(), named(other)).await.expect_err("not theirs");
        assert!(refused.to_string().contains(NOBODY), "{refused}");
        assert_eq!(queue.store.lock().unwrap()[&shipment].status, "pending");

        let taken = service.assign_for_agent(tenant(), named(theirs)).await.expect("theirs");
        assert_eq!(taken.driver_id.inner(), theirs);
    }

    #[tokio::test]
    async fn route_auto_assignment_keeps_to_the_partners_drivers() {
        let (partner, theirs) = (Uuid::new_v4(), Uuid::new_v4());
        let (shipment, queue) = queued(partner);
        let routes = MockRouteRepo::default();
        let mut route = planned_route_with_stop(TEST_TENANT_ID, Uuid::new_v4(), Uuid::new_v4());
        route.stops[0].shipment_id = shipment;
        let route_id = route.id.inner();
        let at = route.stops[0].address.coordinates.expect("coords");
        routes.store.lock().unwrap().insert(route_id, route);
        let near = |id, carrier| AvailableDriver { location: at, ..driver(id, carrier, 0.1) };
        let token = mint_jwt_token(Uuid::new_v4(), vec![permissions::DISPATCH_ASSIGN.to_owned()]);
        let assign = |drivers: Vec<AvailableDriver>| {
            let app = build_test_app_with_queue(
                routes.clone(),
                MockAssignmentRepo::default(),
                MockDriverAvailRepo::with_drivers(drivers),
                queue.clone(),
            );
            let request = json_request(
                Method::POST,
                &format!("/v1/routes/{route_id}/assign"),
                serde_json::json!({}),
                &token,
            );
            async move { body_json(send(app, request).await).await }
        };

        let refused = assign(vec![near(Uuid::new_v4(), None)]).await;
        assert!(refused.to_string().contains(NOBODY), "{refused}");

        let taken = assign(vec![near(Uuid::new_v4(), None), near(theirs, Some(partner))]).await;
        assert!(taken.to_string().contains(&theirs.to_string()), "{taken}");
    }
}
