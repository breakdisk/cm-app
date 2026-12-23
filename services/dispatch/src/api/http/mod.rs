pub mod routes;
pub mod assignments;
pub mod health;
pub mod queue;
pub mod dispatch_ops;
pub mod driver_scope;
pub mod offers;
pub mod marketplace_internal;
pub mod partner_delivery;
pub mod shipment_stop;

use axum::{Router, routing::{get, post, put}};
use std::sync::Arc;
use crate::application::services::{DriverAssignmentService, OfferService, PartnerDelivery};
use crate::infrastructure::db::{DispatchQueueRepository, DriverProfilesRepository};

pub struct AppState {
    pub dispatch_service: Arc<DriverAssignmentService>,
    pub offer_service:    Arc<OfferService>,
    pub jwt:              Arc<logisticos_auth::jwt::JwtService>,
    pub queue_repo:       Arc<dyn DispatchQueueRepository>,
    pub drivers_repo:     Arc<dyn DriverProfilesRepository>,
    /// Whole-home moves: requirements and lead reservations.
    pub home:             Option<Arc<crate::infrastructure::db::HomeRepo>>,
    /// Neighborhood store delivery jobs.
    pub partner:          Option<Arc<PartnerDelivery>>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health::health))
        .route("/ready",  get(health::ready))
        .merge(internal_router())
        .nest("/v1", protected_router(state.clone()))
        .with_state(state)
}

/// Service-to-service routes: no JWT, the shared internal secret instead.
fn internal_router() -> Router<Arc<AppState>> {
    logisticos_auth::internal::protect(Router::new()
        .route("/v1/internal/shipments/:shipment_id/requeue", post(dispatch_ops::requeue_shipment))
        .route("/v1/internal/shipments/:shipment_id/assign",  post(dispatch_ops::internal_assign))
        .route("/v1/internal/drivers/available",              get(dispatch_ops::internal_available_drivers))
        .route("/v1/internal/home-reservations/:shipment_id", get(dispatch_ops::internal_home_reservation))
        .route("/v1/internal/home-moves/:shipment_id/slots",  post(dispatch_ops::internal_side_slots))
        )
        .merge(marketplace_router(enforced_guard()))
        .merge(partner_internal_router(enforced_guard()))
}

/// The shared secret, enforced whatever INTERNAL_AUTH_MODE says.
fn enforced_guard() -> logisticos_auth::internal::InternalGuard {
    logisticos_auth::internal::InternalGuard::new(logisticos_auth::internal::secret(), false)
}

/// The hub's reservation and order-intake's stop trust the tenant in the body:
/// always enforced.
pub fn partner_internal_router(guard: logisticos_auth::internal::InternalGuard) -> Router<Arc<AppState>> {
    logisticos_auth::internal::protect_with(
        Router::new()
            .route("/v1/internal/partner-jobs/reserve", post(partner_delivery::reserve))
            .route("/v1/internal/partner-jobs/:job_id/release", post(partner_delivery::release))
            .route("/v1/internal/shipments/:shipment_id/stop", post(shipment_stop::stop)),
        guard,
    )
}

/// Marketplace hold/assign routes trust the tenant and booking ids in the body,
/// so they always enforce the internal secret: INTERNAL_AUTH_MODE=report (the
/// rollout mode for the other internal routes) must not open them. An unset
/// secret refuses everyone.
pub fn marketplace_router(guard: logisticos_auth::internal::InternalGuard) -> Router<Arc<AppState>> {
    logisticos_auth::internal::protect_with(Router::new()
        .route("/v1/internal/marketplace/holds",              post(marketplace_internal::place_hold))
        .route("/v1/internal/marketplace/holds/release",      post(marketplace_internal::release_hold))
        .route("/v1/internal/marketplace/holds/can-end",      post(marketplace_internal::can_end))
        .route("/v1/internal/marketplace/assignments/validate", post(marketplace_internal::validate_assignment))
        .route("/v1/internal/marketplace/assignments",        post(marketplace_internal::assign)), guard)
}

fn protected_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );
    Router::new()
        // Route management
        .route("/routes",              get(routes::list_routes).post(routes::create_route))
        .route("/routes/:id",          get(routes::get_route))
        // Admin: cancel a planned/in-progress route
        .route("/routes/:id/cancel",   put(routes::cancel_route))
        // Auto-assign the best available driver to a route
        .route("/routes/:id/assign",   post(assignments::auto_assign))
        // Driver actions — called from mobile app
        .route("/assignments/:id/accept", put(assignments::accept))
        .route("/assignments/:id/reject", put(assignments::reject))
        // Dispatch queue and driver roster
        .route("/queue",   get(queue::list_queue))
        .route("/drivers", get(queue::list_drivers))
        // Gig offer broadcast ("grab") — driver-facing surface
        .route("/offers/open",      get(offers::list_open))
        .route("/home-reservations/mine", get(offers::my_home_moves))
        .route("/offers/:id/claim", post(offers::claim))
        .route("/offers/:id/pass",  post(offers::pass))
        .route("/offers/:id/seen",  post(offers::seen))
        // Quick dispatch — one-shot assign driver to shipment in queue
        .route("/queue/:shipment_id/dispatch",        post(dispatch_ops::quick_dispatch))
        // Ops-console action: broadcast to the gig pool instead of 1:1 dispatch
        .route("/queue/:shipment_id/broadcast",       post(offers::broadcast))
        // Ops: offer a home move's support or extra truck again
        .route("/home-moves/:shipment_id/slots",      post(dispatch_ops::ops_side_slots))
        // Admin: cancel a dispatched shipment — returns it to pending for reassignment
        .route("/queue/:shipment_id/cancel-dispatch", post(dispatch_ops::cancel_queue_dispatch))
        // Admin: cancel a driver's stale active assignment (re-enters them into auto-dispatch pool)
        .route("/drivers/:id/cancel-assignment",      post(dispatch_ops::cancel_driver_assignment))
        // Neighborhood stores: always the token's own store
        .route("/partner-delivery/jobs",              get(partner_delivery::list_jobs))
        .route("/partner-delivery/batches",           post(partner_delivery::create_batch))
        .route("/partner-delivery/jobs/:id/unassign", post(partner_delivery::unassign))
        .layer(auth_layer)
}
