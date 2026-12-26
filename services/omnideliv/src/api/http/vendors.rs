//! Vendor read/write surface.
//!
//! `/me` resolves the vendor from the caller's claims — a vendor id in the path
//! would let any signed-in vendor read or edit another's store.

use std::sync::Arc;

use axum::{extract::{Path, Query, State}, http::StatusCode, routing::{get, post, put}, Json, Router};
use logisticos_auth::middleware::AuthClaims;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::http::AppState;
use crate::application::services::{OwnVendorError, RejectError};
use crate::domain::entities::{current_period, LedgerStatus};
use crate::domain::entities::{check_contact_phone, Vendor, Vertical};
use logisticos_auth::rbac::permissions::{VENDORS_MANAGE, VENDOR_OPERATE_OWN};

/// A vendor as the operator review queue sees it.
#[derive(Debug, Serialize)]
pub struct VendorAdminRow {
    pub id: Uuid,
    pub name: String,
    pub address: String,
    pub vertical: String,
    pub status: String,
    pub has_owner: bool,
    /// The login that runs the store, to switch off after a rejection.
    pub owner_user_id: Option<Uuid>,
    pub rejected_reason: Option<String>,
    /// What the operator rings before marking it verified.
    pub contact_phone: Option<String>,
    pub contact_phone_verified: bool,
    pub web_ordering_enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct NearQuery {
    pub vertical: String,
    pub lat: f64,
    pub lng: f64,
    #[serde(default = "default_radius")]
    pub radius_km: f64,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_radius() -> f64 { 5.0 }
fn default_limit() -> i64 { 20 }

#[derive(Debug, Serialize)]
pub struct VendorSummary {
    pub id: Uuid,
    pub name: String,
    pub address: String,
    pub prep_time_minutes: i32,
}

#[derive(Debug, Serialize)]
pub struct VendorProfile {
    pub id: Uuid,
    pub name: String,
    pub address: String,
    pub prep_time_minutes: i32,
    pub status: String,
    /// The store's own alert number, returned only to the store itself.
    pub contact_phone: Option<String>,
    /// Order alerts by WhatsApp/SMS are sent only once this is true.
    pub contact_phone_verified: bool,
    pub rejected_reason: Option<String>,
}

impl From<Vendor> for VendorProfile {
    fn from(v: Vendor) -> Self {
        Self {
            id: v.id,
            status: v.status.as_str().to_string(),
            rejected_reason: v.rejection().map(str::to_owned),
            contact_phone_verified: v.verified_contact_phone().is_some(),
            contact_phone: v.contact_phone,
            name: v.name,
            address: v.address,
            prep_time_minutes: v.prep_time_minutes,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ProfilePatch {
    pub prep_time_minutes: Option<i32>,
    pub status: Option<String>,
    /// Absent leaves it alone; `""` clears it (the `StorefrontPatch` encoding).
    /// A different number starts out unverified.
    #[serde(default)]
    pub contact_phone: Option<String>,
}

/// The number an operator confirmed, echoed back so a verification can only
/// land on the number that was actually checked.
#[derive(Debug, Deserialize)]
pub struct VerifyContactPhone {
    pub phone: String,
}

/// How an operator's confirmation is recorded on the vendor.
const VERIFIED_BY_OPERATOR: &str = "operator";

/// `""` clears, anything else must be an E.164 number.
fn parse_contact_phone(raw: &str) -> Result<Option<String>, (StatusCode, String)> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    check_contact_phone(raw)
        .map(Some)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/vendors", get(list_near))
        .route("/v1/omnideliv/vendors/me", get(me).patch(patch_me))
        .route(
            "/v1/omnideliv/vendors/me/storefront",
            get(my_storefront).patch(patch_my_storefront),
        )
        .route("/v1/omnideliv/vendors/me/domain/verify", post(verify_my_domain))
        .route("/v1/omnideliv/vendors/me/earnings", get(my_earnings))
        .route("/v1/omnideliv/vendors/apply", post(apply))
        .route("/v1/omnideliv/admin/vendors", get(list_all))
        .route("/v1/omnideliv/admin/vendors/:id/approve", post(approve))
        .route("/v1/omnideliv/admin/vendors/:id/reject", post(reject))
        .route(
            "/v1/omnideliv/admin/vendors/:id/contact-phone/verify",
            post(verify_contact_phone),
        )
        .route("/v1/omnideliv/admin/vendors/:id/web-ordering", put(set_web_ordering))
}

#[derive(Debug, Deserialize)]
pub struct WebOrderingSwitch {
    pub enabled: bool,
}

/// Why this store cannot be switched on, or `None`. Switching off is never refused.
fn web_ordering_blocker(v: &Vendor, tenant_slug: &str) -> Option<&'static str> {
    if !v.has_location() {
        Some("this store has no map position yet -- set it before switching web ordering on")
    } else if !v.public_enabled {
        Some("this store's public storefront is not published")
    } else if tenant_slug.trim().is_empty() {
        Some("your sign-in carries no company name -- sign in again")
    } else {
        None
    }
}

/// `PUT /v1/omnideliv/admin/vendors/:id/web-ordering`
///
/// 204 on success; 403 without `vendors:manage`; 404 when the vendor is not this
/// tenant's; 409 when the store is not ready to be switched on.
async fn set_web_ordering(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<WebOrderingSwitch>,
) -> Result<StatusCode, (StatusCode, String)> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err((StatusCode::FORBIDDEN, "vendors:manage is required".into()));
    }
    let store_error = |e: anyhow::Error| {
        tracing::error!(err = %e, vendor_id = %id, "web ordering switch failed");
        (StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string())
    };
    let no_vendor = || (StatusCode::NOT_FOUND, "no such vendor".to_string());

    let vendor = st
        .vendors
        .find_by_id(claims.tenant_id, id)
        .await
        .map_err(store_error)?
        .ok_or_else(no_vendor)?;

    let tenant_slug = if req.enabled {
        if let Some(why) = web_ordering_blocker(&vendor, &claims.tenant_slug) {
            return Err((StatusCode::CONFLICT, why.to_string()));
        }
        Some(claims.tenant_slug.as_str())
    } else {
        None
    };

    let saved = st
        .vendors
        .set_web_ordering(claims.tenant_id, id, tenant_slug)
        .await
        .map_err(store_error)?;
    if !saved {
        return Err(no_vendor());
    }

    tracing::info!(vendor_id = %id, tenant_id = %claims.tenant_id, actor = %claims.user_id,
        enabled = req.enabled, "vendor web ordering switched");
    Ok(StatusCode::NO_CONTENT)
}

async fn list_near(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<NearQuery>,
) -> Result<Json<Vec<VendorSummary>>, StatusCode> {
    let vertical = match q.vertical.as_str() {
        "restaurant" => Vertical::Restaurant,
        "grocery"    => Vertical::Grocery,
        "pharmacy"   => Vertical::Pharmacy,
        "florist"    => Vertical::Florist,
        "retail"     => Vertical::Retail,
        _ => return Err(StatusCode::BAD_REQUEST),
    };

    let vendors = st
        .catalog
        .vendors_near(claims.tenant_id, vertical, q.lat, q.lng, q.radius_km, q.limit)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    Ok(Json(
        vendors.into_iter()
            .map(|v| VendorSummary {
                id: v.id,
                name: v.name,
                address: v.address,
                prep_time_minutes: v.prep_time_minutes,
            })
            .collect(),
    ))
}

async fn me(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<VendorProfile>, StatusCode> {
    let vendor = st
        .catalog
        .vendor_for_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        // 404 rather than 403: a customer hitting this runs no store, which is
        // an absence rather than a permission failure.
        .ok_or(StatusCode::NOT_FOUND)?;

    Ok(Json(vendor.into()))
}

/// `POST /v1/omnideliv/vendors/apply` — a store applies to sell.
///
/// Creates it in `onboarding`, which `is_orderable()` excludes — so it cannot
/// be searched, proposed by an agent, or ordered from until someone approves
/// it. Until now the only way in was an INSERT by hand.
async fn apply(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(req): Json<ApplyRequest>,
) -> Result<Json<VendorProfile>, StatusCode> {
    let vertical = parse_vertical(&req.vertical).ok_or(StatusCode::BAD_REQUEST)?;
    if req.name.trim().is_empty() || req.address.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let v = st
        .catalog
        .apply_as_vendor(
            claims.tenant_id, claims.user_id, vertical,
            req.name.trim().to_owned(), req.address.trim().to_owned(),
            req.lat, req.lng,
            claims.has_permission(VENDOR_OPERATE_OWN),
        )
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor application failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::FORBIDDEN)?;

    Ok(Json(v.into()))
}

/// `POST /v1/omnideliv/admin/vendors/:id/approve` — operator approval.
///
/// Separate from applying on purpose: a store that could list itself would mean
/// anyone with a login can put food in front of customers.
///
/// NOTE: gated only by `require_auth` today — same open per-role RBAC question
/// as the payout run, and this route belongs in the same first batch.
/// Every vendor in the tenant with its status — the operator review queue.
/// `list_near` cannot serve this: it returns only active stores, which are by
/// definition the ones already past review.
async fn list_all(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<Vec<VendorAdminRow>>, StatusCode> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    let vendors = st.catalog.list_vendors(claims.tenant_id).await.map_err(|e| {
        tracing::error!(err = %e, "vendor list failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(vendors.into_iter().map(|v| VendorAdminRow {
        id: v.id,
        rejected_reason: v.rejection().map(str::to_owned),
        contact_phone_verified: v.verified_contact_phone().is_some(),
        name: v.name,
        address: v.address,
        vertical: v.vertical.as_str().to_string(),
        status: v.status.as_str().to_string(),
        // Null means the store is unreachable by any login: nobody can manage
        // its catalog, because /vendors/me resolves by user_id. Seeded rows
        // land this way, so the operator needs to see it.
        has_owner: v.user_id.is_some(),
        owner_user_id: v.user_id,
        contact_phone: v.contact_phone,
        web_ordering_enabled: v.web_ordering_enabled,
        created_at: v.created_at.to_rfc3339(),
    }).collect()))
}

async fn approve(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    // This route used to take `_claims` and check nothing, so any signed-in
    // user could approve any vendor -- including the application they had just
    // submitted themselves. That erases the entire point of Onboarding being a
    // separate state from Active.
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    let ok = st.catalog.approve_vendor(claims.tenant_id, id).await.map_err(|e| {
        tracing::error!(err = %e, "vendor approval failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if ok { Ok(StatusCode::NO_CONTENT) } else { Err(StatusCode::NOT_FOUND) }
}

#[derive(Debug, Deserialize)]
pub struct RejectRequest {
    pub reason: String,
}

/// The reason as stored, or `None` outside 1 to 500 characters.
fn parse_reason(raw: &str) -> Option<String> {
    let reason = raw.trim();
    (1..=500).contains(&reason.chars().count()).then(|| reason.to_owned())
}

/// `POST /v1/omnideliv/admin/vendors/:id/reject`
///
/// 204 on success; 400 for a missing or long reason; 403 without
/// `vendors:manage`; 404 when the vendor is not this tenant's; 409 when the
/// store is not waiting for review.
async fn reject(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<RejectRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err((StatusCode::FORBIDDEN, "vendors:manage is required".into()));
    }
    let reason = parse_reason(&req.reason)
        .ok_or((StatusCode::BAD_REQUEST, "give a reason of 1 to 500 characters".to_string()))?;
    st.catalog
        .reject_vendor(claims.tenant_id, id, &reason)
        .await
        .map_err(|e| match e {
            RejectError::NotFound => (StatusCode::NOT_FOUND, e.to_string()),
            RejectError::NotOnboarding(_) => (StatusCode::CONFLICT, e.to_string()),
            RejectError::Other(err) => {
                tracing::error!(err = %err, vendor_id = %id, "vendor rejection failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string())
            }
        })?;
    tracing::info!(vendor_id = %id, tenant_id = %claims.tenant_id, actor = %claims.user_id, "vendor rejected");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/omnideliv/admin/vendors/:id/contact-phone/verify`
///
/// An operator confirms they reached this store on this number. From then on
/// new orders are texted to it.
///
/// An operator rather than a self-service code: identity's OTP path accepts a
/// fixed code for any number while `AUTH__ALLOW_DEV_OTP` is on, so a
/// verification made through it would assert nothing (ADR-0017). The method is
/// recorded, so an OTP path added later stays distinguishable from this one.
///
/// 204 on success; 400 for a malformed number; 403 without `vendors:manage`;
/// 404 when the vendor is not this tenant's; 409 when the store's number is not
/// the one that was confirmed.
async fn verify_contact_phone(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<VerifyContactPhone>,
) -> Result<StatusCode, (StatusCode, String)> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err((StatusCode::FORBIDDEN, "vendors:manage is required".into()));
    }
    let phone = check_contact_phone(&req.phone)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let store_error = |e: anyhow::Error| {
        tracing::error!(err = %e, vendor_id = %id, "contact phone verification failed");
        (StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string())
    };

    st.vendors
        .find_by_id(claims.tenant_id, id)
        .await
        .map_err(store_error)?
        .ok_or((StatusCode::NOT_FOUND, "no such vendor".to_string()))?;

    let marked = st
        .vendors
        .mark_contact_phone_verified(
            claims.tenant_id, id, &phone, VERIFIED_BY_OPERATOR, claims.user_id,
        )
        .await
        .map_err(store_error)?;
    if !marked {
        return Err((
            StatusCode::CONFLICT,
            "that is not this store's number -- reload and check it again".to_string(),
        ));
    }

    tracing::info!(vendor_id = %id, tenant_id = %claims.tenant_id, actor = %claims.user_id,
        method = VERIFIED_BY_OPERATOR, "vendor contact phone verified");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct ApplyRequest {
    pub vertical: String,
    pub name:     String,
    pub address:  String,
    pub lat:      f64,
    pub lng:      f64,
}

fn parse_vertical(s: &str) -> Option<Vertical> {
    Some(match s {
        "restaurant" => Vertical::Restaurant,
        "grocery"    => Vertical::Grocery,
        "pharmacy"   => Vertical::Pharmacy,
        "florist"    => Vertical::Florist,
        "retail"     => Vertical::Retail,
        _ => return None,
    })
}

/// `GET /v1/omnideliv/vendors/me/earnings` — this period's payouts.
///
/// The vendor comes from the token, never a parameter: an id a caller could
/// name would let one store read another's takings. Until now there was no read
/// path at all — the only way to see whether a collected order had actually
/// been credited was psql.
async fn my_earnings(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<EarningsResponse>, StatusCode> {
    let vendor = st
        .catalog
        .vendor_for_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    let period = current_period();
    let ledger = st
        .ledgers
        .find_open(claims.tenant_id, vendor.id, &period)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor ledger lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    // No ledger yet is zero, not 404. A store that is open and has sold nothing
    // this week has earnings, and they are nil — a 404 would read as "your
    // store does not exist".
    // Closed and settled periods, so the card can say what is owed and what has
    // already been paid. `find_open` alone can never show either: the moment a
    // period closes it stops returning it, and the vendor's view of everything
    // they had earned went to zero.
    let recent = st
        .ledgers
        .list_recent(claims.tenant_id, vendor.id, 8)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor ledger history lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let awaiting_payout_cents = recent
        .iter()
        .filter(|p| p.status == LedgerStatus::Closed)
        .map(|p| p.balance_cents)
        .sum();
    let paid_cents = recent
        .iter()
        .filter(|p| p.status == LedgerStatus::Settled)
        .map(|p| p.balance_cents)
        .sum();
    let periods: Vec<PeriodSummary> = recent
        .iter()
        .map(|p| PeriodSummary {
            period:        p.period.clone(),
            status:        p.status.as_str().to_string(),
            balance_cents: p.balance_cents,
            updated_at:    p.updated_at,
        })
        .collect();

    let Some(l) = ledger else {
        return Ok(Json(EarningsResponse {
            period,
            balance_cents: 0,
            awaiting_payout_cents,
            paid_cents,
            periods,
            entries: Vec::new(),
        }));
    };

    Ok(Json(EarningsResponse {
        period:        l.period.clone(),
        balance_cents: l.balance_cents,
        awaiting_payout_cents,
        paid_cents,
        periods,
        entries: l
            .entries
            .iter()
            .map(|e| EarningEntry {
                kind:         format!("{:?}", e.kind).to_lowercase(),
                amount_cents: e.amount_cents,
                order_id:     e.order_id,
                at:           e.created_at,
            })
            .collect(),
    }))
}

#[derive(Debug, Serialize)]
struct EarningEntry {
    kind:         String,
    /// Signed as stored — credits positive, payouts negative — so a client
    /// summing the list gets the balance and cannot disagree with it.
    amount_cents: i64,
    order_id:     Option<Uuid>,
    at:           chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
struct PeriodSummary {
    period:        String,
    /// `open` | `closed` | `settled`. The distinction the console needs: an open
    /// figure is still moving, a closed one is owed, a settled one is history.
    status:        String,
    balance_cents: i64,
    updated_at:    chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize)]
struct EarningsResponse {
    /// The period still accruing, and its running total. Not payable yet.
    period:        String,
    balance_cents: i64,
    /// Closed but not yet settled — what the vendor is actually owed.
    awaiting_payout_cents: i64,
    /// Already settled. Shown so "where did my money go" has an answer on the
    /// same card as the question.
    paid_cents:    i64,
    periods:       Vec<PeriodSummary>,
    entries:       Vec<EarningEntry>,
}

/// 409 when the store's current status is not its operator's to change: the
/// request is well-formed and may succeed once the store has been approved.
fn own_vendor_error(e: OwnVendorError) -> (StatusCode, String) {
    match e {
        OwnVendorError::StatusLocked(_) => (StatusCode::CONFLICT, e.to_string()),
        OwnVendorError::Other(e) => {
            tracing::error!(err = %e, "vendor profile update failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not save".into())
        }
    }
}

async fn patch_me(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(p): Json<ProfilePatch>,
) -> Result<StatusCode, (StatusCode, String)> {
    // A vendor may pause or resume itself. Any other status is refused here;
    // whether this store may pause or resume depends on the status it is in, so
    // the service decides that and answers `StatusLocked`.
    if let Some(s) = p.status.as_deref() {
        if !matches!(s, "active" | "paused") {
            return Err((StatusCode::FORBIDDEN, "that status is not yours to set".into()));
        }
    }
    if let Some(m) = p.prep_time_minutes {
        // A negative prep time would sort this vendor first in every
        // consolidation plan; three hours is already generous for a kitchen.
        if !(0..=180).contains(&m) {
            return Err((StatusCode::BAD_REQUEST, "prep time must be 0-180 minutes".into()));
        }
    }
    // Vetted with the rest, so a bad number changes nothing at all.
    let contact_phone = p.contact_phone.as_deref().map(parse_contact_phone).transpose()?;

    let updated = st
        .catalog
        .update_own_vendor(claims.tenant_id, claims.user_id, p.prep_time_minutes, p.status)
        .await
        .map_err(own_vendor_error)?;

    if !updated {
        return Err((StatusCode::NOT_FOUND, "you do not operate a store".into()));
    }

    if let Some(phone) = contact_phone {
        let save_error = |e: anyhow::Error| {
            tracing::error!(err = %e, "vendor contact phone update failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string())
        };
        let no_store = || (StatusCode::NOT_FOUND, "you do not operate a store".to_string());

        let vendor = st
            .vendors
            .find_by_user(claims.tenant_id, claims.user_id)
            .await
            .map_err(save_error)?
            .ok_or_else(no_store)?;
        let saved = st
            .vendors
            .set_contact_phone(claims.tenant_id, vendor.id, phone.as_deref())
            .await
            .map_err(save_error)?;
        if !saved {
            return Err(no_store());
        }
        // The number itself is personal data and stays out of the log.
        tracing::info!(vendor_id = %vendor.id, tenant_id = %claims.tenant_id,
            actor = %claims.user_id, cleared = phone.is_none(),
            "vendor contact phone changed");
    }

    Ok(StatusCode::NO_CONTENT)
}

/// What a vendor has claimed for their public storefront.
#[derive(Debug, serde::Serialize)]
pub struct StorefrontSettings {
    pub slug:           Option<String>,
    pub custom_domain:  Option<String>,
    pub tagline:        Option<String>,
    pub public_enabled: bool,
    /// True only once the TXT challenge passed. Until then the domain is
    /// neither served nor given TLS, and `public_url` falls back to the slug.
    pub domain_verified:    bool,
    pub domain_verified_at: Option<chrono::DateTime<chrono::Utc>>,
    /// What to publish in DNS to prove ownership: a TXT record named
    /// `domain_challenge_name` whose value is `domain_challenge_token`.
    /// Only the vendor's own `/me` endpoints return the token.
    pub domain_challenge_name:  Option<String>,
    pub domain_challenge_token: Option<String>,
    /// The shareable link, assembled server-side from the same base the table
    /// QRs use. The portal must not build this: it does not know the public
    /// origin, and a second copy of it in a `NEXT_PUBLIC_*` would be compiled
    /// into the bundle and wrong for every tenant it was not built for.
    pub public_url:     Option<String>,
}

/// A partial update.
///
/// Absent leaves a field alone; `""` clears it. Empty-string-as-clear rather
/// than a tri-state `Option<Option<_>>`, because the latter needs `serde_with`
/// — and adding a crate here changes `Cargo.lock`, which rebuilds every service
/// image in CI. None of these three fields can legitimately be empty (a slug is
/// at least 3 characters, a domain at least 4), so the encoding is unambiguous.
#[derive(Debug, serde::Deserialize)]
pub struct StorefrontPatch {
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub custom_domain: Option<String>,
    #[serde(default)]
    pub tagline: Option<String>,
    #[serde(default)]
    pub public_enabled: Option<bool>,
}

fn settings_of(v: &crate::domain::entities::Vendor, base: &str) -> StorefrontSettings {
    // A VERIFIED custom domain wins: that is the whole point of pointing one at
    // us. An unverified one is not served (and has no certificate), so
    // advertising it would hand the vendor a link that does not work -- fall
    // back to the platform slug link until the TXT proof passes.
    let public_url = if !v.public_enabled {
        None
    } else if let (true, Some(d)) = (v.domain_verified(), &v.custom_domain) {
        Some(format!("https://{d}"))
    } else {
        v.slug
            .as_ref()
            .map(|s| format!("{}/s/{s}", base.trim_end_matches('/')))
    };

    StorefrontSettings {
        slug:           v.slug.clone(),
        custom_domain:  v.custom_domain.clone(),
        tagline:        v.tagline.clone(),
        public_enabled: v.public_enabled,
        domain_verified:    v.domain_verified(),
        domain_verified_at: v.custom_domain_verified_at,
        domain_challenge_name:  v.domain_challenge_name(),
        domain_challenge_token: v.custom_domain_token.clone(),
        public_url,
    }
}

async fn my_storefront(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<StorefrontSettings>, (StatusCode, String)> {
    let vendor = st
        .vendors
        .find_by_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not load".to_string())
        })?
        .ok_or((StatusCode::NOT_FOUND, "you do not operate a store".to_string()))?;

    Ok(Json(settings_of(&vendor, &st.table_scan_base_url)))
}

/// `PATCH /v1/omnideliv/vendors/me/storefront`
///
/// A vendor claims their own public link. Deliberately `/me`-scoped rather than
/// operator-only: the slug is the vendor's public identity, and needing a
/// support ticket to change it is how nobody ever sets one.
async fn patch_my_storefront(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Json(p): Json<StorefrontPatch>,
) -> Result<Json<StorefrontSettings>, (StatusCode, String)> {
    let mut vendor = st
        .vendors
        .find_by_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not load".to_string())
        })?
        .ok_or((StatusCode::NOT_FOUND, "you do not operate a store".to_string()))?;

    // Validate before assigning anything, so a rejected change leaves the
    // storefront exactly as it was.
    if let Some(raw) = p.slug {
        vendor.slug = if raw.trim().is_empty() {
            None
        } else {
            Some(
                crate::domain::entities::check_slug(&raw)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?,
            )
        };
    }
    if let Some(raw) = p.custom_domain {
        // `set_custom_domain` resets verification and mints a fresh token when
        // the domain actually changes (and clears both when it is cleared).
        let domain = if raw.trim().is_empty() {
            None
        } else {
            Some(
                crate::domain::entities::check_custom_domain(&raw)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?,
            )
        };
        vendor.set_custom_domain(domain);
    }
    if let Some(raw) = p.tagline {
        let t: String = raw.trim().chars().take(160).collect();
        vendor.tagline = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(on) = p.public_enabled {
        vendor.public_enabled = on;
    }

    // Publishing with no handle produces a storefront nobody can reach, which
    // reads to the vendor as the feature being broken.
    if vendor.public_enabled && vendor.slug.is_none() && vendor.custom_domain.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "choose a link name before publishing — otherwise the storefront has no address"
                .to_string(),
        ));
    }

    let saved = st
        .vendors
        .set_public_handle(claims.tenant_id, &vendor)
        .await
        .map_err(|e| {
            // The unique indexes are the arbiter of who owns a name, and a
            // clash is a normal race between two vendors, not a fault.
            let taken = e
                .to_string()
                .contains("idx_vendor_slug")
                || e.to_string().contains("idx_vendor_custom_domain");
            if taken {
                return (
                    StatusCode::CONFLICT,
                    "that link name or domain is already taken".to_string(),
                );
            }
            tracing::error!(err = %e, "storefront settings save failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string())
        })?;

    if !saved {
        return Err((StatusCode::NOT_FOUND, "you do not operate a store".to_string()));
    }

    Ok(Json(settings_of(&vendor, &st.table_scan_base_url)))
}

/// `POST /v1/omnideliv/vendors/me/domain/verify`
///
/// Looks up the TXT record `_omnideliv-challenge.<domain>` and, if it carries
/// the vendor's token, marks the domain verified. 200 with the settings on
/// success; 409 when no domain is set; 422 when the record is missing or does
/// not match; 503 when DNS itself failed (retry).
///
/// Not rate-limited here: each call costs one outbound DNS query and is gated
/// by a vendor login, but a loop could still hammer the resolver. The existing
/// `scan_limiter` is keyed for anonymous table scans, not per vendor, so it is
/// not reused; a per-vendor limit belongs at the API gateway.
async fn verify_my_domain(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<StorefrontSettings>, (StatusCode, String)> {
    use crate::application::services::domain_verification::{verify_vendor_domain, DomainVerifyError};

    let vendor = st
        .vendors
        .find_by_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor lookup failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not load".to_string())
        })?
        .ok_or((StatusCode::NOT_FOUND, "you do not operate a store".to_string()))?;

    match verify_vendor_domain(&st.vendors, &st.domain_lookup, claims.tenant_id, &vendor).await {
        Ok(_) => {}
        Err(e @ (DomainVerifyError::NoDomain | DomainVerifyError::Changed)) => {
            return Err((StatusCode::CONFLICT, e.to_string()))
        }
        Err(
            e @ (DomainVerifyError::RecordMissing { .. } | DomainVerifyError::TokenMismatch { .. }),
        ) => return Err((StatusCode::UNPROCESSABLE_ENTITY, e.to_string())),
        Err(DomainVerifyError::Lookup(e)) => {
            tracing::warn!(err = %e, "domain verification DNS lookup failed");
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "DNS lookup failed -- try again in a minute".to_string(),
            ));
        }
        Err(DomainVerifyError::Store(e)) => {
            tracing::error!(err = %e, "domain verification save failed");
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "could not save".to_string()));
        }
    }

    let vendor = st
        .vendors
        .find_by_user(claims.tenant_id, claims.user_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "vendor reload failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "could not load".to_string())
        })?
        .ok_or((StatusCode::NOT_FOUND, "you do not operate a store".to_string()))?;
    Ok(Json(settings_of(&vendor, &st.table_scan_base_url)))
}

#[cfg(test)]
mod own_status_tests {
    use super::*;
    use crate::domain::entities::VendorStatus;

    #[test]
    fn a_locked_status_is_a_409_that_names_the_state() {
        let (code, msg) = own_vendor_error(OwnVendorError::StatusLocked(VendorStatus::Onboarding));
        assert_eq!(code, StatusCode::CONFLICT);
        assert!(msg.contains("onboarding"), "unhelpful: {msg}");
    }

    /// Storage detail stays in the log.
    #[test]
    fn a_storage_failure_is_a_500_that_says_nothing_internal() {
        let (code, msg) =
            own_vendor_error(OwnVendorError::Other(anyhow::anyhow!("relation vendors")));
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!msg.contains("relation"), "leaked: {msg}");
    }
}

#[cfg(test)]
mod contact_phone_tests {
    use super::*;

    #[test]
    fn an_empty_string_clears_and_a_number_is_normalised() {
        assert_eq!(parse_contact_phone("  "), Ok(None));
        assert_eq!(parse_contact_phone("+63 917 123 4567"), Ok(Some("+639171234567".into())));
    }

    #[test]
    fn a_bad_number_is_a_400_that_says_what_shape_is_wanted() {
        let (code, msg) = parse_contact_phone("09171234567").unwrap_err();
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(msg.contains("+63"), "unhelpful: {msg}");
    }

    /// Clients in the wild send a patch with no `contact_phone` at all.
    #[test]
    fn a_patch_without_the_field_leaves_the_phone_alone() {
        let p: ProfilePatch = serde_json::from_str(r#"{"prep_time_minutes": 20}"#).unwrap();
        assert!(p.contact_phone.is_none());
    }
}

#[cfg(test)]
mod web_ordering_switch_tests {
    use super::*;

    fn a_ready_vendor() -> Vendor {
        let mut v = Vendor::new(
            Uuid::new_v4(), Vertical::Restaurant, "Kanto".into(), "1 Rizal St".into(), 14.5, 121.0,
        );
        v.public_enabled = true;
        v
    }

    #[test]
    fn a_published_store_with_a_position_may_be_switched_on() {
        assert_eq!(web_ordering_blocker(&a_ready_vendor(), "acme"), None);
    }

    #[test]
    fn a_store_that_is_not_ready_may_not() {
        let mut nowhere = a_ready_vendor();
        (nowhere.lat, nowhere.lng) = (0.0, 0.0);
        assert!(web_ordering_blocker(&nowhere, "acme").is_some());

        let mut unpublished = a_ready_vendor();
        unpublished.public_enabled = false;
        assert!(web_ordering_blocker(&unpublished, "acme").is_some());

        assert!(web_ordering_blocker(&a_ready_vendor(), "").is_some());
    }
}

#[cfg(test)]
mod rejection_tests {
    use super::*;

    #[test]
    fn a_reason_is_one_to_five_hundred_characters() {
        assert_eq!(parse_reason("  No permit ").as_deref(), Some("No permit"));
        assert!(parse_reason(&"é".repeat(500)).is_some());
        for bad in ["", "   ", &"a".repeat(501)] {
            assert!(parse_reason(bad).is_none(), "{}", bad.len());
        }
    }

    #[test]
    fn the_vendors_own_profile_carries_the_reason() {
        let mut v = Vendor::new(Uuid::new_v4(), Vertical::Grocery, "A".into(), "addr".into(), 14.6, 121.0);
        v.status = crate::domain::entities::VendorStatus::Offboarded;
        v.rejected_reason = Some("No permit".into());
        let json = serde_json::to_value(VendorProfile::from(v)).unwrap();
        assert_eq!((json["status"].as_str(), json["rejected_reason"].as_str()), (Some("offboarded"), Some("No permit")));
    }
}
