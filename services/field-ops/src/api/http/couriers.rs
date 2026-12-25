use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use logisticos_auth::middleware::AuthClaims;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::http::AppState;
use crate::application::services::dispatch_service::DeliveryOutcome;
use crate::domain::entities::{
    ExceptionReason, ExceptionResolution, OpenException, ProductKey, ResolveOutcome,
};

#[derive(Debug, Deserialize)]
pub struct OfferRequest {
    pub product:      ProductKey,
    pub external_ref: Uuid,
    pub lat:          f64,
    pub lng:          f64,
    #[serde(default = "default_radius_km")]
    pub radius_km:    f64,
    #[serde(default = "default_fanout")]
    pub fanout:       i64,
    /// What the courier earns. Declared by the offering product — field-ops
    /// stores and credits it without interpreting how it was priced.
    #[serde(default)]
    pub trip_cents:   i64,
    #[serde(default)]
    pub tip_cents:    i64,
    /// Cash to collect at the door. Defaults to 0 — a product that says nothing
    /// is saying "nothing to collect", which is the safe reading: a courier is
    /// never asked to collect an amount nobody declared.
    #[serde(default)]
    pub cod_amount_cents: i64,
    /// What the courier is paid if ops rules the delivery failed. Declared by
    /// the product, like `trip_cents`. 0 (the default) means no fee.
    #[serde(default)]
    pub attempt_fee_cents: i64,
    /// What the courier should see before claiming. Opaque to this service --
    /// stored and returned verbatim, never read. Optional: a product that
    /// supplies nothing still gets its job offered.
    #[serde(default)]
    pub offer_card: Option<serde_json::Value>,
    /// The pickups this job consists of, as opaque ids. Optional: a job with
    /// none is not checked for collections.
    #[serde(default)]
    pub pickup_refs: Vec<Uuid>,
}

const MAX_PICKUP_REFS: usize = 50;

fn default_radius_km() -> f64 { 5.0 }
fn default_fanout() -> i64 { 5 }

#[derive(Debug, Serialize)]
pub struct OfferResponse {
    pub assignment_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
struct EarningEntry {
    kind:         String,
    /// Signed, as stored: credits positive, payouts negative, so a client
    /// summing the list gets the balance and cannot disagree with it.
    amount_cents: i64,
    external_ref: Option<Uuid>,
    at:           chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
struct EarningsResponse {
    period:        String,
    balance_cents: i64,
    entries:       Vec<EarningEntry>,
}

#[derive(Debug, Deserialize)]
pub struct SupplyQuery {
    lat: f64,
    lng: f64,
    #[serde(default = "default_supply_radius")]
    radius_km: f64,
}

fn default_supply_radius() -> f64 { 5.0 }

#[derive(Debug, Serialize)]
struct SupplyResponse {
    /// Couriers who could be offered this job right now. Capped — see
    /// `supply_near`. Zero is a real answer, not an error.
    available: usize,
}

#[derive(Debug, Serialize)]
struct OfferSummary {
    assignment_id: Uuid,
    product:       String,
    external_ref:  Uuid,
    /// What the offering product declared this job pays. The courier decides
    /// with this in front of them, so it is on the list, not behind a claim.
    trip_cents:    i64,
    tip_cents:     i64,
    /// Cash the courier will be holding if they take this. On the list for the
    /// same reason the pay is: it changes whether someone wants the job.
    cod_amount_cents: i64,
    /// The product's own summary, forwarded untouched. `None` when the product
    /// supplied none; the app renders the offer without it rather than hiding it.
    offer_card:    Option<serde_json::Value>,
    offered_at:    chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
struct MyOffersResponse {
    offers: Vec<OfferSummary>,
    /// The job the caller holds. Always sent, `null` when none, so the app can
    /// tell that from an older server.
    claimed: Option<ClaimedJob>,
    /// `awaiting_approval` or `suspended` when ops' lever keeps the list empty,
    /// so the app does not say it is watching for offers that cannot come.
    block_reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct ClaimedJob {
    assignment_id: Uuid,
    external_ref:  Uuid,
    product:       String,
}

#[derive(Debug, Serialize)]
struct ClaimResponse {
    pub won: bool,
}

#[derive(Debug, Deserialize)]
pub struct CollectedRequest {
    pub vendor_id: Uuid,
    /// Hardware clock at the scan. SLA maths uses this rather than server
    /// receipt time, so a slow upload is not billed to the courier.
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct ArrivedRequest {
    /// Opaque to this tier. The product that offered the job knows whether it
    /// names a vendor or a customer.
    pub stop_ref: Uuid,
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

/// A courier reporting that this job cannot be completed.
#[derive(Debug, Deserialize)]
pub struct ExceptionRequest {
    /// One of `ExceptionReason`'s wire strings. An unknown value is a 400 and
    /// not a stored row: the set is closed so ops triage can rely on it.
    pub reason: String,
    #[serde(default)]
    pub note: Option<String>,
    /// D4: where the goods ended up, in the courier's own words, until a return
    /// leg exists to model it properly.
    #[serde(default)]
    pub goods_disposition: Option<String>,
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lng: Option<f64>,
    /// Generated once by the app at the moment of the tap and reused for every
    /// offline replay of it. Required: without it a retry is a second exception
    /// in the ops queue for one real failure.
    pub client_ref: Uuid,
    #[serde(default)]
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

/// One open exception, as the ops console reads it.
#[derive(Debug, Serialize)]
pub struct OpenExceptionRow {
    pub id: Uuid,
    pub assignment_id: Uuid,
    pub courier_id: Uuid,
    pub courier_name: String,
    /// The offering product's job id (for OmniDeliv, the order id).
    pub external_ref: Uuid,
    pub product: String,
    pub reason: String,
    pub note: Option<String>,
    pub goods_disposition: Option<String>,
    pub capture_lat: Option<f64>,
    pub capture_lng: Option<f64>,
    /// The courier's clock at the tap. Null when the report did not come from a
    /// device, and the value to measure response time from when it is present.
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    pub server_timestamp: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize)]
pub struct DeliveredRequest {
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct PositionRequest {
    pub lat:              f64,
    pub lng:              f64,
    pub device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

// Every route is namespaced under `/v1/field-ops` because this is a platform
// tier, not a product service: the same paths are reachable by more than one
// product, and a flat resource name would collide with whichever product
// claimed it first. `/v1/assignments` is already owned by dispatch and called
// in production by the driver app (`PUT /v1/assignments/:id/accept`), so an
// unprefixed `/v1/assignments/offer` resolves to dispatch at the gateway and
// never reaches this service. The prefix is also stable under every gateway
// topology Plan 11 might land — one gateway, per-product gateways, or
// host-based routing — so it does not need revisiting when that lands.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/field-ops/assignments/offer", post(offer))
        .route("/v1/field-ops/assignments/withdraw", post(withdraw))
        .route("/v1/field-ops/assignments/mine", get(my_offers))
        .route("/v1/field-ops/assignments/:id/claim", post(claim))
        .route("/v1/field-ops/assignments/:id/arrived", post(arrived))
        .route("/v1/field-ops/assignments/:id/collected", post(collected))
        .route("/v1/field-ops/assignments/:id/delivered", post(delivered))
        .route("/v1/field-ops/assignments/:id/exception", post(raise_exception))
        .route("/v1/field-ops/admin/jobs/:external_ref/report", post(report_job))
        .route("/v1/field-ops/admin/exceptions", get(list_open_exceptions))
        .route("/v1/field-ops/admin/exceptions/:id/resolve", post(resolve_exception))
        .route("/v1/field-ops/assignments/:id/position", get(assignment_position))
        .route("/v1/field-ops/couriers/register", post(register))
        .route("/v1/field-ops/couriers/me/status", post(set_status))
        .route("/v1/field-ops/couriers/me/earnings", get(my_earnings))
        .route("/v1/field-ops/admin/couriers", get(list_couriers))
        .route("/v1/field-ops/admin/couriers/:id/active", post(set_courier_active))
        .route("/v1/field-ops/admin/payouts/preview", get(preview_payout))
        .route("/v1/field-ops/admin/payouts/run", post(run_payout))
        .route("/v1/field-ops/couriers/supply", get(supply))
        .route("/v1/field-ops/couriers/:id/position", post(position))
}

// Tenant comes from the validated JWT on every handler below, never from the
// body, a path segment, or shared app state. This service has no database-level
// isolation — the tenant_id bound into each repository query is the whole of
// it — so a tenant the caller could name would be no isolation at all.

async fn offer(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<OfferRequest>,
) -> Result<Json<OfferResponse>, StatusCode> {
    if !claims.has_permission(OFFER_JOBS) {
        return Err(StatusCode::FORBIDDEN);
    }
    if req.attempt_fee_cents < 0 || req.pickup_refs.len() > MAX_PICKUP_REFS {
        return Err(StatusCode::BAD_REQUEST);
    }
    let offers = st
        .dispatch
        .offer_to_nearest(
            claims.tenant_id, req.product, req.external_ref,
            req.lat, req.lng, req.radius_km, req.fanout,
            req.trip_cents, req.tip_cents, req.cod_amount_cents, req.offer_card,
            req.attempt_fee_cents, req.pickup_refs,
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "offer failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(OfferResponse { assignment_ids: offers.iter().map(|a| a.id).collect() }))
}

/// Permission a product service needs to withdraw offers. Couriers never hold
/// it: a courier able to withdraw a job could empty other couriers' inboxes.
pub const WITHDRAW_OFFERS: &str = "field-ops:withdraw-offers";

/// Permission a product service needs to offer a job. The offer declares what
/// the courier is paid and collects, so no user role carries it.
pub const OFFER_JOBS: &str = "field-ops:offer-jobs";

#[derive(Debug, Deserialize)]
pub struct WithdrawRequest {
    pub product:      ProductKey,
    pub external_ref: Uuid,
    /// The job is over, not only its offers: also free a courier who claimed it
    /// and collected nothing.
    #[serde(default)]
    pub release_claimed: bool,
}

#[derive(Debug, Serialize)]
pub struct WithdrawResponse {
    pub withdrawn: u64,
}

/// `POST /v1/field-ops/assignments/withdraw` — the offering product says the
/// job is gone. Expires its still-open offers; a claimed one is left alone
/// unless `release_claimed` is asked.
/// Tenant from the token, like every route here.
async fn withdraw(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<WithdrawRequest>,
) -> Result<Json<WithdrawResponse>, StatusCode> {
    if !claims.has_permission(WITHDRAW_OFFERS) {
        return Err(StatusCode::FORBIDDEN);
    }
    let withdrawn = st
        .dispatch
        .withdraw_offers(claims.tenant_id, &req.product, req.external_ref)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "withdraw failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    // After the offers, so nobody can claim between the two.
    if req.release_claimed {
        let released = st
            .dispatch
            .release_claims(claims.tenant_id, &req.product, req.external_ref)
            .await
            .map_err(|e| {
                tracing::error!(err = %e, "claim release failed");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        if released > 0 {
            tracing::warn!(external_ref = %req.external_ref, released,
                "released a claimed job: the product ended it before any pickup");
        }
    }
    Ok(Json(WithdrawResponse { withdrawn }))
}

/// `POST /v1/field-ops/couriers/me/status` — go on or off duty.
///
/// The courier is resolved from the token. There is deliberately no id in the
/// path: a courier may only start their own shift, and an id a caller could
/// name would let one courier put another into the dispatch pool.
///
/// 404 when the caller holds no courier row in this tenant, matching `claim`
/// and the milestone routes — a foreign or absent id reads as nonexistent
/// rather than forbidden, so ids cannot be probed.
#[derive(Debug, Deserialize)]
pub struct SetStatusRequest {
    /// `true` to go on duty. A boolean rather than the status string because
    /// `assigned` and `on_break` are the service's to set, not a courier's.
    pub available: bool,
}

async fn set_status(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<SetStatusRequest>,
) -> Result<StatusCode, StatusCode> {
    let updated = st
        .dispatch
        .set_availability(claims.tenant_id, claims.user_id, req.available)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "setting courier availability failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if updated {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

/// What the next payout run would do, before anyone presses the button.
///
/// Gated on `payments:read`. The run itself is gated by nothing but
/// `require_auth` today and says so in its own comment; a *preview* is
/// read-only, so this is the half that can be locked down without changing the
/// behaviour of an endpoint other things already call.
#[derive(Debug, Deserialize)]
pub struct PayoutPreviewQuery {
    /// Defaults to the current ISO week, the same period the run defaults to.
    pub period: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PayoutPreviewRow {
    pub courier_id:      Uuid,
    pub balance_cents:   i64,
    /// Across every week, not only the one being paid.
    pub cash_held_cents: i64,
    /// `pay` | `holding_cash` | `nothing_owed` — computed by the same function
    /// the run uses, never re-derived in the client.
    pub disposition:     &'static str,
    /// What this courier would actually receive. Zero unless `disposition` is
    /// `pay`.
    pub payable_cents:   i64,
}

#[derive(Debug, Serialize)]
pub struct PayoutPreviewResponse {
    pub period:        String,
    pub rows:          Vec<PayoutPreviewRow>,
    /// The batch total, so ops sees the number before authorising it.
    pub payable_cents: i64,
}

async fn preview_payout(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<PayoutPreviewQuery>,
) -> Result<Json<PayoutPreviewResponse>, StatusCode> {
    if !claims.has_permission(logisticos_auth::rbac::permissions::PAYMENTS_READ) {
        return Err(StatusCode::FORBIDDEN);
    }

    let period = q.period.unwrap_or_else(crate::application::services::current_period);
    let previewed = st
        .dispatch
        .preview_payout(claims.tenant_id, &period)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "payout preview failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let rows: Vec<PayoutPreviewRow> = previewed
        .into_iter()
        .map(|(l, held, d)| {
            let (disposition, payable) = match d {
                crate::application::services::PayoutDisposition::Pay(a) => ("pay", a),
                crate::application::services::PayoutDisposition::HoldingCash(_) => ("holding_cash", 0),
                crate::application::services::PayoutDisposition::NothingOwed => ("nothing_owed", 0),
            };
            PayoutPreviewRow {
                courier_id:      l.courier_id,
                balance_cents:   l.balance_cents,
                cash_held_cents: held,
                disposition,
                payable_cents:   payable,
            }
        })
        .collect();

    let payable_cents = rows.iter().map(|r| r.payable_cents).sum();
    Ok(Json(PayoutPreviewResponse { period, rows, payable_cents }))
}

/// The ops roster.
///
/// Unlike `couriers/supply`, which is a count for a product deciding whether it
/// can promise a delivery, this is a list for the humans who run the fleet — so
/// it deliberately includes the suspended, the offline and the never-seen.
///
/// Gated on `drivers:read`, which `admin` and `tenant_admin` both hold by
/// default. A permission no role can be granted produces a clean 403 that reads
/// as "you lack access" and sends everyone hunting in the wrong place.
#[derive(Debug, Deserialize)]
pub struct RosterQuery {
    #[serde(default = "default_roster_limit")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

fn default_roster_limit() -> i64 { 50 }

#[derive(Debug, Serialize)]
pub struct CourierRow {
    pub id:           Uuid,
    pub user_id:      Uuid,
    pub first_name:   String,
    pub last_name:    String,
    pub phone:        String,
    pub status:       String,
    pub is_active:    bool,
    pub vehicle_type: Option<String>,
    pub zone:         Option<String>,
    pub last_lat:     Option<f64>,
    pub last_lng:     Option<f64>,
    pub last_seen_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Both flags matter and neither implies the other: a courier is offered
    /// work only when `is_active` **and** `status = available` — and, once
    /// enforcement is on, when compliance clears them too.
    pub dispatchable: bool,
    /// When ops first approved them; null if never.
    pub approved_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Which of the several independent reasons is keeping this courier from
    /// being offered work: `awaiting_approval`, `suspended`, `off_duty`,
    /// `compliance`, or absent when nothing is. They look identical from outside, and answering "why is
    /// this courier not getting jobs?" is the whole job of this screen.
    ///
    /// Note it does **not** cover a stale GPS fix. `find_available_near` joins
    /// on a position recorded in the last 10 minutes, so a courier who is
    /// active, on duty and cleared can still never be found. That reason lives
    /// in the query, not on the row, and `last_seen_at` is what shows it.
    pub block_reason: Option<&'static str>,
    /// What compliance last said, verbatim. `None` means compliance has never
    /// spoken about this courier — which is not the same as clearing them, and
    /// is the state every courier registered before this shipped is in.
    pub compliance_status: Option<String>,
    /// Whether compliance permits assigning them. True for an unknown courier:
    /// unknown fails open.
    pub compliance_assignable: bool,
}

#[derive(Debug, Serialize)]
pub struct RosterResponse {
    pub couriers: Vec<CourierRow>,
}

async fn list_couriers(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<RosterQuery>,
) -> Result<Json<RosterResponse>, StatusCode> {
    if !claims.has_permission(logisticos_auth::rbac::permissions::DRIVER_READ) {
        return Err(StatusCode::FORBIDDEN);
    }

    let couriers = st
        .dispatch
        .list_couriers(claims.tenant_id, q.limit, q.offset)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "listing couriers failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    // Read from the service rather than re-read from config here: the roster
    // must answer with the same policy the dispatcher applies, and a second
    // source for that flag is how a screen starts promising work the dispatcher
    // then withholds.
    let enforce_compliance = st.dispatch.enforces_compliance();

    Ok(Json(RosterResponse {
        couriers: couriers
            .into_iter()
            .map(|c| CourierRow {
                // Asked with the deployment's real setting, so the column says
                // what will actually happen rather than what a future rollout
                // would do. `block_reason` carries the nuance.
                dispatchable: c.is_dispatchable(enforce_compliance),
                block_reason: c.dispatch_block(enforce_compliance).map(|b| b.code()),
                compliance_status:     c.compliance_status.clone(),
                compliance_assignable: c.compliance_assignable,
                id:           c.id,
                user_id:      c.user_id,
                first_name:   c.first_name,
                last_name:    c.last_name,
                phone:        c.phone,
                status:       c.status.as_str().to_string(),
                is_active:    c.is_active,
                approved_at:  c.approved_at,
                vehicle_type: c.vehicle_type,
                zone:         c.zone,
                last_lat:     c.last_lat,
                last_lng:     c.last_lng,
                last_seen_at: c.last_seen_at,
            })
            .collect(),
    }))
}

/// Approve, suspend or reinstate a courier.
///
/// Not the same lever as the courier's own duty toggle, and deliberately so:
/// `is_dispatchable` requires both, so a suspended courier can go on duty all
/// day and still never be offered a job. Reinstating does not clock them on.
///
/// 404 for a courier in another tenant — this service has no row-level
/// security, so a foreign id must read as absent rather than forbidden.
#[derive(Debug, Deserialize)]
pub struct SetActiveRequest {
    pub active: bool,
}

async fn set_courier_active(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(courier_id): Path<Uuid>,
    Json(req): Json<SetActiveRequest>,
) -> Result<StatusCode, StatusCode> {
    if !claims.has_permission(logisticos_auth::rbac::permissions::DRIVER_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }

    let updated = st
        .dispatch
        .set_courier_active(claims.tenant_id, courier_id, req.active, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "suspending or reinstating a courier failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if updated {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

/// `GET /v1/field-ops/assignments/mine` — what this courier has been offered.
///
/// The courier is resolved from the token, never from a query parameter: an id
/// the caller could name would let one courier read another's work queue.
async fn my_offers(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<MyOffersResponse>, StatusCode> {
    let offers = st
        .dispatch
        .offers_for_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "listing offers failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let claimed = st
        .dispatch
        .claimed_for_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "reading the claimed job failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let block = st
        .dispatch
        .activation_block(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "reading the courier's activation failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(MyOffersResponse {
        block_reason: block.map(|b| b.code()),
        claimed: claimed.map(|a| ClaimedJob {
            assignment_id: a.id,
            external_ref:  a.external_ref,
            product:       a.product.as_str().to_string(),
        }),
        offers: offers
            .iter()
            .map(|a| OfferSummary {
                assignment_id: a.id,
                product:       a.product.as_str().to_string(),
                external_ref:  a.external_ref,
                trip_cents:    a.trip_cents,
                tip_cents:     a.tip_cents,
                cod_amount_cents: a.cod_amount_cents,
                offer_card:    a.offer_card.clone(),
                offered_at:    a.offered_at,
            })
            .collect(),
    }))
}

async fn claim(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<ClaimResponse>, StatusCode> {
    // A lost race is 200 { won: false }, not an error status. The client needs
    // to distinguish "someone else got it" from "the request failed".
    let won = st.dispatch.claim(claims.tenant_id, claims.user_id, id).await.map_err(|e| {
        tracing::error!(err = %e, "claim failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(ClaimResponse { won }))
}

/// `GET /v1/field-ops/couriers/me/earnings` — this period's ledger.
///
/// The courier comes from the token. Until now the only way to see whether a
/// delivery had actually been paid was to open psql, which meant a courier
/// could not answer their own most basic question.
async fn my_earnings(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<EarningsResponse>, StatusCode> {
    let ledger = st
        .dispatch
        .earnings_for_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "earnings lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    // No ledger yet is a zero, not a 404: a courier who has started a shift and
    // not yet been paid has earnings, and they are nil.
    let Some(l) = ledger else {
        return Ok(Json(EarningsResponse {
            period:        crate::application::services::current_period(),
            balance_cents: 0,
            entries:       Vec::new(),
        }));
    };

    Ok(Json(EarningsResponse {
        period:        l.period.clone(),
        balance_cents: l.balance_cents,
        entries: l
            .entries
            .iter()
            .map(|e| EarningEntry {
                kind:         format!("{:?}", e.kind).to_lowercase(),
                amount_cents: e.amount_cents,
                external_ref: e.external_ref,
                at:           e.created_at,
            })
            .collect(),
    }))
}

/// `POST /v1/field-ops/couriers/register` — a courier signs up.
///
/// The user comes from the token, so nobody can register on someone else's
/// behalf. Registers **offline**: going on duty is a separate, deliberate act.
/// Until now the only way a courier existed was an INSERT by hand.
async fn register(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<CourierProfile>, StatusCode> {
    if req.first_name.trim().is_empty() || req.phone.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let c = st
        .dispatch
        .register_courier(
            claims.tenant_id, claims.user_id,
            req.first_name.trim().to_owned(),
            req.last_name.trim().to_owned(),
            req.phone.trim().to_owned(),
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "courier registration failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(CourierProfile {
        awaiting_approval: c.awaiting_approval(),
        id: c.id,
        first_name: c.first_name,
        last_name: c.last_name,
        status: c.status.as_str().to_string(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub first_name: String,
    #[serde(default)]
    pub last_name:  String,
    pub phone:      String,
}

#[derive(Debug, Serialize)]
struct CourierProfile {
    id:         Uuid,
    first_name: String,
    last_name:  String,
    status:     String,
    awaiting_approval: bool,
}

/// `POST /v1/field-ops/admin/payouts/run` — pay everyone in the caller's
/// tenant who is owed.
///
/// An operator action, not a courier one, so it needs `payments:reconcile`.
/// It reports who was skipped and why,
/// because a run that quietly pays fewer people than expected looks exactly
/// like one that worked.
async fn run_payout(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<PayoutRunRequest>,
) -> Result<Json<PayoutRunResponse>, StatusCode> {
    if !claims.has_permission(logisticos_auth::rbac::permissions::PAYMENTS_RECONCILE) {
        return Err(StatusCode::FORBIDDEN);
    }

    let period = req.period.unwrap_or_else(crate::application::services::current_period);
    let batch  = req.batch.unwrap_or_else(|| format!("payout-{period}"));

    let run = st.dispatch.run_payout(claims.tenant_id, &period, &batch).await.map_err(|e| {
        tracing::error!(err = %e, "payout run failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    tracing::info!(
        period = %run.period, batch = %run.batch,
        paid = run.paid.len(), paid_cents = run.paid_cents,
        holding_cash = run.skipped_holding_cash.len(),
        failed = run.failed.len(),
        "payout run complete",
    );

    Ok(Json(PayoutRunResponse {
        period:      run.period,
        batch:       run.batch,
        paid_count:  run.paid.len(),
        paid_cents:  run.paid_cents,
        skipped_holding_cash: run.skipped_holding_cash.len(),
        skipped_nothing_owed: run.skipped_nothing_owed.len(),
        failed_count: run.failed.len(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct PayoutRunRequest {
    /// Defaults to the current period. Explicit so a missed week can be run.
    #[serde(default)]
    pub period: Option<String>,
    #[serde(default)]
    pub batch:  Option<String>,
}

#[derive(Debug, Serialize)]
struct PayoutRunResponse {
    period: String,
    batch:  String,
    paid_count: usize,
    paid_cents: i64,
    /// Owed money but still holding ours. They are paid next run, after they
    /// remit — not an error, but the number an operator should watch.
    skipped_holding_cash: usize,
    skipped_nothing_owed: usize,
    /// Ledger write failed. Unpaid, and the run must be repeated for them.
    failed_count: usize,
}

/// `GET /v1/field-ops/couriers/supply?lat=&lng=&radius_km=`
///
/// Read-only capacity check for a product deciding whether it can promise a
/// delivery. Deliberately a count and not a list: a consuming product has no
/// business knowing which couriers exist, only whether anyone can take the job.
async fn supply(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<SupplyQuery>,
) -> Result<Json<SupplyResponse>, StatusCode> {
    let available = st
        .dispatch
        .supply_near(claims.tenant_id, q.lat, q.lng, q.radius_km)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "supply lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(SupplyResponse { available }))
}

async fn position(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(courier_id): Path<Uuid>,
    Json(req): Json<PositionRequest>,
) -> Result<StatusCode, StatusCode> {
    let recorded = st
        .dispatch
        .record_position(
            claims.tenant_id, claims.user_id, courier_id,
            req.lat, req.lng, req.device_timestamp,
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "position ingest failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if !recorded {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::ACCEPTED)
}

/// One courier's live position on a job.
///
/// `age_seconds` travels with the fix so the caller can decide what counts as
/// stale without needing the server's clock. Sending the freshness alongside
/// the point is what lets a consumer refuse to draw a dot rather than drawing
/// an old one and calling it live.
#[derive(Debug, Serialize)]
pub struct PositionResponse {
    pub courier_id:         Uuid,
    pub lat:                f64,
    pub lng:                f64,
    /// Instantaneous reading from the most recent fix, when the device sent one.
    pub speed_kph:          Option<f32>,
    /// EWMA across recent fixes. `None` when no fix carried a speed.
    pub smoothed_speed_kph: Option<f64>,
    pub heading_deg:        Option<f32>,
    pub device_timestamp:   Option<chrono::DateTime<chrono::Utc>>,
    pub recorded_at:        chrono::DateTime<chrono::Utc>,
    pub age_seconds:        i64,
}

/// `GET /v1/field-ops/assignments/:id/position` — where the courier on this
/// job is right now.
///
/// Keyed on the assignment, not the courier: a caller who can see the
/// assignment can see the position, and never needs to hold a courier id
/// directly. `None` — unknown assignment or a courier with no fix yet — is a
/// 404 either way; see `position_for_assignment` for why the two are not
/// distinguished.
async fn assignment_position(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(assignment_id): Path<Uuid>,
) -> Result<Json<PositionResponse>, StatusCode> {
    // A product service carries the permission and has no courier identity; a
    // courier carries no permission and is checked against the assignment.
    // Anything else resolves to `Courier(user_id)` and is refused by that check,
    // so a new caller type cannot fall through to unrestricted access.
    let reader = if claims.has_permission("field-ops:read-position") {
        crate::application::services::dispatch_service::PositionReader::Service
    } else {
        crate::application::services::dispatch_service::PositionReader::Courier(claims.user_id)
    };

    let (courier_id, fix, smoothed) = st
        .dispatch
        .position_for_assignment_as(claims.tenant_id, reader, assignment_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, %assignment_id, "position lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    Ok(Json(PositionResponse {
        courier_id,
        lat:                fix.lat,
        lng:                fix.lng,
        speed_kph:          fix.speed_kph,
        smoothed_speed_kph: smoothed,
        heading_deg:        fix.heading_deg,
        device_timestamp:   fix.device_timestamp,
        recorded_at:        fix.recorded_at,
        age_seconds:        fix.age_seconds(chrono::Utc::now()),
    }))
}

async fn arrived(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ArrivedRequest>,
) -> Result<StatusCode, StatusCode> {
    let found = st
        .dispatch
        .mark_arrived(claims.tenant_id, claims.user_id, id, req.stop_ref, req.device_timestamp)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "arrived failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if !found {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::ACCEPTED)
}

/// A courier could not complete this job.
///
/// 202 like the other milestones: the report is accepted, and what happens
/// next is an ops decision rather than anything this call performs. Nothing
/// here changes the assignment or touches money.
/// Longest `note` / `goods_disposition` accepted, in characters. Matches the
/// courier app's own cap, so only a client that bypasses the app hits it.
const EXCEPTION_TEXT_MAX: usize = 500;

/// Bounds on what a courier may store in the ops queue: free text no longer
/// than [`EXCEPTION_TEXT_MAX`], and a fix that is a real point on the globe.
fn exception_input_is_bounded(
    note: Option<&str>,
    goods_disposition: Option<&str>,
    capture: Option<(f64, f64)>,
) -> bool {
    let text_ok = |t: Option<&str>| t.is_none_or(|t| t.chars().count() <= EXCEPTION_TEXT_MAX);
    let fix_ok = capture.is_none_or(|(lat, lng)| {
        (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng)
    });
    text_ok(note) && text_ok(goods_disposition) && fix_ok
}

async fn raise_exception(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ExceptionRequest>,
) -> Result<StatusCode, StatusCode> {
    let Some(reason) = ExceptionReason::parse(&req.reason).filter(ExceptionReason::courier_may_raise)
    else {
        return Err(StatusCode::BAD_REQUEST);
    };

    // Both or neither. Half a fix is a point on the equator, and an ops screen
    // cannot tell that from a real one.
    let capture = match (req.lat, req.lng) {
        (Some(lat), Some(lng)) => Some((lat, lng)),
        (None, None) => None,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if !exception_input_is_bounded(req.note.as_deref(), req.goods_disposition.as_deref(), capture) {
        return Err(StatusCode::BAD_REQUEST);
    }

    let found = st
        .dispatch
        .raise_exception(
            claims.tenant_id,
            claims.user_id,
            id,
            reason,
            req.note,
            req.goods_disposition,
            capture,
            req.client_ref,
            req.device_timestamp,
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "raise exception failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if !found {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::ACCEPTED)
}

#[derive(Debug, Deserialize)]
pub struct ResolveRequest {
    /// `retry` | `failed`. Anything else is a 422 from the extractor.
    pub resolution: ResolutionWire,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionWire {
    Retry,
    Failed,
}

#[derive(Debug, Deserialize)]
pub struct ReportRequest {
    pub product: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReportResponse {
    pub exception_id: Uuid,
    pub reason: String,
    pub created: bool,
}

/// `POST /v1/field-ops/admin/jobs/:external_ref/report` — ops reports the
/// courier holding a job, for a courier who will not report it themselves.
///
/// 200 with the open exception, new or existing; 404 when this tenant has no
/// claimed assignment for the job. Ending the job is still `resolve_exception`.
async fn report_job(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(external_ref): Path<Uuid>,
    Json(req): Json<ReportRequest>,
) -> Result<Json<ReportResponse>, StatusCode> {
    // The same gate as resolving: this is the first half of ending a job.
    if !claims.has_permission(logisticos_auth::rbac::permissions::DRIVER_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    if req.note.as_deref().is_some_and(|n| n.chars().count() > EXCEPTION_TEXT_MAX) {
        return Err(StatusCode::BAD_REQUEST);
    }

    let report = st
        .dispatch
        .report_unresponsive_courier(
            claims.tenant_id, claims.user_id, &req.product, external_ref, req.note,
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "reporting a courier failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    Ok(Json(ReportResponse {
        exception_id: report.exception_id,
        reason: report.reason,
        created: report.created,
    }))
}

/// `POST /v1/field-ops/admin/exceptions/:id/resolve` — ops rules on an exception.
///
/// 200 when resolved or when the same resolution is replayed; 404 for an
/// unknown id; 409 for a different resolution than the recorded one, or for
/// `failed` on an assignment that is no longer `Claimed`.
async fn resolve_exception(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ResolveRequest>,
) -> Result<StatusCode, StatusCode> {
    // Stricter than the queue it drains. Reading the queue is `drivers:read`,
    // but resolving fails an assignment and credits a courier, and a read
    // permission must never be enough to move money. `drivers:manage` is the
    // gate field-ops already uses for its other ops writes (`set_active`).
    if !claims.has_permission(logisticos_auth::rbac::permissions::DRIVER_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    if req.note.as_deref().is_some_and(|n| n.chars().count() > EXCEPTION_TEXT_MAX) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let resolution = match req.resolution {
        ResolutionWire::Retry => ExceptionResolution::Retry,
        ResolutionWire::Failed => ExceptionResolution::Failed,
    };

    let outcome = st
        .dispatch
        .resolve_exception(claims.tenant_id, id, resolution, req.note, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "resolving exception failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    match outcome {
        ResolveOutcome::Resolved(_) | ResolveOutcome::Replayed(_) => Ok(StatusCode::OK),
        ResolveOutcome::NotFound => Err(StatusCode::NOT_FOUND),
        ResolveOutcome::Conflict { .. } | ResolveOutcome::AssignmentNotClaimed => {
            Err(StatusCode::CONFLICT)
        }
    }
}

/// The ops queue: exceptions nobody has resolved yet, oldest first.
async fn list_open_exceptions(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<Vec<OpenExceptionRow>>, StatusCode> {
    // The same permission the courier roster checks. This is ops-facing data
    // about couriers and the jobs they hold, and inventing a second permission
    // for it would produce a clean 403 that reads as "you lack access".
    if !claims.has_permission(logisticos_auth::rbac::permissions::DRIVER_READ) {
        return Err(StatusCode::FORBIDDEN);
    }

    let rows = st
        .dispatch
        .open_exceptions(claims.tenant_id, 200)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "listing open exceptions failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(
        rows.into_iter()
            .map(|OpenException { exception: e, external_ref, product, courier_name }| OpenExceptionRow {
                external_ref,
                product,
                courier_name,
                id: e.id,
                assignment_id: e.assignment_id,
                courier_id: e.courier_id,
                reason: e.reason.as_str().to_string(),
                note: e.note,
                goods_disposition: e.goods_disposition,
                capture_lat: e.capture_lat,
                capture_lng: e.capture_lng,
                device_timestamp: e.device_timestamp,
                server_timestamp: e.server_timestamp,
            })
            .collect(),
    ))
}

async fn collected(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<CollectedRequest>,
) -> Result<StatusCode, StatusCode> {
    let found = st
        .dispatch
        .mark_collected(claims.tenant_id, claims.user_id, id, req.vendor_id, req.device_timestamp)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "collected failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    // 404 rather than a cheerful 202: a milestone reported against an
    // assignment that does not exist means the app is holding a stale id, and
    // silently accepting it would lose a real collection.
    if !found {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::ACCEPTED)
}

async fn delivered(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<DeliveredRequest>,
) -> Result<Response, StatusCode> {
    let outcome = st
        .dispatch
        .mark_delivered(claims.tenant_id, claims.user_id, id, req.device_timestamp)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "delivered failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(delivery_response(outcome))
}

/// 409 and 503 are both refusals that wrote nothing; the courier app retries
/// the second and not the first.
fn delivery_response(outcome: DeliveryOutcome) -> Response {
    match outcome {
        DeliveryOutcome::Accepted => StatusCode::ACCEPTED.into_response(),
        DeliveryOutcome::NotFound => StatusCode::NOT_FOUND.into_response(),
        DeliveryOutcome::PickupsOutstanding(pickup_refs) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "pickups_outstanding",
                "pickup_refs": pickup_refs,
            })),
        )
            .into_response(),
        DeliveryOutcome::NothingCollected => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "nothing_collected" })),
        )
            .into_response(),
        DeliveryOutcome::CheckUnavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(test)]
mod exception_input_tests {
    use super::{exception_input_is_bounded, EXCEPTION_TEXT_MAX};

    #[test]
    fn text_at_the_cap_passes_and_one_over_fails() {
        let at = "é".repeat(EXCEPTION_TEXT_MAX);
        let over = "é".repeat(EXCEPTION_TEXT_MAX + 1);
        assert!(exception_input_is_bounded(Some(&at), Some(&at), None));
        assert!(!exception_input_is_bounded(Some(&over), None, None));
        assert!(!exception_input_is_bounded(None, Some(&over), None));
    }

    #[test]
    fn a_fix_off_the_globe_or_nan_fails() {
        assert!(exception_input_is_bounded(None, None, Some((14.5, 121.0))));
        assert!(!exception_input_is_bounded(None, None, Some((91.0, 0.0))));
        assert!(!exception_input_is_bounded(None, None, Some((0.0, -180.5))));
        assert!(!exception_input_is_bounded(None, None, Some((f64::NAN, 0.0))));
    }
}

#[cfg(test)]
mod authorization_tests {
    use std::sync::{Arc, Mutex};

    use axum::{extract::{Path, State}, http::StatusCode, Json};
    use logisticos_auth::{claims::Claims, jwt::JwtService, middleware::AuthClaims};
    use uuid::Uuid;

    use super::*;
    use crate::application::services::PayBounds;
    use crate::application::services::dispatch_service::{CompliancePolicy, DispatchService};
    use crate::domain::entities::{
        AssignmentException, Courier, CourierAssignment, CourierEntryKind, CourierLedger,
        CourierLocation, ReportedException,
    };
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{
        AssignmentRepository, ClaimOutcome, CourierLedgerRepository, ExceptionRepository,
        LocationRepository,
    };

    const TENANT: Uuid = Uuid::from_u128(1);

    type Reported = (Uuid, String, Uuid, Option<String>, Uuid);

    /// One in-memory store behind every repository, so a test can see exactly
    /// what a request wrote.
    #[derive(Default)]
    struct Store {
        couriers: Mutex<Vec<Courier>>,
        /// Ops suspends the courier while the breadcrumb is being written.
        suspend_during_fix: std::sync::atomic::AtomicBool,
        offers: Mutex<Vec<CourierAssignment>>,
        fixes: Mutex<Vec<Uuid>>,
        ledgers: Mutex<Vec<CourierLedger>>,
        /// What `report` was asked: tenant, product, job, note, operator.
        reports: Mutex<Vec<Reported>>,
        held: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl CourierRepository for Store {
        async fn set_active(&self, t: Uuid, id: Uuid, active: bool, actor: Uuid) -> anyhow::Result<bool> {
            let mut rows = self.couriers.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.tenant_id == t && c.id == id) else { return Ok(false) };
            c.set_active(active, actor, chrono::Utc::now());
            Ok(true)
        }
        async fn set_status(&self, t: Uuid, id: Uuid, status: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            let mut rows = self.couriers.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.tenant_id == t && c.id == id) else { return Ok(false) };
            c.status = status;
            Ok(true)
        }
        async fn record_position(&self, t: Uuid, id: Uuid, lat: f64, lng: f64) -> anyhow::Result<()> {
            let mut v = self.couriers.lock().unwrap();
            if let Some(c) = v.iter_mut().find(|c| c.tenant_id == t && c.id == id) {
                c.last_lat = Some(lat);
                c.last_lng = Some(lng);
                c.last_seen_at = Some(chrono::Utc::now());
            }
            Ok(())
        }
        async fn find_by_id(&self, t: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.couriers.lock().unwrap().iter().find(|c| c.tenant_id == t && c.id == id).cloned())
        }
        async fn find_by_user(&self, t: Uuid, u: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.couriers.lock().unwrap().iter().find(|c| c.tenant_id == t && c.user_id == u).cloned())
        }
        async fn save(&self, c: &Courier) -> anyhow::Result<()> {
            let mut v = self.couriers.lock().unwrap();
            match v.iter_mut().find(|x| x.id == c.id) {
                Some(slot) => *slot = c.clone(),
                None => v.push(c.clone()),
            }
            Ok(())
        }
        async fn list_for_tenant(&self, t: Uuid, _: i64, _: i64) -> anyhow::Result<Vec<Courier>> {
            Ok(self.couriers.lock().unwrap().iter().filter(|c| c.tenant_id == t).cloned().collect())
        }
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn find_available_near(&self, t: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> {
            Ok(self.couriers.lock().unwrap().iter().filter(|c| c.tenant_id == t).cloned().collect())
        }
    }

    #[async_trait::async_trait]
    impl AssignmentRepository for Store {
        async fn save(&self, a: &CourierAssignment) -> anyhow::Result<()> {
            self.offers.lock().unwrap().push(a.clone());
            Ok(())
        }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> {
            Ok(ClaimOutcome::Lost)
        }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(None)
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        async fn find_claimed_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        async fn expire_other_offers(&self, _: Uuid, _: &ProductKey, _: Uuid, _: Uuid)
            -> anyhow::Result<u64> { Ok(0) }
    }

    #[async_trait::async_trait]
    impl LocationRepository for Store {
        async fn record(&self, l: &CourierLocation) -> anyhow::Result<()> {
            self.fixes.lock().unwrap().push(l.courier_id);
            if self.suspend_during_fix.load(std::sync::atomic::Ordering::SeqCst) {
                for c in self.couriers.lock().unwrap().iter_mut() { c.is_active = false; }
            }
            Ok(())
        }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> {
            Ok(vec![])
        }
    }

    #[async_trait::async_trait]
    impl CourierLedgerRepository for Store {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str) -> anyhow::Result<Option<CourierLedger>> {
            Ok(None)
        }
        async fn save(&self, l: &CourierLedger) -> anyhow::Result<()> {
            let mut v = self.ledgers.lock().unwrap();
            if let Some(slot) = v.iter_mut().find(|x| x.id == l.id) { *slot = l.clone(); }
            Ok(())
        }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, tenant: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> {
            Ok(self.ledgers.lock().unwrap().iter().filter(|l| l.tenant_id == tenant).cloned().collect())
        }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    #[async_trait::async_trait]
    impl ExceptionRepository for Store {
        async fn record(&self, _: &AssignmentException) -> anyhow::Result<bool> { Ok(true) }
        async fn list_open(&self, _: Uuid, _: i64) -> anyhow::Result<Vec<OpenException>> {
            Ok(vec![])
        }
        async fn resolve(&self, _: Uuid, _: Uuid, _: ExceptionResolution, _: Option<&str>, _: Uuid)
            -> anyhow::Result<ResolveOutcome> { Ok(ResolveOutcome::NotFound) }
        async fn report(&self, t: Uuid, product: &str, external_ref: Uuid, note: Option<&str>, by: Uuid)
            -> anyhow::Result<Option<ReportedException>> {
            self.reports.lock().unwrap().push(
                (t, product.to_owned(), external_ref, note.map(str::to_owned), by));
            Ok(self.held.load(std::sync::atomic::Ordering::SeqCst).then(|| ReportedException {
                exception_id: Uuid::from_u128(7), courier_id: Uuid::from_u128(8),
                reason: "courier_unresponsive".into(), created: true,
            }))
        }
    }

    fn state(store: &Arc<Store>) -> State<Arc<AppState>> {
        let dispatch = DispatchService::new(
            store.clone(), store.clone(), store.clone(), store.clone(),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            store.clone(),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        State(Arc::new(AppState {
            dispatch: Arc::new(dispatch),
            jwt: Arc::new(JwtService::new("test-secret-that-is-at-least-32-bytes!!", 3600, 86400)),
        }))
    }

    fn caller(user_id: Uuid, permissions: &[&str]) -> AuthClaims {
        AuthClaims(Claims::new(
            user_id, TENANT, "demo".into(), "internal".into(), "u@example.test".into(),
            Vec::new(), permissions.iter().map(|p| p.to_string()).collect(), 3600,
        ))
    }

    fn add_courier(store: &Store) -> Courier {
        let mut c = Courier::new(TENANT, Uuid::new_v4(), "A".into(), "B".into(), "+63".into());
        c.set_active(true, Uuid::new_v4(), chrono::Utc::now());
        store.couriers.lock().unwrap().push(c.clone());
        c
    }

    fn offer_request() -> Json<OfferRequest> {
        Json(serde_json::from_value(serde_json::json!({
            "product": "omnideliv", "external_ref": Uuid::new_v4(),
            "lat": 14.5, "lng": 121.0, "trip_cents": 3_500,
        }))
        .expect("offer request"))
    }

    fn stored(store: &Store, id: Uuid) -> Courier {
        store.couriers.lock().unwrap().iter().find(|c| c.id == id).cloned().expect("courier")
    }

    // ── Ops reports a courier ────────────────────────────────────────────

    async fn report(store: &Arc<Store>, who: AuthClaims, job: Uuid, note: Option<String>)
        -> Result<(Uuid, String, bool), StatusCode> {
        report_job(state(store), who, Path(job), Json(ReportRequest { product: "omnideliv".into(), note }))
            .await
            .map(|Json(r)| (r.exception_id, r.reason, r.created))
    }

    fn manager(user: Uuid) -> AuthClaims {
        caller(user, &[logisticos_auth::rbac::permissions::DRIVER_MANAGE])
    }

    #[tokio::test]
    async fn reporting_without_driver_manage_is_refused_and_writes_nothing() {
        let store = Arc::new(Store::default());
        store.held.store(true, std::sync::atomic::Ordering::SeqCst);

        let res = report(&store, caller(Uuid::new_v4(), &["drivers:read"]), Uuid::new_v4(), None).await;

        assert_eq!(res, Err(StatusCode::FORBIDDEN));
        assert!(store.reports.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reporting_a_job_nobody_holds_is_not_found() {
        let store = Arc::new(Store::default());

        let res = report(&store, manager(Uuid::new_v4()), Uuid::new_v4(), None).await;

        assert_eq!(res, Err(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn reporting_uses_the_callers_tenant_and_names_the_operator() {
        let store = Arc::new(Store::default());
        store.held.store(true, std::sync::atomic::Ordering::SeqCst);
        let (ops, job) = (Uuid::new_v4(), Uuid::new_v4());

        let res = report(&store, manager(ops), job, Some("phone is off".into())).await;

        assert_eq!(res, Ok((Uuid::from_u128(7), "courier_unresponsive".into(), true)));
        assert_eq!(*store.reports.lock().unwrap(),
                   vec![(TENANT, "omnideliv".into(), job, Some("phone is off".into()), ops)]);
    }

    #[tokio::test]
    async fn an_over_long_report_note_is_refused() {
        let store = Arc::new(Store::default());
        store.held.store(true, std::sync::atomic::Ordering::SeqCst);

        let res = report(&store, manager(Uuid::new_v4()), Uuid::new_v4(),
                         Some("x".repeat(EXCEPTION_TEXT_MAX + 1))).await;

        assert_eq!(res, Err(StatusCode::BAD_REQUEST));
        assert!(store.reports.lock().unwrap().is_empty());
    }

    /// Only ops can say a courier is unresponsive: it decides their fee.
    #[tokio::test]
    async fn a_courier_cannot_raise_the_ops_only_reason() {
        let store = Arc::new(Store::default());
        let courier = add_courier(&store);
        let body = serde_json::from_value(serde_json::json!({
            "reason": "courier_unresponsive", "client_ref": Uuid::new_v4(),
        }))
        .expect("body");

        let res = raise_exception(
            state(&store), caller(courier.user_id, &[]), Path(Uuid::new_v4()), Json(body)).await;

        assert_eq!(res, Err(StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn mine_says_null_when_no_job_is_held() {
        let store = Arc::new(Store::default());
        let courier = add_courier(&store);

        let Json(mine) = my_offers(state(&store), caller(courier.user_id, &[])).await.expect("mine");

        let body = serde_json::to_value(&mine).expect("json");
        assert_eq!(body.get("claimed"), Some(&serde_json::Value::Null));
    }

    #[tokio::test]
    async fn mine_says_why_no_offers_can_come() {
        let store = Arc::new(Store::default());
        let reason = |store: &Arc<Store>, user: Uuid| {
            let store = store.clone();
            async move {
                let Json(mine) = my_offers(state(&store), caller(user, &[])).await.expect("mine");
                serde_json::to_value(&mine).expect("json")["block_reason"].clone()
            }
        };
        let signup = add_signup(&store, TENANT);
        assert_eq!(reason(&store, signup.user_id).await, "awaiting_approval");

        let manage = logisticos_auth::rbac::permissions::DRIVER_MANAGE;
        approve(&store, caller(Uuid::new_v4(), &[manage]), signup.id).await.expect("approved");
        // Approved and off duty: their own toggle is not a reason to report.
        assert_eq!(reason(&store, signup.user_id).await, serde_json::Value::Null);

        set_courier_active(
            state(&store),
            caller(Uuid::new_v4(), &[manage]),
            Path(signup.id),
            Json(SetActiveRequest { active: false }),
        )
        .await
        .expect("suspended");
        assert_eq!(reason(&store, signup.user_id).await, "suspended");
        assert_eq!(reason(&store, Uuid::new_v4()).await, serde_json::Value::Null, "not a courier");
    }

    // ── Approval ─────────────────────────────────────────────────────────

    fn add_signup(store: &Store, tenant: Uuid) -> Courier {
        let c = Courier::new(tenant, Uuid::new_v4(), "N".into(), "S".into(), "+63".into());
        store.couriers.lock().unwrap().push(c.clone());
        c
    }

    async fn approve(store: &Arc<Store>, who: AuthClaims, id: Uuid) -> Result<StatusCode, StatusCode> {
        set_courier_active(state(store), who, Path(id), Json(SetActiveRequest { active: true })).await
    }

    #[tokio::test]
    async fn approving_without_driver_manage_is_refused_and_changes_nothing() {
        let store = Arc::new(Store::default());
        let c = add_signup(&store, TENANT);

        let res = approve(&store, caller(Uuid::new_v4(), &["drivers:read"]), c.id).await;

        assert_eq!(res, Err(StatusCode::FORBIDDEN));
        assert!(stored(&store, c.id).awaiting_approval());
    }

    #[tokio::test]
    async fn approving_stamps_the_operator() {
        let store = Arc::new(Store::default());
        let c = add_signup(&store, TENANT);
        let ops = Uuid::new_v4();
        let manage = logisticos_auth::rbac::permissions::DRIVER_MANAGE;

        let res = approve(&store, caller(ops, &[manage]), c.id).await;

        assert_eq!(res, Ok(StatusCode::NO_CONTENT));
        assert!(stored(&store, c.id).is_active);
        assert_eq!(stored(&store, c.id).approved_by, Some(ops));
    }

    #[tokio::test]
    async fn another_tenants_signup_reads_as_not_found() {
        let store = Arc::new(Store::default());
        let theirs = add_signup(&store, Uuid::from_u128(2));
        let manage = logisticos_auth::rbac::permissions::DRIVER_MANAGE;

        let res = approve(&store, caller(Uuid::new_v4(), &[manage]), theirs.id).await;

        assert_eq!(res, Err(StatusCode::NOT_FOUND));
        assert!(stored(&store, theirs.id).awaiting_approval());
    }

    #[tokio::test]
    async fn register_tells_the_courier_they_await_approval() {
        let store = Arc::new(Store::default());

        let Json(profile) = register(
            state(&store),
            caller(Uuid::new_v4(), &[]),
            Json(RegisterRequest {
                first_name: "N".into(), last_name: "S".into(), phone: "+63".into(),
            }),
        )
        .await
        .expect("registered");

        let body = serde_json::to_value(&profile).expect("json");
        assert_eq!(body["awaiting_approval"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn the_roster_reports_approval() {
        let store = Arc::new(Store::default());
        add_signup(&store, TENANT);
        let approved = add_courier(&store);
        let read = logisticos_auth::rbac::permissions::DRIVER_READ;

        let Json(roster) = list_couriers(
            state(&store),
            caller(Uuid::new_v4(), &[read]),
            Query(RosterQuery { limit: 50, offset: 0 }),
        )
        .await
        .expect("roster");

        let body = serde_json::to_value(&roster).expect("json");
        assert_eq!(body["couriers"][0]["block_reason"], "awaiting_approval");
        assert_eq!(body["couriers"][0]["approved_at"], serde_json::Value::Null);
        assert_eq!(body["couriers"][1]["id"], serde_json::json!(approved.id));
        assert!(body["couriers"][1]["approved_at"].is_string());
    }

    // ── Offering a job ───────────────────────────────────────────────────

    #[tokio::test]
    async fn offering_without_the_permission_is_refused_and_offers_nothing() {
        let store = Arc::new(Store::default());
        add_courier(&store);

        let res = offer(state(&store), caller(Uuid::new_v4(), &[]), offer_request()).await;

        assert_eq!(res.err(), Some(StatusCode::FORBIDDEN));
        assert!(store.offers.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_permission_is_checked_before_the_request_is_validated() {
        let store = Arc::new(Store::default());
        let mut req = offer_request();
        req.attempt_fee_cents = -1;

        let res = offer(state(&store), caller(Uuid::new_v4(), &[]), req).await;

        assert_eq!(res.err(), Some(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn a_holder_of_the_permission_can_offer() {
        let store = Arc::new(Store::default());
        add_courier(&store);

        let res = offer(
            state(&store),
            caller(Uuid::new_v4(), &["field-ops:offer-jobs"]),
            offer_request(),
        )
        .await;

        assert!(res.is_ok());
        assert_eq!(store.offers.lock().unwrap().len(), 1);
    }

    // ── Running a payout ─────────────────────────────────────────────────

    const PERIOD: &str = "2026-W32";

    fn add_owed_ledger(store: &Store, tenant: Uuid) {
        let mut l = CourierLedger::open(tenant, Uuid::new_v4(), PERIOD.into());
        l.credit_trip(3_500, 1, Uuid::new_v4());
        store.ledgers.lock().unwrap().push(l);
    }

    fn balances(store: &Store) -> Vec<i64> {
        store.ledgers.lock().unwrap().iter().map(|l| l.balance_cents).collect()
    }

    fn payout_request() -> Json<PayoutRunRequest> {
        Json(PayoutRunRequest { period: Some(PERIOD.into()), batch: None })
    }

    #[tokio::test]
    async fn running_a_payout_without_the_permission_is_refused_and_pays_nothing() {
        let store = Arc::new(Store::default());
        add_owed_ledger(&store, TENANT);

        let res = run_payout(
            state(&store),
            caller(Uuid::new_v4(), &["payments:read"]),
            payout_request(),
        )
        .await;

        assert_eq!(res.err(), Some(StatusCode::FORBIDDEN));
        assert_eq!(balances(&store), vec![3_500]);
    }

    #[tokio::test]
    async fn a_payout_run_pays_the_callers_tenant_and_no_other() {
        let store = Arc::new(Store::default());
        add_owed_ledger(&store, TENANT);
        add_owed_ledger(&store, Uuid::from_u128(2));

        let res = run_payout(
            state(&store),
            caller(Uuid::new_v4(), &["payments:reconcile"]),
            payout_request(),
        )
        .await;

        assert!(res.is_ok());
        assert_eq!(balances(&store), vec![0, 3_500]);
    }

    // ── Posting a position ───────────────────────────────────────────────

    async fn post_position(store: &Arc<Store>, user_id: Uuid, courier_id: Uuid)
        -> Result<StatusCode, StatusCode> {
        position(
            state(store),
            caller(user_id, &[]),
            Path(courier_id),
            Json(PositionRequest { lat: 14.5, lng: 121.0, device_timestamp: None }),
        )
        .await
    }

    #[tokio::test]
    async fn a_courier_can_post_their_own_position() {
        let store = Arc::new(Store::default());
        let me = add_courier(&store);

        let res = post_position(&store, me.user_id, me.id).await;

        assert_eq!(res, Ok(StatusCode::ACCEPTED));
        assert_eq!(*store.fixes.lock().unwrap(), vec![me.id]);
        assert_eq!(stored(&store, me.id).last_lat, Some(14.5));
        assert_eq!(stored(&store, me.id).last_lng, Some(121.0));
        assert!(stored(&store, me.id).last_seen_at.is_some());
    }

    #[tokio::test]
    async fn a_suspension_made_while_a_fix_is_written_survives_it() {
        let store = Arc::new(Store::default());
        let me = add_courier(&store);
        store.suspend_during_fix.store(true, std::sync::atomic::Ordering::SeqCst);

        let res = post_position(&store, me.user_id, me.id).await;

        assert_eq!(res, Ok(StatusCode::ACCEPTED));
        assert!(!stored(&store, me.id).is_active);
        assert_eq!(stored(&store, me.id).last_lat, Some(14.5));
    }

    #[tokio::test]
    async fn posting_another_couriers_position_records_nothing() {
        let store = Arc::new(Store::default());
        let me = add_courier(&store);
        let other = add_courier(&store);

        let res = post_position(&store, me.user_id, other.id).await;

        assert_eq!(res, Err(StatusCode::NOT_FOUND));
        assert!(store.fixes.lock().unwrap().is_empty());
        assert_eq!(stored(&store, other.id).last_lat, None);
    }

    #[tokio::test]
    async fn a_caller_who_is_not_a_courier_records_nothing() {
        let store = Arc::new(Store::default());
        let user = Uuid::new_v4();

        let res = post_position(&store, user, user).await;

        assert_eq!(res, Err(StatusCode::NOT_FOUND));
        assert!(store.fixes.lock().unwrap().is_empty());
    }

    // ── Declared pickups ─────────────────────────────────────────────────

    async fn offer_with_refs(store: &Arc<Store>, n: u128) -> Result<(), StatusCode> {
        let mut body = offer_request();
        body.0.pickup_refs = (0..n).map(Uuid::from_u128).collect();
        offer(state(store), caller(Uuid::new_v4(), &[OFFER_JOBS]), body).await.map(|_| ())
    }

    #[tokio::test]
    async fn an_offer_stores_the_declared_pickups_on_every_assignment() {
        let store = Arc::new(Store::default());
        add_courier(&store);
        add_courier(&store);

        assert_eq!(offer_with_refs(&store, 50).await, Ok(()));

        let offers = store.offers.lock().unwrap();
        assert_eq!(offers.len(), 2);
        assert!(offers.iter().all(|a| a.pickup_refs.len() == 50 && a.collected_refs.is_empty()));
    }

    #[tokio::test]
    async fn an_offer_with_too_many_pickups_is_refused_and_stores_nothing() {
        let store = Arc::new(Store::default());
        add_courier(&store);

        assert_eq!(offer_with_refs(&store, 51).await, Err(StatusCode::BAD_REQUEST));
        assert!(store.offers.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn each_delivery_outcome_has_its_status() {
        let status = |o| delivery_response(o).status();
        assert_eq!(status(DeliveryOutcome::Accepted), StatusCode::ACCEPTED);
        assert_eq!(status(DeliveryOutcome::NotFound), StatusCode::NOT_FOUND);
        assert_eq!(status(DeliveryOutcome::NothingCollected), StatusCode::CONFLICT);
        assert_eq!(status(DeliveryOutcome::CheckUnavailable), StatusCode::SERVICE_UNAVAILABLE);

        let res = delivery_response(DeliveryOutcome::PickupsOutstanding(vec![Uuid::from_u128(5)]));
        assert_eq!(res.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(res.into_body(), 1024).await.expect("body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body, serde_json::json!({
            "error": "pickups_outstanding",
            "pickup_refs": [Uuid::from_u128(5)],
        }));
    }
}
