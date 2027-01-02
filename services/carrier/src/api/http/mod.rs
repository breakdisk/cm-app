use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
    routing::{get, post, put},
    Router,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::{resolve_partner_access, PartnerAccess};
use logisticos_auth::rbac::{permissions, shipments_tenant_wide};
use logisticos_errors::AppError;

use crate::application::authz::{
    authorize_carrier_read, authorize_carrier_target, CarrierAuthority,
};
use crate::application::services::{
    parse_accept_body, DeliverBookingInput, CreateBookingCommand, CreateListingCommand, OnboardCarrierCommand, PlacedBooking,
    RecordPickupInput, UpdateCarrierCommand, UpdateListingPatch,
};
use crate::domain::entities::{Carrier, SlaRecord};
use crate::AppState;

pub mod admin_marketplace;
pub mod box_offers;
pub mod box_rates;
pub mod internal_quote;
pub mod partner_services;
#[cfg(test)]
mod box_rates_tests;
#[cfg(test)]
mod partner_identity_tests;
#[cfg(test)]
mod partner_services_tests;

// ── Carrier authorization helpers ─────────────────────────────────────────────
//
// Every `/v1/carriers/:id` route funnels through these so the tenant guard and
// the partner self-scope are applied in exactly one place. See
// `application::authz` for the policy itself.

/// The carrier this caller operates: the one named by the token's partner claim,
/// which must belong to the caller's tenant. Contact details play no part.
async fn own_carrier(state: &AppState, claims: &AuthClaims) -> Result<Carrier, AppError> {
    let id = claims.pid.ok_or(AppError::PartnerContextRequired)?;
    let carrier = state.carrier_svc.get(id).await?;
    if carrier.tenant_id.inner() != claims.tenant_id {
        return Err(AppError::NotFound { resource: "Carrier", id: id.to_string() });
    }
    Ok(carrier)
}

/// Load carrier `id` for a caller that intends to **write** to it.
///
/// Enforces, in order: the record exists, it belongs to the caller's tenant,
/// and the caller's authority reaches it. All three failures return the same
/// `NotFound` so carrier ids cannot be enumerated across tenants or across
/// partners.
async fn load_writable_carrier(
    state: &AppState,
    claims: &AuthClaims,
    id: Uuid,
) -> Result<Carrier, AppError> {
    use logisticos_types::TenantId;
    let authority = CarrierAuthority::from_permissions(&claims.permissions);
    let existing   = state.carrier_svc.get(id).await?;

    let claim_tenant = TenantId::from_uuid(claims.tenant_id);
    if existing.tenant_id.inner() != claim_tenant.inner() {
        return Err(AppError::NotFound { resource: "Carrier", id: id.to_string() });
    }

    // Only partners need the extra lookup — skip the round-trip for admins.
    let own = match authority {
        CarrierAuthority::OwnOnly => Some(own_carrier(state, claims).await?.id.inner()),
        _ => None,
    };
    authorize_carrier_target(authority, id, own)?;
    Ok(existing)
}

/// Read-side guard for `/v1/carriers/:id` routes.
///
/// The tenant check here is the fix for a real gap: `get_carrier` and the three
/// SLA endpoints previously ran `carrier_svc.get(id)` with no tenant comparison
/// at all, so any authenticated `carriers:read` holder in **any** tenant could
/// read any carrier UUID's record and full delivery history.
async fn load_readable_carrier(
    state: &AppState,
    claims: &AuthClaims,
    id: Uuid,
) -> Result<Carrier, AppError> {
    use logisticos_types::TenantId;
    let authority = CarrierAuthority::from_permissions(&claims.permissions);
    let existing   = state.carrier_svc.get(id).await?;

    let claim_tenant = TenantId::from_uuid(claims.tenant_id);
    if existing.tenant_id.inner() != claim_tenant.inner() {
        return Err(AppError::NotFound { resource: "Carrier", id: id.to_string() });
    }

    let own = match authority {
        CarrierAuthority::OwnOnly => Some(own_carrier(state, claims).await?.id.inner()),
        _ => None,
    };
    authorize_carrier_read(authority, id, own)?;
    Ok(existing)
}

/// Liveness/readiness/metrics, deliberately kept out of `router()`.
///
/// `router()` is mounted behind `require_auth` in bootstrap, and a probe cannot
/// present a JWT — so a health route in there answers 401 forever. That is what
/// this service was doing — the comment beside the old route said
/// "no auth required", which the composition had been quietly contradicting.
pub fn observability_router() -> Router<AppState> {
    Router::new()
        .route("/health",  get(health))
        .route("/ready",   get(health))
        .route("/metrics", get(|| async { "" }))
}

/// JWT-protected routes.
pub fn router() -> Router<AppState> {
    Router::new()
        // Carrier CRUD
        .route("/v1/carriers",                                 get(list_carriers).post(onboard_carrier))
        .route("/v1/carriers/me",                              get(get_my_carrier))
        .route("/v1/carriers/rate-shop",                       get(rate_shop))
        .route("/v1/carriers/:id",                             get(get_carrier).put(update_carrier))
        .route("/v1/carriers/:id/activate",                    post(activate_carrier))
        .route("/v1/carriers/:id/suspend",                     post(suspend_carrier))
        .route("/v1/carriers/:id/api-key",                     post(generate_api_key))
        .route("/v1/carriers/:id/members",                     post(link_member))
        .route("/v1/carriers/:id/compliance-documents",        post(upload_compliance_document))
        .route("/v1/carriers/:id/balikbayan-rates",            get(box_rates::get_box_rates).put(box_rates::put_box_rates))
        // The services a partner applies for
        .route("/v1/carriers/:id/services",                    get(partner_services::list_services))
        .route("/v1/carriers/:id/services/:service",           put(partner_services::save_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/:id/services/:service/pause",     post(partner_services::pause_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/:id/services/:service/resume",    post(partner_services::resume_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/:id/services/:service/events",    get(partner_services::list_service_events))
        // The company's decisions about them
        .route("/v1/carriers/:id/services/:service/approve",   post(partner_services::approve_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/:id/services/:service/send-back", post(partner_services::send_back_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/:id/services/:service/stop",      post(partner_services::stop_service)
                                                        .layer(DefaultBodyLimit::max(partner_services::MAX_BODY_BYTES)))
        .route("/v1/carriers/service-applications",            get(partner_services::list_applications))
        .route("/v1/carriers/open-for/:service",               get(partner_services::list_open_partners))
        .route("/v1/carriers/:id/open-work",                   get(partner_services::list_open_work))
        // SLA reporting
        .route("/v1/carriers/:id/sla-summary",                 get(sla_summary))
        .route("/v1/carriers/:id/sla-history",                 get(sla_history))
        .route("/v1/carriers/:id/breach-reasons",              get(breach_reasons))
        // Marketplace — vehicle listings
        .route("/v1/marketplace/listings",                     get(list_listings).post(create_listing))
        .route("/v1/marketplace/listings/:listing_id",         put(update_listing).delete(delete_listing))
        // Marketplace — tenant-wide operator view (carriers:manage). Its own
        // prefix, so none of these collide with `/listings/:listing_id` above.
        .route("/v1/marketplace/admin/listings",               get(admin_marketplace::admin_list_listings).post(admin_marketplace::admin_create_listing))
        .route("/v1/marketplace/admin/bookings",               get(admin_marketplace::admin_list_bookings))
        // Marketplace — bookings
        .route("/v1/marketplace/available",                    get(list_available_listings))
        // Two audiences on one path, and that is deliberate: GET is the
        // carrier's own inbox, POST is a merchant placing an order against
        // someone else's vehicle. Separate `.route()` calls on the same path
        // panic at startup, so they share one.
        .route("/v1/marketplace/bookings",                     get(list_bookings).post(create_booking))
        .route("/v1/marketplace/my-bookings",                  get(list_my_bookings))
        .route("/v1/marketplace/bookings/:booking_id/cancel",  post(cancel_booking))
        .route("/v1/marketplace/bookings/:booking_id/dispute", post(dispute_booking))
        .route("/v1/marketplace/bookings/:booking_id/resolve-dispute", post(admin_marketplace::admin_resolve_dispute))
        .route("/v1/marketplace/bookings/:booking_id/release-hold", post(admin_marketplace::admin_release_hold))
        .route("/v1/marketplace/bookings/:booking_id/admin-cancel", post(admin_marketplace::admin_cancel_booking))
        .route("/v1/marketplace/bookings/:booking_id/accept",  post(accept_booking))
        .route("/v1/marketplace/bookings/:booking_id/driver",  post(change_booking_driver))
        .route("/v1/marketplace/bookings/:booking_id/reject",  post(reject_booking))
        .route("/v1/marketplace/bookings/:booking_id/pickup",  post(record_pickup))
        .route("/v1/marketplace/bookings/:booking_id/deliver", post(deliver_booking))
        // Internal, for allocating a carrier to a shipment. Nothing calls it.
        // JWT-protected like the rest of router(); body tenant_id must match it.
        .route("/v1/internal/sla-records",                     post(create_sla_record))
}

/// Service-to-service routes, mounted *outside* the JWT layer in bootstrap and
/// requiring the shared internal secret instead.
///
/// Note the asymmetry with `/v1/internal/sla-records` above, which sits inside
/// `router()` and therefore requires a JWT — carrier layers `require_auth` over
/// the whole of `router()`, unlike order-intake, which applies it to a
/// sub-router and nests `/v1/internal` outside it. The api-gateway refuses
/// `/v1/internal` paths, and the handler binds the body's tenant to the JWT's.
pub fn internal_router() -> Router<AppState> {
    logisticos_auth::internal::protect(Router::new()
        // Called by order-intake to price a consumer move off a carrier rate
        // card, so the consumer never needs marketplace:book.
        .route("/v1/internal/quote-breakdown", post(internal_quote::internal_quote_breakdown))
        // Called by order-intake: what each partner charges for a customer's boxes.
        .route("/v1/internal/box-offers", post(box_offers::internal_box_offers))
        // The boxes a partner sells before shipping, and one card version's sizes.
        .route("/v1/internal/packing-offers", post(box_offers::internal_packing_offers))
        .route("/v1/internal/carriers/:carrier_id/box-sizes", get(box_offers::internal_box_sizes))
        // Called by hub-ops: may this partner be given this kind of work.
        .route("/v1/internal/carriers/:carrier_id/services/:service", get(partner_services::internal_open_for)))
}

/// Unauthenticated webhook routes — 3PL systems authenticate with a per-carrier
/// `X-Carrier-Api-Key` header instead of a JWT. Mounted separately in bootstrap
/// *without* the JWT `require_auth` layer so external callbacks aren't rejected.
pub fn webhook_router() -> Router<AppState> {
    Router::new()
        .route("/v1/webhooks/carrier/:id/tracking", post(carrier_tracking_webhook))
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status": "ok", "service": "carrier"})))
}

#[derive(Debug, Deserialize)]
struct ListQuery { limit: Option<i64>, offset: Option<i64> }

/// GET /v1/carriers
///
/// Tenant operators get the full roster. A partner (`carriers:manage-own`) gets
/// a single-element list holding only its own carrier — the roster exposes
/// every competitor's rate cards and SLA standing.
async fn list_carriers(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<ListQuery>,
) -> impl IntoResponse {
    use logisticos_types::TenantId;
    claims.require_permission(permissions::CARRIERS_READ)?;
    let tenant_id = TenantId::from_uuid(claims.tenant_id);

    let carriers = if CarrierAuthority::from_permissions(&claims.permissions)
        == CarrierAuthority::OwnOnly
    {
        match own_carrier(&state, &claims).await {
            Ok(c) => vec![c],
            Err(AppError::NotFound { .. }) => vec![],
            Err(e) => return Err(e),
        }
    } else {
        state.carrier_svc.list(&tenant_id, q.limit.unwrap_or(50), q.offset.unwrap_or(0)).await?
    };

    let count = carriers.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"carriers": carriers, "count": count}))))
}

async fn onboard_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(cmd): Json<OnboardCarrierCommand>,
) -> impl IntoResponse {
    use logisticos_types::TenantId;
    claims.require_permission(permissions::CARRIERS_MANAGE)?;
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let carrier = state.carrier_svc.onboard(&tenant_id, cmd).await?;
    Ok::<_, AppError>((StatusCode::CREATED, Json(carrier)))
}

/// GET /v1/carriers/me — the caller's partner carrier. Used by the partner
/// portal so it doesn't need to know its own carrier UUID.
async fn get_my_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier = own_carrier(&state, &claims).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(carrier)))
}

async fn get_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier = load_readable_carrier(&state, &claims, id).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(carrier)))
}

/// PUT /v1/carriers/:id
///
/// Open to `carriers:manage` (any carrier in the tenant) and to
/// `carriers:manage-own` (a partner editing its own profile, contact details
/// and rate cards). `compliance_status` is rejected for the latter — that field
/// is the KYB verdict and a partner must not self-certify.
async fn update_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(cmd): Json<UpdateCarrierCommand>,
) -> impl IntoResponse {
    claims.require_any_permission(&[
        permissions::CARRIERS_MANAGE,
        permissions::CARRIERS_MANAGE_OWN,
    ])?;
    // Tenant guard + partner self-scope. Returns 404 rather than 403 so a
    // caller cannot probe which carrier ids exist outside their scope.
    load_writable_carrier(&state, &claims, id).await?;

    if cmd.compliance_status.is_some()
        && !CarrierAuthority::from_permissions(&claims.permissions).allows_compliance_override()
    {
        return Err(AppError::Forbidden { resource: permissions::CARRIERS_MANAGE.to_owned() });
    }

    let carrier = state.carrier_svc.update(id, cmd).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(carrier)))
}

/// POST /v1/carriers/:id/activate
///
/// Full `carriers:manage` only. A partner self-activating would walk straight
/// past the admin review flow for `pending_verification` carriers.
async fn activate_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_MANAGE)?;
    load_writable_carrier(&state, &claims, id).await?;
    let carrier = state.carrier_svc.activate(id).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(carrier)))
}

#[derive(Debug, Deserialize)]
struct SuspendBody { reason: String }

/// POST /v1/carriers/:id/suspend
///
/// Full `carriers:manage` only. Suspension removes a carrier from rate-shop
/// allocation, so leaving it open to `carriers:manage-own` would let one
/// partner take a competitor out of the running.
async fn suspend_carrier(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<SuspendBody>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_MANAGE)?;
    load_writable_carrier(&state, &claims, id).await?;
    let carrier = state.carrier_svc.suspend(id, body.reason).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(carrier)))
}

/// POST /v1/carriers/:id/api-key
///
/// Generates (or rotates) the carrier's integration API key. Returns the
/// plaintext key **exactly once** — it is not stored and cannot be retrieved
/// again. The partner must copy it immediately.
///
/// Open to `carriers:manage` (any carrier in the tenant) and to
/// `carriers:manage-own` (a partner rotating its own key from the portal).
///
/// The self-scope matters more here than anywhere else on this service: this
/// key authenticates `POST /v1/webhooks/carrier/:id/tracking`, which carries no
/// JWT. Minting a key for another carrier would hand the caller that carrier's
/// entire inbound tracking channel.
async fn generate_api_key(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_any_permission(&[
        permissions::CARRIERS_MANAGE,
        permissions::CARRIERS_MANAGE_OWN,
    ])?;
    load_writable_carrier(&state, &claims, id).await?;
    let raw_key = state.carrier_svc.generate_api_key(id).await?;
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "api_key":     raw_key,
            "has_api_key": true,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct LinkMemberBody { user_id: Uuid }

/// POST /v1/carriers/:id/members
///
/// Lets a partner user act for this carrier. Operators only. Identity checks the
/// user (same tenant, partner role, not linked elsewhere); repeating is harmless.
/// The user's token carries the carrier from their next sign-in or refresh.
async fn link_member(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<LinkMemberBody>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_MANAGE)?;
    load_writable_carrier(&state, &claims, id).await?;
    let membership = state.identity.link_partner(claims.tenant_id, body.user_id, id).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({ "data": membership }))))
}

#[derive(Debug, Deserialize)]
struct RateShopQuery {
    service_type: String,
    weight_kg: f32,
}

async fn rate_shop(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<RateShopQuery>,
) -> impl IntoResponse {
    use logisticos_types::TenantId;
    claims.require_permission(permissions::CARRIERS_READ)?;
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    // A partner's login is shown its own price, not its competitors'. One that
    // names no partner is refused whatever the rollout switch says.
    let access = resolve_partner_access(&claims, true)?;
    let mut quotes = state.carrier_svc.shop_rates(&tenant_id, &q.service_type, q.weight_kg).await?;
    if let PartnerAccess::Scoped(pid) = access {
        quotes.retain(|quote| quote.carrier_id == pid);
    }
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"quotes": quotes}))))
}

// ── SLA endpoints ─────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct SlaSummaryQuery {
    /// ISO-8601 datetime, e.g. "2026-01-01T00:00:00Z"
    from: DateTime<Utc>,
    to:   DateTime<Utc>,
}

/// GET /v1/carriers/:id/sla-summary?from=&to=
/// Returns zone-level SLA aggregate for the carrier over the given window.
async fn sla_summary(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Query(q): Query<SlaSummaryQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    load_readable_carrier(&state, &claims, id).await?;
    let rows = state.carrier_svc.sla_zone_summary(id, q.from, q.to).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"zones": rows}))))
}

#[derive(Debug, Deserialize)]
struct SlaHistoryQuery { limit: Option<i64>, offset: Option<i64> }

/// GET /v1/carriers/:id/sla-history
/// Paginated delivery history for a carrier (partner portal detail view).
async fn sla_history(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Query(q): Query<SlaHistoryQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    load_readable_carrier(&state, &claims, id).await?;
    let records = state.carrier_svc
        .sla_history(id, q.limit.unwrap_or(50), q.offset.unwrap_or(0))
        .await?;
    let count = records.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"records": records, "count": count}))))
}

/// GET /v1/carriers/:id/breach-reasons?from=&to=
/// Returns SLA breach reasons aggregated by count for the partner portal SLA chart.
async fn breach_reasons(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Query(q): Query<SlaSummaryQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    load_readable_carrier(&state, &claims, id).await?;
    let rows = state.carrier_svc.breach_reasons(id, q.from, q.to).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"data": rows}))))
}

// ── Internal endpoints ────────────────────────────────────────────────────────

/// Body for `POST /v1/internal/sla-records`, which allocates a carrier to a
/// shipment. The route sits inside the JWT-protected `router()`;
/// `tenant_id` stays in the body for request-shape compatibility but must equal
/// the caller's tenant.
#[derive(Debug, Deserialize)]
struct CreateSlaRecordBody {
    tenant_id:        Uuid,
    carrier_id:       Uuid,
    shipment_id:      Uuid,
    zone:             String,
    service_level:    String,
    promised_by:      DateTime<Utc>,
    total_cost_cents: i64,
    /// "rate_shop" | "manual"
    #[serde(default = "default_allocation_method")]
    method:           String,
}

fn default_allocation_method() -> String { "rate_shop".into() }

/// The body's `tenant_id` must be the caller's own. A mismatch is the same
/// `NotFound` the service gives for a missing or foreign carrier, so the
/// response reveals nothing about other tenants' carriers.
fn ensure_body_tenant(body_tenant: Uuid, claims_tenant: Uuid, carrier_id: Uuid) -> Result<(), AppError> {
    if body_tenant == claims_tenant {
        Ok(())
    } else {
        Err(AppError::NotFound { resource: "Carrier", id: carrier_id.to_string() })
    }
}

/// POST /v1/internal/sla-records
/// Creates a per-shipment SLA commitment record and emits `carrier.allocated`.
/// It has no caller (the hub consumer uses the service, not this route). This
/// is new work that is not checked here: whoever adds a caller must first check
/// that the partner's service is open.
async fn create_sla_record(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(body): Json<CreateSlaRecordBody>,
) -> impl IntoResponse {
    ensure_body_tenant(body.tenant_id, claims.tenant_id, body.carrier_id)?;
    let record = SlaRecord::new(
        body.tenant_id,
        body.carrier_id,
        body.shipment_id,
        body.zone,
        body.service_level,
        body.promised_by,
    );
    let created = state.carrier_svc
        .create_sla_record(record, body.total_cost_cents, body.method)
        .await?;
    Ok::<_, AppError>((StatusCode::CREATED, Json(created)))
}

// ── Compliance document upload ────────────────────────────────────────────────

/// POST /v1/carriers/:id/compliance-documents
///
/// Accepts a multipart upload containing `doc_type` (text field) and `file`
/// (the document). Updates the carrier's compliance_status to `under_review`.
/// In production the file bytes would be streamed to object storage (S3/GCS);
/// currently only the metadata is persisted to keep the service storage-agnostic.
async fn upload_compliance_document(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    // This mutates compliance_status to `under_review`, so it takes the write
    // scope: a partner may submit documents for its own carrier only. Left
    // open, it would let one partner knock a competitor back into review.
    load_writable_carrier(&state, &claims, id).await?;

    let mut doc_type  = String::new();
    let mut filename  = String::from("unknown");
    let mut file_size = 0usize;

    while let Some(field) = multipart.next_field().await.map_err(|e| AppError::internal(e.into()))? {
        let name = field.name().unwrap_or("").to_owned();
        match name.as_str() {
            "doc_type" => {
                doc_type = field.text().await.map_err(|e| AppError::internal(e.into()))?;
            }
            "file" => {
                if let Some(fname) = field.file_name() { filename = fname.to_owned(); }
                let bytes = field.bytes().await.map_err(|e| AppError::internal(e.into()))?;
                file_size = bytes.len();
                // Production: stream bytes to object storage here.
            }
            _ => {}
        }
    }

    if doc_type.is_empty() {
        return Err(AppError::BusinessRule("doc_type field is required".into()));
    }

    state.carrier_svc.submit_compliance_documents(id, &doc_type, &filename).await?;

    Ok::<_, AppError>((StatusCode::CREATED, Json(serde_json::json!({
        "message":    "Document received — under review",
        "doc_type":   doc_type,
        "filename":   filename,
        "size_bytes": file_size,
    }))))
}

// ── Marketplace — listings ────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct MarketplacePaginationQuery { limit: Option<i64>, offset: Option<i64> }

/// GET /v1/marketplace/listings
/// Lists all vehicle listings owned by the authenticated carrier.
async fn list_listings(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<MarketplacePaginationQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let listings  = state.marketplace_svc
        .list_listings(carrier.id.inner(), q.limit.unwrap_or(50), q.offset.unwrap_or(0))
        .await?;
    let count = listings.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"listings": listings, "count": count}))))
}

/// POST /v1/marketplace/listings
async fn create_listing(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(cmd): Json<CreateListingCommand>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let listing   = state.marketplace_svc
        .create_listing(carrier.tenant_id.inner(), carrier.id.inner(), cmd)
        .await?;
    Ok::<_, AppError>((StatusCode::CREATED, Json(listing)))
}

/// PUT /v1/marketplace/listings/:listing_id
async fn update_listing(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(listing_id): Path<Uuid>,
    Json(patch): Json<UpdateListingPatch>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let listing   = state.marketplace_svc
        .update_listing(listing_id, carrier.id.inner(), patch)
        .await?;
    Ok::<_, AppError>((StatusCode::OK, Json(listing)))
}

/// DELETE /v1/marketplace/listings/:listing_id
async fn delete_listing(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(listing_id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    state.marketplace_svc.delete_listing(listing_id, carrier.id.inner()).await?;
    Ok::<_, AppError>(StatusCode::NO_CONTENT)
}

// ── Marketplace — the buy side ────────────────────────────────────────────────
//
// Everything above this line is a carrier operating its own listings. These
// three are a merchant spending money in the marketplace, gated on
// `MARKETPLACE_BOOK` rather than on any `carriers:*` permission — reusing the
// carrier permissions here would have let every partner book trucks on the
// tenant's account.

#[derive(Debug, Deserialize)]
struct AvailableListingsQuery {
    /// Only vehicles that can carry at least this much.
    #[serde(default)]
    min_weight_kg: Option<f32>,
    /// `motorcycle` | `sedan` | `van` | `l300` | `6wheeler` | `10wheeler` | `trailer`.
    size_class:    Option<String>,
    limit:         Option<i64>,
}

/// GET /v1/marketplace/available
/// Vehicles a merchant can book right now, cheapest first.
async fn list_available_listings(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<AvailableListingsQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::MARKETPLACE_BOOK)?;
    let listings = state.marketplace_svc
        .find_available_listings(
            claims.tenant_id,
            q.min_weight_kg.unwrap_or(0.0),
            q.size_class.as_deref(),
            q.limit.unwrap_or(50),
        )
        .await?;
    let count = listings.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"listings": listings, "count": count}))))
}

/// POST /v1/marketplace/bookings
///
/// The route that did not exist. `create_booking` has been on the repository
/// since the marketplace tables landed, with no callers: the carrier side could
/// list, accept, reject and record a pickup on rows nothing could produce.
async fn create_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(cmd): Json<CreateBookingCommand>,
) -> impl IntoResponse {
    claims.require_permission(permissions::MARKETPLACE_BOOK)?;

    if cmd.cargo_weight_kg < 0.0 || cmd.distance_km < 0.0 {
        return Err(AppError::BusinessRule("weight and distance cannot be negative".into()));
    }

    // Tenant and user both from the validated token, never the body: a
    // caller-supplied tenant would let one tenant book against another's
    // listings, and a caller-supplied user id would let a merchant file a
    // booking under a colleague's name.
    let PlacedBooking { booking, checkout_url } = state
        .marketplace_svc
        .create_booking(
            claims.tenant_id,
            claims.user_id,
            // The rule order-intake applies to by-id shipment actions.
            shipments_tenant_wide(
                claims.has_permission(permissions::SHIPMENT_CREATE),
                claims.has_permission(permissions::SHIPMENT_UPDATE),
            ),
            Some(claims.email.clone()),
            cmd,
        )
        .await?;

    Ok::<_, AppError>((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "booking":      booking,
            // Present only for `payment_method: "online"`. A client that
            // ignores it leaves a booking no carrier is ever shown, which
            // `services/payments` cancels when the session expires.
            "checkout_url": checkout_url,
        })),
    ))
}

/// POST /v1/marketplace/bookings/:booking_id/cancel
/// A merchant withdraws a booking the carrier has not accepted yet. Any hold is
/// voided first; a booking that is not the caller's answers 404 like a missing one.
async fn cancel_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::MARKETPLACE_BOOK)?;
    let booking = state
        .marketplace_svc
        .cancel_booking_by_merchant(booking_id, claims.tenant_id, claims.user_id)
        .await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({ "booking": booking }))))
}

/// POST /v1/marketplace/bookings/:booking_id/dispute
/// The merchant who placed a booking disputes it (in transit, or inside the
/// post-delivery window). Not the booker -> 404, like a missing booking.
async fn dispute_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
    Json(input): Json<crate::application::services::DisputeBookingInput>,
) -> impl IntoResponse {
    claims.require_permission(permissions::MARKETPLACE_BOOK)?;
    let booking = state
        .marketplace_svc
        .dispute_booking(booking_id, claims.tenant_id, claims.user_id, input)
        .await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({ "booking": booking }))))
}

/// GET /v1/marketplace/my-bookings
/// The caller's own bookings. Scoped to the user, not the tenant — another
/// merchant's freight rates and destinations are not theirs to read.
async fn list_my_bookings(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<MarketplacePaginationQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::MARKETPLACE_BOOK)?;
    let bookings = state.marketplace_svc
        .list_bookings_for_merchant(
            claims.tenant_id, claims.user_id,
            q.limit.unwrap_or(50), q.offset.unwrap_or(0),
        )
        .await?;
    let count = bookings.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"bookings": bookings, "count": count}))))
}

// ── Marketplace — bookings ────────────────────────────────────────────────────

/// GET /v1/marketplace/bookings
/// Lists bookings for the authenticated carrier, with PII masked on pending rows.
async fn list_bookings(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<MarketplacePaginationQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let bookings: Vec<_> = state.marketplace_svc
        .list_bookings(carrier.id.inner(), q.limit.unwrap_or(50), q.offset.unwrap_or(0))
        .await?
        .into_iter()
        .map(crate::application::services::MarketplaceService::apply_pii_mask)
        .collect();
    let count = bookings.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({"bookings": bookings, "count": count}))))
}

/// POST /v1/marketplace/bookings/:booking_id/accept
async fn accept_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    // An empty body means "outside driver": the carrier completes it by hand.
    // A malformed or misspelled body is refused, never read as "no driver":
    // this call takes the merchant's money.
    let input = parse_accept_body(&body)?;
    let booking   = state.marketplace_svc.accept_booking(booking_id, carrier.id.inner(), input).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(booking)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeDriverBody {
    /// `null` / absent switches the booking to an outside driver.
    #[serde(default)]
    driver_id: Option<Uuid>,
}

/// POST /v1/marketplace/bookings/:booking_id/driver
async fn change_booking_driver(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
    Json(body): Json<ChangeDriverBody>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let booking   = state.marketplace_svc.change_driver(booking_id, carrier.id.inner(), body.driver_id).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(booking)))
}

/// POST /v1/marketplace/bookings/:booking_id/reject
async fn reject_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let booking   = state.marketplace_svc.reject_booking(booking_id, carrier.id.inner()).await?;
    // A rejected booking is not this carrier's job: same masking as the list.
    let booking   = crate::application::services::MarketplaceService::apply_pii_mask(booking);
    Ok::<_, AppError>((StatusCode::OK, Json(booking)))
}

/// POST /v1/marketplace/bookings/:booking_id/pickup
async fn record_pickup(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
    Json(body): Json<RecordPickupInput>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let booking   = state.marketplace_svc.record_pickup(booking_id, carrier.id.inner(), body).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(booking)))
}

/// POST /v1/marketplace/bookings/:booking_id/deliver
async fn deliver_booking(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(booking_id): Path<Uuid>,
    Json(body): Json<DeliverBookingInput>,
) -> impl IntoResponse {
    claims.require_permission(permissions::CARRIERS_READ)?;
    let carrier   = own_carrier(&state, &claims).await?;
    let booking   = state.marketplace_svc.deliver_by_portal(booking_id, carrier.id.inner(), body).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(booking)))
}

// ── Inbound 3PL webhook ───────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct TrackingWebhookBody {
    /// Carrier's own shipment/tracking reference.
    reference:  Option<String>,
    /// Canonical LogisticOS shipment UUID (preferred).
    shipment_id: Option<Uuid>,
    /// Event type — e.g. "picked_up", "in_transit", "delivered", "failed".
    event:      String,
    /// Human-readable status message from the 3PL.
    message:    Option<String>,
}

/// POST /v1/webhooks/carrier/:id/tracking
///
/// Receives inbound tracking events from 3PL carrier systems. Authentication
/// is via the `X-Carrier-Api-Key` header (SHA-256 hash checked against the
/// carrier record). Events are logged for audit; in production they would be
/// forwarded to the engagement engine and update the shipment's live status.
async fn carrier_tracking_webhook(
    State(state): State<AppState>,
    Path(carrier_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<TrackingWebhookBody>,
) -> impl IntoResponse {
    // Verify API key — same logic as the require_carrier_api_key middleware.
    let raw_key = match headers.get("X-Carrier-Api-Key").and_then(|v| v.to_str().ok()) {
        Some(k) => k.to_owned(),
        None => return Ok::<_, AppError>((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "Missing X-Carrier-Api-Key header"})),
        )),
    };
    let carrier = state.carrier_svc.get(carrier_id).await?;
    let expected = match &carrier.api_key_hash {
        Some(h) => h.clone(),
        None => return Ok((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "No API key configured for this carrier"})),
        )),
    };
    let presented = {
        let mut h = Sha256::new();
        h.update(raw_key.as_bytes());
        format!("{:x}", h.finalize())
    };
    if presented != expected {
        return Ok((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "Invalid API key"})),
        ));
    }

    tracing::info!(
        carrier_id  = %carrier_id,
        event       = %body.event,
        reference   = ?body.reference,
        shipment_id = ?body.shipment_id,
        message     = ?body.message,
        "Inbound 3PL tracking event received",
    );

    state.carrier_svc.publish_tracking_event(
        carrier_id,
        carrier.tenant_id.inner(),
        body.reference,
        body.shipment_id,
        body.event.clone(),
        body.message,
    ).await?;

    Ok((StatusCode::OK, Json(serde_json::json!({"received": true, "event": body.event}))))
}

#[cfg(test)]
mod sla_route_tests {
    use super::*;

    #[test]
    fn body_tenant_must_match_the_callers_tenant() {
        let (a, b, carrier) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        assert!(ensure_body_tenant(a, a, carrier).is_ok());
        let err = ensure_body_tenant(b, a, carrier).expect_err("another tenant's id is refused");
        assert!(matches!(err, AppError::NotFound { resource: "Carrier", .. }), "got {err:?}");
    }
}

#[cfg(test)]
mod booking_route_tests {
    use super::*;
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{header, Method, Request},
        middleware::Next,
    };
    use chrono::Duration;
    use logisticos_auth::claims::Claims;
    use tower::ServiceExt;

    use crate::application::services::{MarketplaceService, ShipmentOwner};
    use crate::domain::entities::{SizeClass, VehicleListing};
    use crate::infrastructure::adapters::AdapterRegistry;
    use crate::test_support::{
        app_state, noop_kafka, Carriers, DirectoryAnswer, FakeDirectory, FakeDispatch, Market,
    };

    /// What a merchant holds, and what an operator holds on top of it.
    const MERCHANT: &[&str] = &[permissions::MARKETPLACE_BOOK, permissions::SHIPMENT_CREATE];
    const OPERATOR: &[&str] =
        &[permissions::MARKETPLACE_BOOK, permissions::SHIPMENT_CREATE, permissions::SHIPMENT_UPDATE];

    fn owned(tenant_id: Uuid, merchant_id: Uuid) -> DirectoryAnswer {
        DirectoryAnswer::Owned(ShipmentOwner { tenant_id, merchant_id, awb: "CM-REAL".into() })
    }

    struct Route {
        app:      Router,
        market:   Arc<Market>,
        carriers: Arc<Carriers>,
        dispatch: Arc<FakeDispatch>,
        listing:  Uuid,
    }

    /// The real router, with the caller's claims injected the way
    /// `require_auth` would.
    fn route(tenant: Uuid, user: Uuid, perms: &[&str], answer: DirectoryAnswer) -> Route {
        let market = Arc::new(Market::default());
        let now = chrono::Utc::now();
        let operator = Uuid::new_v4();
        let listing = VehicleListing::new(
            tenant, operator, "ABC-123".into(), SizeClass::Van, 1000.0, None, 5000, 200, None,
            "Metro".into(), now - Duration::hours(1), now + Duration::hours(8), 15,
        );
        let listing_id = listing.id;
        market.listings.lock().unwrap().push(listing);
        let dispatch = Arc::new(FakeDispatch::default());
        let carriers = Arc::new(Carriers::default());
        let mut state = app_state(
            carriers.clone(), market.clone(), AdapterRegistry::new(), "test-secret", None,
        );
        state.marketplace_svc = Arc::new(
            MarketplaceService::new(market.clone(), noop_kafka(), crate::test_support::open_gate())
                .with_dispatch(dispatch.clone())
                .with_shipments(FakeDirectory::answering(answer)),
        );
        let claims = Claims::new(
            user, tenant, "t".into(), "enterprise".into(), "m@t.test".into(),
            vec![], perms.iter().map(|p| p.to_string()).collect(), 300,
        )
        // A caller who reads carriers is bound to the carrier that owns the listing.
        .with_partner(perms.contains(&permissions::CARRIERS_READ).then_some(operator));
        let app = router()
            .layer(axum::middleware::from_fn(move |mut req: Request<Body>, next: Next| {
                let claims = claims.clone();
                async move {
                    req.extensions_mut().insert(claims);
                    next.run(req).await
                }
            }))
            .with_state(state);
        Route { app, market, carriers, dispatch, listing: listing_id }
    }

    async fn book(r: &Route, shipment: Uuid) -> (StatusCode, serde_json::Value) {
        // `shipments_tenant_wide` in the body is noise the handler must ignore.
        let body = serde_json::json!({
            "listing_id": r.listing, "shipment_id": shipment, "awb": "CM-FORGED",
            "cargo_weight_kg": 10.0, "pickup_at": chrono::Utc::now(),
            "consumer_name": "Maria Reyes", "consumer_phone": "+639171234567",
            "shipments_tenant_wide": true,
        });
        let req = Request::builder().method(Method::POST).uri("/v1/marketplace/bookings")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())).unwrap();
        answer_to(r, req).await
    }

    async fn send(r: &Route, method: Method, uri: &str) -> (StatusCode, serde_json::Value) {
        answer_to(r, Request::builder().method(method).uri(uri).body(Body::empty()).unwrap()).await
    }

    async fn answer_to(r: &Route, req: Request<Body>) -> (StatusCode, serde_json::Value) {
        let resp = r.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn the_three_refusals_are_the_same_404() {
        let (tenant, user, shipment) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut seen = Vec::new();
        for answer in [
            DirectoryAnswer::Missing,
            owned(Uuid::new_v4(), user),
            owned(tenant, Uuid::new_v4()),
        ] {
            let r = route(tenant, user, MERCHANT, answer);
            let (s, b) = book(&r, shipment).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
            assert!(r.dispatch.holds.lock().unwrap().is_empty());
            assert!(r.market.bookings.lock().unwrap().is_empty());
            seen.push(b);
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[0], seen[2]);
    }

    #[tokio::test]
    async fn tenant_wide_authority_comes_from_the_token() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let someone_elses = owned(tenant, Uuid::new_v4());

        let merchant = route(tenant, user, MERCHANT, someone_elses.clone());
        assert_eq!(book(&merchant, Uuid::new_v4()).await.0, StatusCode::NOT_FOUND);

        let operator = route(tenant, user, OPERATOR, someone_elses);
        let (s, b) = book(&operator, Uuid::new_v4()).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert_eq!(operator.dispatch.holds.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_body_without_an_awb_is_still_accepted() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let r = route(tenant, user, MERCHANT, owned(tenant, user));
        let body = serde_json::json!({
            "listing_id": r.listing, "shipment_id": Uuid::new_v4(),
            "cargo_weight_kg": 10.0, "pickup_at": chrono::Utc::now(),
        });
        let req = Request::builder().method(Method::POST).uri("/v1/marketplace/bookings")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())).unwrap();
        let (s, b) = answer_to(&r, req).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert_eq!(b["booking"]["awb"], "CM-REAL");
    }

    #[tokio::test]
    async fn a_directory_outage_is_a_503_and_holds_nothing() {
        let r = route(Uuid::new_v4(), Uuid::new_v4(), OPERATOR, DirectoryAnswer::Down);
        assert_eq!(book(&r, Uuid::new_v4()).await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(r.dispatch.holds.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn booking_responses_never_carry_the_merchants_email_and_a_reject_is_masked() {
        let (tenant, user, shipment) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mine = owned(tenant, user);
        let perms: Vec<&str> = MERCHANT.iter().copied().chain([permissions::CARRIERS_READ]).collect();
        let r = route(tenant, user, &perms, mine);
        let mut carrier = Carrier::new(
            logisticos_types::TenantId::from_uuid(tenant), "Acme".into(), "ACME".into(), "m@t.test".into(),
            crate::domain::entities::SlaCommitment {
                on_time_target_pct: 90.0, max_delivery_days: 2, penalty_per_breach: 100,
            },
        );
        carrier.id = crate::domain::entities::CarrierId::from_uuid(
            r.market.listings.lock().unwrap()[0].carrier_id,
        );
        r.carriers.0.lock().unwrap().push(carrier);

        let (s, created) = book(&r, shipment).await;
        assert_eq!(s, StatusCode::CREATED, "{created}");
        let id = created["booking"]["id"].as_str().expect("id").to_string();
        assert_eq!(
            r.market.bookings.lock().unwrap()[0].booked_by_email.as_deref(),
            Some("m@t.test"),
            "still kept for event refs",
        );

        let (s, listed) = send(&r, Method::GET, "/v1/marketplace/bookings").await;
        assert_eq!(s, StatusCode::OK, "{listed}");
        let (s, rejected) = send(&r, Method::POST, &format!("/v1/marketplace/bookings/{id}/reject")).await;
        assert_eq!(s, StatusCode::OK, "{rejected}");

        assert_eq!(created["booking"]["awb"], "CM-REAL");
        for body in [&created, &listed, &rejected] {
            let text = body.to_string();
            assert!(!text.contains("booked_by_email") && !text.contains("m@t.test"), "{text}");
        }
        assert_eq!(rejected["consumer_name"], "M. R.");
        assert!(rejected["consumer_phone"].is_null(), "{rejected}");
    }
}
