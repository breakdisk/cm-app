use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post, put},
    Router,
};
use serde::Deserialize;
use uuid::Uuid;
use validator::Validate;
use sqlx::{PgPool, Row};

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::partner_access;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::application::{
    commands::{BulkCreateShipmentCommand, CancelShipmentCommand, CreateShipmentCommand, InternalCreateShipmentCommand, RescheduleShipmentCommand},
    queries::ShipmentQueryService,
    services::shipment_service::{CreateShipmentResult, ShipmentService},
};
use crate::domain::entities::address_code::AddressCode;
use crate::domain::entities::shipment::PaymentRequirement;
use crate::application::services::box_order_service::{BoxOrderRepository, BoxOrderService};
use crate::domain::value_objects::box_offer::partner_gone;
use crate::domain::value_objects::box_order::{refusal_of, BAD_VISIT_DAY};
use crate::domain::value_objects::box_order::CARD_NOT_AVAILABLE;
use crate::domain::value_objects::customer_price::changed_price;
use crate::domain::value_objects::cancel_authority::{is_tenant_wide, ActingAs, Actor};
use crate::domain::value_objects::cancellation_policy::CancelTier;

/// The by-id actor for this token. Tenant is always enforced. Merchants and
/// customers (create without update) are limited to shipments they booked:
/// `create_shipment` stamps `merchant_id = claims.user_id` for every caller.
fn actor_of(claims: &AuthClaims) -> Actor {
    Actor {
        tenant_id: claims.tenant_id,
        user_id: claims.user_id,
        tenant_wide: is_tenant_wide(
            claims.has_permission(permissions::SHIPMENT_CREATE),
            claims.has_permission(permissions::SHIPMENT_UPDATE),
        ),
    }
}

fn acting_as(claims: &AuthClaims) -> ActingAs {
    ActingAs::User(actor_of(claims))
}

pub mod accessorials;
pub mod box_offers;
pub mod box_orders;
pub mod box_reprice;
pub mod checkout_steps;
pub mod points_owed;
pub mod home_move;
pub mod home_waitlist;
pub mod home_photos;
pub mod price;
pub mod quote;
pub mod stop_and_return;

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct AppState {
    pub svc:    Arc<ShipmentService>,
    pub query:  Arc<ShipmentQueryService>,
    pub jwt:    Arc<logisticos_auth::jwt::JwtService>,
    pub pool:   PgPool,
    pub box_repo: Arc<dyn BoxOrderRepository>,
}

impl AppState {
    fn box_orders(&self) -> BoxOrderService {
        BoxOrderService { shipments: Arc::clone(&self.svc), repo: Arc::clone(&self.box_repo) }
    }
}

/// The 3-character AWB code of a tenant: the first alphanumerics of its slug.
fn tenant_code_of(slug: &str) -> String {
    slug.chars()
        .filter(|c| c.is_ascii_alphanumeric() && *c != 'O' && *c != 'I')
        .take(3)
        .collect::<String>()
        .to_uppercase()
}

/// A shipment just booked, as `POST /v1/shipments` answers it.
fn booked(result: CreateShipmentResult) -> Response {
    #[derive(serde::Serialize)]
    struct Booked {
        #[serde(flatten)]
        shipment: crate::domain::entities::shipment::Shipment,
        #[serde(skip_serializing_if = "Option::is_none")]
        checkout_url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fee_cents: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fee_currency: Option<String>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        discounts_unavailable: bool,
    }
    let (fee_cents, fee_currency) = result.fee.map_or((None, None), |(c, cur)| (Some(c), Some(cur)));
    (
        StatusCode::CREATED,
        Json(Booked {
            shipment: result.shipment,
            checkout_url: result.checkout_url,
            fee_cents,
            fee_currency,
            discounts_unavailable: result.discounts_unavailable,
        }),
    )
        .into_response()
}

/// The refusals an app acts on, with their codes; any other error stays as it is.
fn refusal_response(e: AppError) -> Result<Response, AppError> {
    let body = |status: StatusCode, code: &str, message: &str| {
        (status, Json(serde_json::json!({ "error": { "code": code, "message": message } }))).into_response()
    };
    if let Some(price) = changed_price(&e) {
        return Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": { "code": "PRICE_CHANGED", "message": "The price has changed. Check it and book again." },
                "price": price,
            })),
        )
            .into_response());
    }
    if partner_gone(&e).is_some() {
        return Ok(price::partner_unavailable(&e));
    }
    match refusal_of(&e) {
        Some((BAD_VISIT_DAY, message)) => Ok(body(StatusCode::BAD_REQUEST, "VALIDATION_ERROR", message)),
        Some((code @ CARD_NOT_AVAILABLE, message)) => Ok(body(StatusCode::UNPROCESSABLE_ENTITY, code, message)),
        Some((code, message)) => Ok(body(StatusCode::CONFLICT, code, message)),
        None => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn create_shipment(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(mut cmd): Json<CreateShipmentCommand>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_CREATE)?;
    cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
    cmd.tenant_id   = claims.tenant_id;
    cmd.merchant_id = claims.user_id; // merchant uses their user UUID as merchant_id
    cmd.tenant_currency = claims.currency.clone();
    // Derive 3-char AWB tenant code from the tenant slug.
    if cmd.tenant_code.is_empty() {
        cmd.tenant_code = tenant_code_of(&claims.tenant_slug);
    }
    // Mark as customer-booked when the JWT role is "customer" (customer app self-booking).
    let is_customer = claims.roles.contains(&"customer".to_string());
    let is_merchant = claims.roles.contains(&"merchant".to_string())
        || claims.roles.contains(&"merchant_admin".to_string())
        || claims.roles.contains(&"merchant_user".to_string());
    // Who is billed comes from the token, whatever the body says.
    cmd.booked_by_customer = is_customer;
    if !is_customer {
        cmd.redeem_points = false;
    }
    // Default auto_dispatch by role unless the caller set it explicitly.
    // All roles default to true — dispatch fails gracefully if no driver is
    // available and the shipment remains in the queue for manual assignment.
    let is_admin = claims.roles.iter().any(|r| r == "admin" || r == "ops");
    let auto_dispatch_effective = cmd.auto_dispatch.unwrap_or(is_customer || is_merchant || is_admin);
    cmd.auto_dispatch = Some(auto_dispatch_effective);
    // Customer-booked shipments need a deliverable email for the POD payment
    // receipt. If the booking didn't include one, fall back to the JWT email
    // (authenticated customer profile). Merchant-booked flows keep email
    // optional — merchants get invoiced, not receipted.
    if cmd.booked_by_customer {
        let has_valid = cmd.customer_email.as_deref()
            .map(str::trim)
            .is_some_and(|e| !e.is_empty() && e.contains('@'));
        if !has_valid {
            let jwt_email = claims.email.trim();
            if !jwt_email.is_empty() && jwt_email.contains('@') {
                cmd.customer_email = Some(jwt_email.to_owned());
            } else {
                return Err(AppError::Validation(
                    "A customer email is required for self-booked shipments (needed for payment receipt delivery)".into(),
                ));
            }
        }
    }
    tracing::info!(
        service_type   = %cmd.service_type,
        origin_country = %cmd.origin.country_code,
        dest_country   = %cmd.destination.country_code,
        tenant_slug    = %claims.tenant_slug,
        tenant_code    = %cmd.tenant_code,
        weight_grams   = cmd.weight_grams,
        booked_by_customer = cmd.booked_by_customer,
        auto_dispatch      = auto_dispatch_effective,
        "create_shipment handler entered",
    );
    match s.svc.create(cmd).await {
        Ok(result) => Ok::<_, AppError>(booked(result)),
        Err(e) => refusal_response(e).inspect_err(|e| {
            tracing::error!(error = ?e, "create_shipment handler: service returned error");
        }),
    }
}

async fn bulk_create_shipments(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(mut cmd): Json<BulkCreateShipmentCommand>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_CREATE)?;
    cmd.tenant_id   = claims.tenant_id;
    cmd.merchant_id = claims.user_id;
    // Stamp tenant context onto each row. Bulk rows arrive carrying only shipment
    // details — tenant_id, merchant_id, and the AWB tenant_code come from the JWT,
    // mirroring the per-field injection the single-create handler performs.
    let derived_tenant_code = claims.tenant_slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() && *c != 'O' && *c != 'I')
        .take(3)
        .collect::<String>()
        .to_uppercase();
    for row in cmd.rows.iter_mut() {
        row.tenant_id   = claims.tenant_id;
        row.merchant_id = claims.user_id;
        row.tenant_currency = claims.currency.clone();
        // A customer's rows are customer bookings here too, or bulk would be
        // a way round the customer's price.
        row.booked_by_customer = claims.roles.iter().any(|r| r == "customer");
        // Points are redeemed one booking at a time, never by a file.
        row.redeem_points = false;
        if row.tenant_code.is_empty() {
            row.tenant_code = derived_tenant_code.clone();
        }
    }
    let result = s.svc.bulk_create(cmd).await?;
    Ok::<_, AppError>((StatusCode::MULTI_STATUS, Json(result)))
}

async fn get_shipment(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_READ)?;
    let partner = partner_access(&claims)?;
    let shipment = s.query.get_for(id, &acting_as(&claims), partner).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(shipment)))
}

async fn cancel_shipment(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(mut cmd): Json<CancelShipmentCommand>,
) -> impl IntoResponse {
    // Customers, merchants and administrators hold it. A dispatcher or a hub
    // scanner, who only update, do not cancel: here or by setting the status.
    claims.require_permission(permissions::SHIPMENT_CANCEL)?;
    cmd.shipment_id = id;
    cmd.acting_as = acting_as(&claims);
    s.svc.cancel(cmd).await?;
    Ok::<_, AppError>((StatusCode::NO_CONTENT, ()))
}

/// `GET /v1/shipments/:id/cancellation-preview`
///
/// What cancelling now would cost, computed on the server so the app renders
/// the server's numbers rather than doing arithmetic on a device clock. The
/// amounts are an estimate from the quoted total; payments computes the real
/// retention at the same rate, on what it actually captured.
async fn cancellation_preview(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_READ)?;
    let partner = partner_access(&claims)?;
    let shipment = s.query.get_for(id, &acting_as(&claims), partner).await?;
    let (quote, survey_kept) = s.svc.cancellation_quote(&shipment, chrono::Utc::now()).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({
        "cancellable":     shipment.can_cancel(),
        "policy_applies":  quote.tier != CancelTier::Unscheduled,
        "tier":            quote.tier.as_str(),
        "hours_to_pickup": quote.minutes_to_pickup.map(|m| m as f64 / 60.0),
        "fee_bps":         quote.retention_bps,
        "fee_cents":       quote.fee_cents,
        "refund_cents":    quote.refund_cents,
        // A whole-home move's survey deposit kept, inside fee_cents.
        "survey_kept_cents": survey_kept,
        "currency":        shipment.booking_currency,
        "policy_version":  shipment.cancellation_policy_version,
    }))))
}

async fn reschedule_shipment(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(mut cmd): Json<RescheduleShipmentCommand>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    cmd.shipment_id = id;
    cmd.acting_as = acting_as(&claims);
    s.svc.reschedule(cmd).await?;
    Ok::<_, AppError>((StatusCode::NO_CONTENT, ()))
}

#[derive(serde::Deserialize)]
struct OverrideStatusBody {
    status: String,
    reason: Option<String>,
}

async fn admin_override_status(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<OverrideStatusBody>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    // Map string → ShipmentStatus
    use logisticos_types::ShipmentStatus;
    let new_status = match body.status.as_str() {
        "pending"            => ShipmentStatus::Pending,
        "confirmed"          => ShipmentStatus::Confirmed,
        "pickup_assigned"    => ShipmentStatus::PickupAssigned,
        "picked_up"          => ShipmentStatus::PickedUp,
        "in_transit"         => ShipmentStatus::InTransit,
        "at_hub"             => ShipmentStatus::AtHub,
        "out_for_delivery"   => ShipmentStatus::OutForDelivery,
        "delivery_attempted" => ShipmentStatus::DeliveryAttempted,
        "delivered"          => ShipmentStatus::Delivered,
        "partial_delivery"   => ShipmentStatus::PartialDelivery,
        "piece_exception"    => ShipmentStatus::PieceException,
        "customs_hold"       => ShipmentStatus::CustomsHold,
        "failed"             => ShipmentStatus::Failed,
        "cancelled"          => ShipmentStatus::Cancelled,
        "returned"           => ShipmentStatus::Returned,
        other => return Err(AppError::Validation(format!("Unknown status: {other}"))),
    };
    // It stops the driver and may return money, like the cancel route.
    if new_status == ShipmentStatus::Cancelled {
        claims.require_permission(permissions::SHIPMENT_CANCEL)?;
    }
    let actor = claims.user_id.to_string();

    s.svc.override_status(id, new_status, &actor, &acting_as(&claims), body.reason).await?;

    Ok::<_, AppError>((StatusCode::NO_CONTENT, ()))
}

#[derive(serde::Deserialize)]
struct InternalOverrideStatusBody {
    tenant_id: Uuid,
    status:    String,
    reason:    Option<String>,
}

/// `PUT /v1/internal/shipments/:id/status` — status override for service-to-service
/// callers that have no user JWT (e.g. business-logic's automation rules engine
/// applying `UpdateShipmentStatus`). No auth — Istio mTLS enforces caller identity,
/// matching the other `/v1/internal/*` routes in this router.
async fn internal_override_status(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<InternalOverrideStatusBody>,
) -> impl IntoResponse {
    use logisticos_types::ShipmentStatus;
    let new_status = match body.status.as_str() {
        "pending"            => ShipmentStatus::Pending,
        "confirmed"          => ShipmentStatus::Confirmed,
        "pickup_assigned"    => ShipmentStatus::PickupAssigned,
        "picked_up"          => ShipmentStatus::PickedUp,
        "in_transit"         => ShipmentStatus::InTransit,
        "at_hub"             => ShipmentStatus::AtHub,
        "out_for_delivery"   => ShipmentStatus::OutForDelivery,
        "delivery_attempted" => ShipmentStatus::DeliveryAttempted,
        "delivered"          => ShipmentStatus::Delivered,
        "partial_delivery"   => ShipmentStatus::PartialDelivery,
        "piece_exception"    => ShipmentStatus::PieceException,
        "customs_hold"       => ShipmentStatus::CustomsHold,
        "failed"             => ShipmentStatus::Failed,
        "cancelled"          => ShipmentStatus::Cancelled,
        "returned"           => ShipmentStatus::Returned,
        other => return Err(AppError::Validation(format!("Unknown status: {other}"))),
    };

    // The caller names the tenant its rule belongs to; it may not reach another's shipment.
    let own: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM order_intake.shipments WHERE id = $1 AND tenant_id = $2)",
    )
    .bind(id)
    .bind(body.tenant_id)
    .fetch_one(&s.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
    if !own {
        return Err(AppError::NotFound { resource: "Shipment", id: id.to_string() });
    }

    s.svc.override_status(id, new_status, "automation_rule", &ActingAs::System, body.reason).await?;

    Ok::<_, AppError>((StatusCode::NO_CONTENT, ()))
}

// ---------------------------------------------------------------------------
// Timeline (shipment_events) — read side
// ---------------------------------------------------------------------------

/// Human-readable label for a destination status, derived at read time so it
/// stays i18n-able and decoupled from the stored event rows.
fn status_description(to_status: &str) -> &'static str {
    match to_status {
        "pending"            => "Shipment created",
        "confirmed"          => "Shipment confirmed",
        "pickup_assigned"    => "Pickup assigned to courier",
        "picked_up"          => "Parcel picked up by courier",
        "in_transit"         => "In transit",
        "at_hub"             => "Arrived at sorting hub",
        "out_for_delivery"   => "Out for delivery",
        "delivery_attempted" => "Delivery attempted",
        "delivered"          => "Delivered",
        "partial_delivery"   => "Partially delivered",
        "piece_exception"    => "Piece exception reported",
        "customs_hold"       => "Held at customs",
        "failed"             => "Delivery failed",
        "cancelled"          => "Shipment cancelled",
        "returned"           => "Returned to sender",
        _                    => "Status updated",
    }
}

/// Shape one `shipment_events` row into the timeline JSON consumed by both the
/// admin detail panel and the public tracking page. `metadata.location` is the
/// city-level label stamped at write time.
fn event_row_to_json(r: &sqlx::postgres::PgRow) -> serde_json::Value {
    let to_status: String = r.get("to_status");
    let from_status: Option<String> = r.get("from_status");
    let event_type: String = r.get("event_type");
    let actor_type: Option<String> = r.get("actor_type");
    let metadata: serde_json::Value = r.get("metadata");
    let occurred_at: chrono::DateTime<chrono::Utc> = r.get("created_at");
    let location = metadata.get("location").and_then(|v| v.as_str()).map(str::to_owned);

    serde_json::json!({
        "status":      to_status,
        "from_status": from_status,
        "to_status":   to_status,
        "event_type":  &event_type,
        "actor_type":  actor_type,
        // These name themselves: the status reached does not say what happened.
        "description": match event_type.as_str() {
            "return_requested" => "Return requested",
            "rescheduled" => "Delivery rescheduled",
            "box_repriced" => "Box price updated",
            _ => status_description(&to_status),
        },
        "location":    location,
        "occurred_at": occurred_at,
        "metadata":    metadata,
    })
}

/// `GET /v1/shipments/:id/events` — authenticated timeline for the admin/ops
/// shipment detail panel. Tenant-scoped.
async fn list_shipment_events(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_READ)?;
    // The timeline is the shipment's, so the same by-id rule applies: tenant, the
    // booker for merchants and customers, and the linked partner for a
    // partner-bound token. It used to check the tenant only, so any holder of
    // shipments:read could read any shipment's events by id.
    let partner = partner_access(&claims)?;
    s.query.get_for(id, &acting_as(&claims), partner).await?;
    let rows = sqlx::query(
        r#"SELECT event_type, from_status, to_status, actor_type, metadata, created_at
             FROM order_intake.shipment_events
            WHERE shipment_id = $1 AND tenant_id = $2
            ORDER BY created_at ASC"#,
    )
    .bind(id)
    .bind(claims.tenant_id)
    .fetch_all(&s.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let events: Vec<serde_json::Value> = rows.iter().map(event_row_to_json).collect();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({ "events": events }))))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

pub fn router(state: AppState) -> Router {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );
    // Authenticated /v1 routes (JWT required via auth_layer).
    let authed = Router::new()
        .route("/shipments",        post(create_shipment).get(list_shipments))
        .route("/shipments/bulk",   post(bulk_create_shipments))
        .route("/shipments/quote",  post(quote::get_quote))
        .route("/shipments/price",  post(price::get_price))
        .route("/shipments/box-offers", post(box_offers::list_box_offers))
        // Checkouts opened and ordered, without personal data.
        .route("/shipments/checkout-steps",   post(checkout_steps::record))
        .route("/shipments/checkout-summary", get(checkout_steps::summary))
        // Whole-home moving: the catalogue, the calendar, a signed quote.
        .route("/shipments/home/catalogue", get(home_move::catalogue))
        .route("/shipments/home/slots",     get(home_move::slots))
        .route("/shipments/home/quote",     post(home_move::quote))
        .route("/shipments/home",           post(home_move::book))
        // The priority waitlist for fully booked dates.
        .route("/shipments/home/waitlist",   post(home_waitlist::join).get(home_waitlist::mine))
        .route("/shipments/home/waitlist/:id",       axum::routing::delete(home_waitlist::withdraw))
        .route("/shipments/home/waitlist/:id/claim", post(home_waitlist::claim))
        // Packing first, the boxes later.
        .route("/box-orders/packing-offers", post(box_orders::packing_offers))
        .route("/box-orders",                 post(box_orders::create).get(box_orders::list))
        .route("/box-orders/points-owed",     get(points_owed::list))
        .route("/box-orders/:id",             get(box_orders::get_order))
        .route("/box-orders/:id/ready",       post(box_orders::ready))
        .route("/box-orders/:id/ready/price", post(box_orders::ready_price))
        .route("/box-orders/:id/cancel",      post(box_orders::cancel))
        .route("/box-orders/:id/close",       post(box_orders::close))
        .route("/box-orders/:id/pay-cash",    post(box_orders::pay_cash))
        .route("/accessorials",     get(accessorials::list_accessorials))
        .route("/shipments/:id",    get(get_shipment))
        .route("/shipments/:id/events",     get(list_shipment_events))
        .route("/shipments/:id/home",       get(home_move::detail))
        .route("/shipments/:id/home/survey",   post(home_move::submit_survey))
        .route("/shipments/:id/home/addendum", get(home_move::get_addendum))
        .route("/shipments/:id/home/addendum/:addendum_id/approve", post(home_move::approve_addendum))
        .route("/shipments/:id/home/addendum/:addendum_id/decline", post(home_move::decline_addendum))
        .route("/shipments/:id/home/addendum/:addendum_id/approve-on-site", post(home_move::approve_on_site))
        .route("/shipments/:id/home/photos",   post(home_photos::add).get(home_photos::list))
        .route("/shipments/:id/cancel",     post(cancel_shipment))
        .route("/shipments/:id/stop-and-return", post(stop_and_return::handler))
        .route("/shipments/:id/cancellation-preview", get(cancellation_preview))
        .route("/shipments/:id/reschedule", post(reschedule_shipment))
        .route("/shipments/:id/status",     put(admin_override_status))
        .route("/address/lookup",           get(lookup_address))
        .layer(auth_layer);

    Router::new()
        .route("/health", get(|| async { axum::Json(serde_json::json!({"status":"ok","service":"order-intake"})) }))
        .nest("/v1", authed)
        // Service-to-service endpoints: no JWT, the shared internal secret instead.
        .nest("/v1/internal", logisticos_auth::internal::protect(Router::new()
            .route("/shipments",             post(internal_create_shipment))
            .route("/shipments/dims",        get(batch_shipment_dims))
            .route("/shipments/:id/billing", get(get_shipment_billing))
            .route("/shipments/:id/box-sizes", get(box_reprice::box_sizes))
            .route("/shipments/:id/box-price", post(box_reprice::box_price))
            .route("/shipments/:id/status",  put(internal_override_status))
            .route("/billing/shipments",     get(list_billing_shipments))
            .route("/address/lookup",        get(internal_lookup_address))
        ))
        .with_state(state)
}


/// Internal endpoint called by the connectors service after verifying platform HMAC.
/// No JWT: the router requires the shared internal secret.
async fn internal_create_shipment(
    State(s): State<AppState>,
    Json(cmd): Json<InternalCreateShipmentCommand>,
) -> impl IntoResponse {
    cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
    // Derive AWB tenant code from slug (same algorithm as the authenticated handler).
    let tenant_code: String = cmd.tenant_slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() && *c != 'O' && *c != 'I')
        .take(3)
        .collect::<String>()
        .to_uppercase();

    // Connector orders are never refused over phone format: normalise, and if
    // the result is still out of range keep the phone as given and say so.
    let normalized = crate::application::commands::normalize_phone(&cmd.customer_phone);
    let customer_phone = if crate::application::commands::phone_in_range(&normalized) {
        normalized
    } else {
        tracing::warn!(
            tenant_id = %cmd.tenant_id, source_platform = %cmd.source_platform,
            external_order_id = ?cmd.external_order_id,
            "connector order has an unusable phone ({} chars after normalising) - accepted as given",
            normalized.chars().count()
        );
        cmd.customer_phone.clone()
    };

    let create_cmd = CreateShipmentCommand {
        tenant_id:         cmd.tenant_id,
        merchant_id:       cmd.merchant_id,
        tenant_code,
        customer_name:     cmd.customer_name,
        customer_phone,
        customer_email:    cmd.customer_email,
        sender_name:       None,
        sender_phone:      None,
        sender_email:      None,
        origin:            cmd.origin,
        destination:       cmd.destination,
        service_type:      cmd.service_type,
        weight_grams:      cmd.weight_grams,
        length_cm:         cmd.length_cm,
        width_cm:          cmd.width_cm,
        height_cm:         cmd.height_cm,
        declared_value_cents: cmd.declared_value_cents,
        cod_amount_cents:  cmd.cod_amount_cents,
        special_instructions: cmd.special_instructions,
        merchant_reference: cmd.merchant_reference,
        description:       cmd.description,
        source_platform:   Some(cmd.source_platform),
        external_order_id: cmd.external_order_id,
        piece_count:       None,
        pieces:            None,
        booked_by_customer: false,
        auto_dispatch:     Some(true),
        merchant_name:     None,
        delivery_category: None,
        quote_token:       None,
        home_booking:      None,
        box_job:           None,
        pay_by_card:       false,
        visit_on:          None,
        intake:            None,
        idempotency_key:   cmd.idempotency_key,
        freight_mode: None,
        fragile: false,
        redeem_points: false,
        expected_fee_cents: None,
        partner: None,
        tenant_currency: None,
    };

    match s.svc.create(create_cmd).await {
        Ok(result) => Ok::<_, AppError>((
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id":  result.shipment.id.inner(),
                "awb": result.shipment.awb.as_str(),
                "status": "pending",
            })),
        )),
        Err(e) => {
            tracing::error!(error = ?e, "internal_create_shipment: service error");
            Err(e)
        }
    }
}

/// `GET /v1/internal/shipments/:id/billing`
///
/// Billing facts for one shipment. Consumed by payments (invoice/receipt
/// amounts) and by pod, which uses `service_code` + `declared_value_cents` as
/// the server-side authority for Track A/B classification when a driver opens
/// a Proof of Pickup. Those two fields are booking data, not computed fees —
/// a driver's device must never be authoritative for the amount that debits
/// that same driver's ledger.
async fn get_shipment_billing(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    let shipment = s.query.get_by_id(id).await?;

    // A customer's booking is billed the price fixed then, nothing on top.
    let stored = s.svc.repo.booking_fee(id).await.map_err(AppError::Internal)?;
    let booking_kind = s.svc.repo.booking_kind(id).await.map_err(AppError::Internal)?;
    let partner_carrier_id = s.svc.repo.partner_carrier_id(id).await.map_err(AppError::Internal)?;
    let points_off_cents = s.svc.repo.points_off_cents(id).await.map_err(AppError::Internal)?;
    let paid_online = shipment.payment_status == PaymentRequirement::Paid;
    let paid_online_cents = shipment.booking_amount_cents.filter(|_| paid_online);
    let fee_cents = stored.as_ref().map(|f| f.0);
    let fee_currency = stored.as_ref().map(|f| f.1.clone());
    let (base_freight, fuel_surcharge, insurance, currency) = match stored {
        Some((fee, currency)) => (fee, 0, 0, currency),
        None => {
            let base = shipment.compute_base_fee();
            let fuel = (base.amount as f64 * 0.05).round() as i64; // 5% fuel levy
            let insurance = shipment.declared_value
                .map(|v| (v.amount as f64 * 0.005).round() as i64) // 0.5% of declared value
                .unwrap_or(0);
            (base.amount, fuel, insurance, format!("{:?}", base.currency))
        }
    };
    let total = base_freight + fuel_surcharge + insurance;

    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({
        "shipment_id":          id,
        // The booking's tenant. pod compares it with the caller's tenant, so a
        // shipment that exists but belongs to someone else reads as not found.
        "tenant_id":            shipment.tenant_id.inner(),
        "awb":                  shipment.awb.as_str(),
        "merchant_id":          shipment.merchant_id.inner(),
        "currency":             currency,
        "base_freight":         base_freight,
        "fuel_surcharge":       fuel_surcharge,
        "insurance":            insurance,
        "total":                total,
        // Booking-time classification — "balikbayan" is the exact string the
        // payments pickup consumer gates the Track A ledger debit on.
        // Read by pod to resolve the delivery PIN recipient from the booking
        // record rather than from whatever phone the caller put in the body.
        "customer_phone":       shipment.customer_phone,
        "service_code":         shipment.service_type.as_str(),
        "declared_value_cents": shipment.declared_value.map(|v| v.amount),
        // Paying for a box at pickup: pod works out what the driver collects,
        // payments who the receipt is for.
        "booking_kind":         booking_kind,
        "fee_cents":            fee_cents,
        "fee_currency":         fee_currency,
        "paid_online":          paid_online,
        // Payments books the partner's share of a card sale from these three.
        "paid_online_cents":    paid_online_cents,
        "points_off_cents":     points_off_cents,
        "partner_carrier_id":   partner_carrier_id,
        "booked_by_customer":   shipment.booked_by_customer,
        // Who booked, and so pays. `customer_name`/`customer_phone` on a
        // shipment are the recipient's; the sender's contact is not stored.
        // A customer's own booking carries the booker's email.
        "booker_name":          None::<String>,
        "booker_email":         shipment.customer_email.filter(|_| shipment.booked_by_customer),
        "booker_phone":         None::<String>,
    }))))
}

/// A token that only drives: every role is a field role.
///
/// `shipments_tenant_wide` gives drivers the whole tenant, and it has to: a
/// driver reads the shipments it carries by id and order-intake does not know
/// who carries what. The *list* is different. It enumerates every customer's
/// shipment, no driver app calls it, and a neighbourhood rider is a plain
/// `driver` token, so the list is refused to field workers with no partner
/// scope. A rider bound to a partner (`pid`) keeps it, narrowed to that
/// partner's linked shipments. A user who also holds a staff role (dispatcher,
/// readonly, ...) is judged by that role.
fn field_worker_only(roles: &[String]) -> bool {
    !roles.is_empty() && roles.iter().all(|r| matches!(r.as_str(), "driver" | "courier"))
}

async fn list_shipments(
    State(s): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<crate::application::queries::ListShipmentsQuery>,
) -> impl IntoResponse {
    claims.require_permission(permissions::SHIPMENT_READ)?;
    let partner = partner_access(&claims)?;
    // A rider bound to a partner is already narrowed to that partner's linked
    // shipments by `partner`; only an unbound field worker would see the tenant.
    if field_worker_only(&claims.roles) && matches!(partner, logisticos_auth::partner::PartnerAccess::Unscoped) {
        return Err(AppError::Forbidden { resource: "shipment list".into() });
    }
    let (shipments, total) = s.query.list(&actor_of(&claims), partner, q).await?;
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({
        "shipments": shipments,
        "total": total,
    }))))
}

async fn list_billing_shipments(
    State(s): State<AppState>,
    Query(q): Query<crate::application::queries::BillingShipmentsQuery>,
) -> impl IntoResponse {
    let shipments = s.query.list_for_billing(q).await?;
    let count = shipments.len();
    Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({
        "shipments": shipments,
        "count":     count,
    }))))
}

/// `GET /v1/internal/shipments/dims`
///
/// Internal endpoint — no JWT required (Istio mTLS enforces caller identity).
/// Returns declared weight and dimensions for a batch of shipment IDs so that
/// hub-ops can enrich the consolidation manifest with real box sizes.
///
/// Query params: `?shipment_ids=<uuid>&shipment_ids=<uuid>...` (up to 500)
struct DimsQuery {
    shipment_ids: Vec<Uuid>,
}

impl DimsQuery {
    /// `axum::extract::Query` cannot read a repeated key into a `Vec`, so the
    /// form hub-ops sends was a 400 on every request.
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        let shipment_ids = raw
            .unwrap_or_default()
            .split('&')
            .filter_map(|pair| pair.strip_prefix("shipment_ids="))
            .map(|id| id.parse().map_err(|_| "shipment_ids must be UUIDs".to_owned()))
            .collect::<Result<_, _>>()?;
        Ok(Self { shipment_ids })
    }
}

#[derive(sqlx::FromRow)]
struct DimsRow {
    shipment_id: Uuid,
    awb:         String,
    weight_g:    i32,
    length_cm:   Option<i32>,
    width_cm:    Option<i32>,
    height_cm:   Option<i32>,
    piece_count: i16,
}

async fn batch_shipment_dims(
    State(s): State<AppState>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> impl IntoResponse {
    let q = DimsQuery::parse(raw.as_deref()).map_err(AppError::Validation)?;
    if q.shipment_ids.is_empty() {
        return Ok::<_, AppError>((StatusCode::OK, Json(serde_json::json!({ "dims": [] }))));
    }

    // Cap to 500 IDs per call — prevents accidental large queries.
    let ids: Vec<Uuid> = q.shipment_ids.into_iter().take(500).collect();

    let rows = sqlx::query_as::<_, DimsRow>(
        r#"SELECT id          AS shipment_id,
                  awb,
                  weight_grams AS weight_g,
                  length_cm,
                  width_cm,
                  height_cm,
                  piece_count
             FROM order_intake.shipments
            WHERE id = ANY($1)"#,
    )
    .bind(&ids)
    .fetch_all(&s.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let dims: Vec<serde_json::Value> = rows.into_iter().map(|r| serde_json::json!({
        "shipment_id": r.shipment_id,
        "awb":         r.awb,
        "weight_g":    r.weight_g,
        "length_cm":   r.length_cm,
        "width_cm":    r.width_cm,
        "height_cm":   r.height_cm,
        "piece_count": r.piece_count,
    })).collect();

    Ok((StatusCode::OK, Json(serde_json::json!({ "dims": dims }))))
}

// ---------------------------------------------------------------------------
// Address reference lookup
// ---------------------------------------------------------------------------

/// Query parameters accepted by both the authenticated and internal endpoints.
///
/// At least one of `postal_code`, `city`, or `q` must be provided.
/// - `postal_code` — exact match (fast; use for zip-to-city autofill)
/// - `city`        — case-insensitive prefix match (use for type-ahead dropdowns)
/// - `q`           — fuzzy contains match across city + state_province
#[derive(Deserialize)]
struct AddressLookupParams {
    country_code: String,
    postal_code:  Option<String>,
    city:         Option<String>,
    q:            Option<String>,
    #[serde(default = "default_address_limit")]
    limit:        i64,
}

fn default_address_limit() -> i64 { 20 }

/// `GET /v1/address/lookup` — JWT-authenticated (any role).
///
/// Example requests — `text`, because an untagged fence defaults to `rust` and
/// rustdoc then tries to compile these URLs. That is what had order-intake's
/// whole doc-test job failing.
///
/// ```text
/// GET /v1/address/lookup?country_code=PH&postal_code=1600
/// GET /v1/address/lookup?country_code=PH&city=Mak&limit=10
/// GET /v1/address/lookup?country_code=PH&q=Makati
/// GET /v1/address/lookup?country_code=US&postal_code=10001
/// ```
async fn lookup_address(
    State(s): State<AppState>,
    _claims: AuthClaims,
    Query(params): Query<AddressLookupParams>,
) -> impl IntoResponse {
    run_address_lookup(&s.pool, params).await
}

/// `GET /v1/internal/address/lookup` — no JWT; mTLS only.
///
/// Used by other microservices (dispatch, engagement, hub-ops) to resolve
/// addresses without requiring a tenant JWT.
async fn internal_lookup_address(
    State(s): State<AppState>,
    Query(params): Query<AddressLookupParams>,
) -> impl IntoResponse {
    run_address_lookup(&s.pool, params).await
}

async fn run_address_lookup(
    pool: &sqlx::PgPool,
    p: AddressLookupParams,
) -> Result<impl IntoResponse, AppError> {
    if p.country_code.len() != 2 {
        return Err(AppError::Validation(
            "country_code must be a 2-letter ISO 3166-1 alpha-2 code (e.g. PH, US, SG)".into(),
        ));
    }
    if p.postal_code.is_none() && p.city.is_none() && p.q.is_none() {
        return Err(AppError::Validation(
            "Provide at least one of: postal_code, city, q".into(),
        ));
    }

    let limit = p.limit.clamp(1, 100);
    let country = p.country_code.to_uppercase();

    let rows: Vec<AddressCode> = if let Some(postal) = p.postal_code {
        // Exact postal code match — fastest path; used for zip-to-city autofill.
        sqlx::query_as::<_, AddressCode>(
            r#"SELECT country_code, postal_code, city, state_province, region, time_zone
                 FROM reference.address_codes
                WHERE country_code = $1
                  AND postal_code  = $2
                ORDER BY city
                LIMIT $3"#,
        )
        .bind(&country)
        .bind(&postal)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?

    } else if let Some(city_prefix) = p.city {
        // Case-insensitive prefix match — use for live type-ahead dropdowns.
        // Backed by idx_addrref_city_prefix (text_pattern_ops) for fast LIKE 'x%'.
        sqlx::query_as::<_, AddressCode>(
            r#"SELECT country_code, postal_code, city, state_province, region, time_zone
                 FROM reference.address_codes
                WHERE country_code = $1
                  AND lower(city)  LIKE lower($2) || '%'
                ORDER BY city
                LIMIT $3"#,
        )
        .bind(&country)
        .bind(&city_prefix)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?

    } else {
        // Fuzzy contains search across city + state_province — backed by pg_trgm GIN index.
        // Used for broad "search anything" UX (e.g. merchant types "Metro" to find all NCR cities).
        let term = p.q.unwrap_or_default();
        sqlx::query_as::<_, AddressCode>(
            r#"SELECT country_code, postal_code, city, state_province, region, time_zone
                 FROM reference.address_codes
                WHERE country_code = $1
                  AND (lower(city)           LIKE '%' || lower($2) || '%'
                    OR lower(state_province) LIKE '%' || lower($2) || '%')
                ORDER BY city
                LIMIT $3"#,
        )
        .bind(&country)
        .bind(&term)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?
    };

    let total = rows.len();
    Ok((StatusCode::OK, Json(serde_json::json!({
        "data":  rows,
        "total": total,
    }))))
}

#[cfg(test)]
mod list_scope_tests {
    use super::field_worker_only;

    fn roles(r: &[&str]) -> Vec<String> { r.iter().map(|s| (*s).to_owned()).collect() }

    #[test]
    fn a_driver_or_courier_token_may_not_list_the_tenant() {
        assert!(field_worker_only(&roles(&["driver"])));
        assert!(field_worker_only(&roles(&["courier"])));
        assert!(field_worker_only(&roles(&["driver", "courier"])));
    }

    #[test]
    fn a_staff_role_keeps_the_list() {
        for staff in ["admin", "tenant_admin", "dispatcher", "hub_scanner", "readonly", "partner", "merchant"] {
            assert!(!field_worker_only(&roles(&[staff])), "{staff}");
            assert!(!field_worker_only(&roles(&["driver", staff])), "driver + {staff}");
        }
    }

    #[test]
    fn no_roles_is_left_to_the_permission_check() {
        assert!(!field_worker_only(&[]));
    }
}

#[cfg(test)]
mod dims_query_tests {
    use super::*;

    #[test]
    fn every_repeated_shipment_id_is_read() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let q = DimsQuery::parse(Some(&format!("shipment_ids={a}&shipment_ids={b}"))).expect("the form hub-ops sends");
        assert_eq!(q.shipment_ids, vec![a, b]);
        assert!(DimsQuery::parse(None).expect("no ids").shipment_ids.is_empty());
        assert!(DimsQuery::parse(Some("shipment_ids=nope")).is_err());
    }
}
