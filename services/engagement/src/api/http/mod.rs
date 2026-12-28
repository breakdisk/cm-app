//! HTTP API layer for the Engagement service.
//!
//! Exposes REST endpoints for notification dispatch, template management, and
//! campaign read-access. All mutating routes require JWT authentication and
//! appropriate RBAC permissions.  Prometheus metrics are served at `/metrics`;
//! liveness and readiness probes at `/health` and `/ready`.

pub mod consent;
pub mod inbox;
mod internal_send;
pub mod job_call;
pub mod job_chat;
pub mod webhook;

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_errors::AppError;

use crate::{
    application::services::notification_service::{consent_addresses, NotificationService},
    domain::entities::{
        notification::NotificationPriority,
        template::{NotificationChannel, NotificationTemplate, TemplatePurpose},
    },
    infrastructure::{
        channels::push::Recipient as PushRecipient,
        db::{consent::ConsentDb, NotificationDb},
    },
};

// ---------------------------------------------------------------------------
// Permission constants
// Engagement service permissions follow the `<resource>:<action>` convention.
// ---------------------------------------------------------------------------

// Imported, not re-declared. These were private string literals here, matching
// no entry in the RBAC catalogue, so no role could ever hold them and all 11
// endpoints below returned 403 to every caller. Importing them means a rename
// on either side is a compile error.
use logisticos_auth::rbac::permissions::{
    ENGAGEMENT_READ as PERM_READ,
    ENGAGEMENT_READ_OWN as PERM_READ_OWN,
    ENGAGEMENT_SEND as PERM_SEND,
    ENGAGEMENT_TEMPLATES_WRITE as PERM_TEMPLATES_WRITE,
};

/// How much of the tenant's notification history a caller may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadScope {
    /// Staff roles: any customer, or the whole tenant.
    Tenant,
    /// End customer: their own rows only, keyed by the user id in the token.
    OwnOnly,
}

/// Tenant-wide read wins when a caller holds both, so granting an end customer
/// a staff role does not accidentally *narrow* what they can see.
fn scope_for(has_tenant_read: bool, has_own_read: bool) -> Option<ReadScope> {
    match (has_tenant_read, has_own_read) {
        (true, _) => Some(ReadScope::Tenant),
        (false, true) => Some(ReadScope::OwnOnly),
        (false, false) => None,
    }
}

fn read_scope(claims: &AuthClaims) -> Result<ReadScope, AppError> {
    scope_for(claims.has_permission(PERM_READ), claims.has_permission(PERM_READ_OWN))
        .ok_or_else(|| AppError::Forbidden { resource: "notification".into() })
}

/// Which `customer_id` the query actually filters on.
///
/// `requested` is what the caller asked for and is discarded outright under
/// `OwnOnly` — not compared, not validated, replaced. A comparison would still
/// leak whether a guessed id exists via the difference between "forbidden" and
/// "empty"; substitution cannot.
fn effective_customer_filter(
    scope: ReadScope,
    requested: Option<Uuid>,
    own: Uuid,
) -> Option<Uuid> {
    match scope {
        ReadScope::Tenant => requested,
        ReadScope::OwnOnly => Some(own),
    }
}

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct AppState {
    pub notification_svc: Arc<NotificationService>,
    pub db: PgPool,
    /// Asks order-intake and driver-ops who is on a job, for the chat thread.
    pub job_participants: Arc<crate::infrastructure::job_participants::JobParticipants>,
    /// Masked calling between the two people on a job. Off without a voice number.
    pub masked_calls: Arc<crate::infrastructure::masked_calls::MaskedCalls>,
}

// ---------------------------------------------------------------------------
// Request types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct SendNotificationRequest {
    pub customer_id:   Uuid,
    /// "whatsapp" | "sms" | "email" | "push"
    pub channel:       String,
    pub template_id:   Uuid,
    pub template_vars: HashMap<String, String>,
    /// "high" | "normal" | "low"  (defaults to "normal")
    #[serde(default = "default_priority_str")]
    pub priority:      String,
}

fn default_priority_str() -> String { "normal".into() }

#[derive(Debug, Deserialize)]
pub struct CreateTemplateRequest {
    pub name:          String,
    pub channel:       String,
    pub subject:       Option<String>,
    /// Handlebars-style body template — variables delimited by `{{var}}`
    pub body_template: String,
    pub variables:     Vec<String>,
    /// "order" | "marketing". Required; optional here so that leaving it out is
    /// answered with the choices.
    pub purpose:       Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTemplateRequest {
    pub name:          Option<String>,
    pub subject:       Option<String>,
    pub body_template: Option<String>,
    pub variables:     Option<Vec<String>>,
    pub is_active:     Option<bool>,
    pub purpose:       Option<String>,
}

/// Query parameters for `GET /v1/notifications`
#[derive(Debug, Deserialize)]
pub struct ListNotificationsQuery {
    pub customer_id: Option<Uuid>,
    pub status:      Option<String>,
    #[serde(default = "default_page")]
    pub page:        u64,
    #[serde(default = "default_limit")]
    pub limit:       u64,
}

fn default_page()  -> u64 { 1  }
fn default_limit() -> u64 { 20 }

impl ListNotificationsQuery {
    fn clamp_limit(&self) -> i64 { self.limit.clamp(1, 100) as i64 }
    fn offset(&self) -> i64 {
        ((self.page.saturating_sub(1)) * self.limit.clamp(1, 100)) as i64
    }
}

/// Query parameters for `GET /v1/campaigns`
#[derive(Debug, Deserialize)]
pub struct ListCampaignsQuery {
    #[serde(default = "default_page")]
    pub page:  u64,
    #[serde(default = "default_limit")]
    pub limit: u64,
}

// ---------------------------------------------------------------------------
// Helpers: parse channel / priority strings to domain enums
// ---------------------------------------------------------------------------

fn parse_channel(s: &str) -> Result<NotificationChannel, AppError> {
    match s {
        "whatsapp"  => Ok(NotificationChannel::WhatsApp),
        "sms"       => Ok(NotificationChannel::Sms),
        "email"     => Ok(NotificationChannel::Email),
        "push"      => Ok(NotificationChannel::Push),
        "messenger" => Ok(NotificationChannel::Messenger),
        "telegram"  => Ok(NotificationChannel::Telegram),
        "x"         => Ok(NotificationChannel::X),
        "viber"     => Ok(NotificationChannel::Viber),
        "wechat"    => Ok(NotificationChannel::WeChat),
        "line"      => Ok(NotificationChannel::Line),
        "slack"     => Ok(NotificationChannel::Slack),
        other => Err(AppError::Validation(format!(
            "Unknown channel '{}': must be one of whatsapp, sms, email, push, messenger, telegram, x, viber, wechat, line, slack", other
        ))),
    }
}

fn parse_priority(s: &str) -> NotificationPriority {
    match s {
        "high" => NotificationPriority::High,
        "low"  => NotificationPriority::Low,
        _      => NotificationPriority::Normal,
    }
}

fn parse_purpose(s: Option<&str>) -> Result<TemplatePurpose, AppError> {
    match s {
        Some("order")     => Ok(TemplatePurpose::Order),
        Some("marketing") => Ok(TemplatePurpose::Marketing),
        _ => Err(AppError::Validation("purpose must be 'order' or 'marketing'".into())),
    }
}

/// The answer to give instead of sending, when `template` is marketing and the
/// company does not hold a yes for `recipient`. Order templates are never looked up.
async fn refused_without_consent(
    pool:      &PgPool,
    template:  &NotificationTemplate,
    tenant_id: Uuid,
    recipient: &str,
) -> Result<Option<serde_json::Value>, AppError> {
    if template.purpose == TemplatePurpose::Order {
        return Ok(None);
    }
    let addresses = consent_addresses(template.channel, recipient);
    let yes = ConsentDb::new(pool.clone())
        .yes_among(tenant_id, &addresses)
        .await
        .map_err(AppError::Internal)?;
    let allowed = !addresses.is_empty() && yes.len() == addresses.len();
    Ok((!allowed).then(|| serde_json::json!({ "status": "skipped", "reason": "no_consent" })))
}

// ---------------------------------------------------------------------------
// Notification handlers
// ---------------------------------------------------------------------------

/// `POST /v1/notifications/send`
///
/// Loads the named template from the database, renders it with the supplied
/// variables, dispatches the notification through the appropriate channel
/// adapter, and persists the result.
async fn send_notification(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<SendNotificationRequest>,
) -> impl IntoResponse {
    claims.require_permission(PERM_SEND)?;

    let tenant_uuid = claims.tenant_id;
    let db          = NotificationDb::new(state.db.clone());
    let channel     = parse_channel(&req.channel)?;
    let priority    = parse_priority(&req.priority);

    // Load template — tenant-scoped plus global templates (tenant_id IS NULL).
    let template = db
        .find_template_by_id(req.template_id, tenant_uuid)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound {
            resource: "template",
            id: req.template_id.to_string(),
        })?;

    if !template.is_active {
        return Err(AppError::BusinessRule(
            "Template is inactive and cannot be used for dispatch".into(),
        ));
    }

    // Validate that the template channel matches the requested channel.
    if template.channel != channel {
        return Err(AppError::Validation(format!(
            "Template channel '{}' does not match request channel '{}'",
            template.channel.as_str(),
            channel.as_str(),
        )));
    }

    // Build template variables as JSON for rendering.
    let vars_json = serde_json::to_value(&req.template_vars)
        .map_err(|e| AppError::Validation(e.to_string()))?;

    // The `recipient` field (phone number or email address) must be provided
    // in template_vars.  Production will resolve this from the CDP.
    let recipient = req
        .template_vars
        .get("recipient")
        .cloned()
        .unwrap_or_default();

    if recipient.is_empty() {
        return Err(AppError::Validation(
            "template_vars must include 'recipient' (phone or email address)".into(),
        ));
    }

    if let Ok(PushRecipient::Contact { tenant_id, .. }) = PushRecipient::parse(&recipient) {
        if tenant_id != tenant_uuid {
            return Err(AppError::Forbidden { resource: "recipient".into() });
        }
    }

    if let Some(skipped) = refused_without_consent(&state.db, &template, tenant_uuid, &recipient).await? {
        return Ok((StatusCode::OK, Json(skipped)));
    }

    let mut notification = NotificationService::build_from_template(
        &template,
        tenant_uuid,
        req.customer_id,
        recipient,
        &vars_json,
        priority,
    )?;

    // Persist before dispatch so the record exists even if dispatch fails.
    db.insert_notification(&notification)
        .await
        .map_err(AppError::Internal)?;

    state.notification_svc.dispatch(&mut notification).await?;

    // Update status after dispatch completes (sent or failed).
    db.update_status(
        notification.id,
        notification.status,
        notification.provider_message_id.clone(),
    )
    .await
    .map_err(AppError::Internal)?;

    Ok::<_, AppError>((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "id":     notification.id,
            "status": notification.status,
        })),
    ))
}

/// `GET /v1/notifications/:id`
async fn get_notification(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    let scope = read_scope(&claims)?;

    let db = NotificationDb::new(state.db.clone());
    let notification = db
        .find_by_id(id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "notification", id: id.to_string() })?;

    // Tenant isolation — a notification from another tenant must not be visible.
    if notification.tenant_id != claims.tenant_id {
        return Err(AppError::Forbidden { resource: "notification".into() });
    }

    // The list endpoint pins the query; this one takes an id directly, so the
    // same rule has to be re-checked against the row that came back. Without
    // it a customer could read any notification in their tenant by guessing
    // an id, which is the leak the pin above exists to prevent.
    if scope == ReadScope::OwnOnly && notification.customer_id != claims.user_id {
        return Err(AppError::Forbidden { resource: "notification".into() });
    }

    Ok::<_, AppError>((StatusCode::OK, Json(notification)))
}

/// `GET /v1/notifications?customer_id=&status=&page=&limit=`
async fn list_notifications(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<ListNotificationsQuery>,
) -> impl IntoResponse {
    // A self-scoped caller (the customer app) may read only its own history.
    // Its customer_id is taken from the token, never from the query string —
    // the app sources that value from device storage, so as a request
    // parameter it is a claim by the caller about who they are, not proof.
    // The tenant-wide branch below is the reason this matters: without the
    // pin, `?customer_id=` omitted would list every customer in the tenant.
    let scope = read_scope(&claims)?;

    let tenant_uuid = claims.tenant_id;
    let db          = NotificationDb::new(state.db.clone());

    let effective_customer_id =
        effective_customer_filter(scope, q.customer_id, claims.user_id);

    let notifications = if let Some(customer_id) = effective_customer_id {
        db.list_by_customer(customer_id, tenant_uuid, q.clamp_limit(), q.offset())
            .await
            .map_err(AppError::Internal)?
    } else {
        db.list_by_tenant(tenant_uuid, q.status.as_deref(), q.clamp_limit(), q.offset())
            .await
            .map_err(AppError::Internal)?
    };

    let count = notifications.len();
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "notifications": notifications,
            "page":          q.page,
            "limit":         q.clamp_limit(),
            "count":         count,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Template handlers
// ---------------------------------------------------------------------------

/// `POST /v1/templates`
async fn create_template(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<CreateTemplateRequest>,
) -> impl IntoResponse {
    claims.require_permission(PERM_TEMPLATES_WRITE)?;

    let channel = parse_channel(&req.channel)?;
    let purpose = parse_purpose(req.purpose.as_deref())?;

    if req.body_template.trim().is_empty() {
        return Err(AppError::Validation("body_template must not be empty".into()));
    }

    let template = NotificationTemplate {
        id:          Uuid::new_v4(),
        tenant_id:   Some(claims.tenant_id),
        template_id: req.name.to_lowercase().replace(' ', "_"),
        channel,
        language:    "en".into(),
        subject:     req.subject,
        body:        req.body_template,
        variables:   req.variables,
        is_active:   true,
        purpose,
    };

    let db = NotificationDb::new(state.db.clone());
    db.insert_template(&template)
        .await
        .map_err(AppError::Internal)?;

    Ok::<_, AppError>((StatusCode::CREATED, Json(template)))
}

/// `GET /v1/templates`
async fn list_templates(
    State(state): State<AppState>,
    claims: AuthClaims,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let db = NotificationDb::new(state.db.clone());
    let templates = db
        .list_templates(claims.tenant_id)
        .await
        .map_err(AppError::Internal)?;

    let count = templates.len();
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "templates": templates,
            "count":     count,
        })),
    ))
}

/// `GET /v1/templates/:id`
async fn get_template(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let db = NotificationDb::new(state.db.clone());
    let template = db
        .find_template_by_id(id, claims.tenant_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "template", id: id.to_string() })?;

    Ok::<_, AppError>((StatusCode::OK, Json(template)))
}

/// `PUT /v1/templates/:id`
async fn update_template(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateTemplateRequest>,
) -> impl IntoResponse {
    claims.require_permission(PERM_TEMPLATES_WRITE)?;

    let db = NotificationDb::new(state.db.clone());
    let mut template = db
        .find_template_by_id(id, claims.tenant_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "template", id: id.to_string() })?;

    // Only tenant-owned templates may be mutated; global templates (tenant_id
    // IS NULL) are read-only from the API layer.
    if template.tenant_id != Some(claims.tenant_id) {
        return Err(AppError::Forbidden { resource: "template".into() });
    }

    // Apply partial updates — None fields leave the existing value untouched.
    if let Some(name) = req.name {
        template.template_id = name.to_lowercase().replace(' ', "_");
    }
    if let Some(subject) = req.subject {
        template.subject = Some(subject);
    }
    if let Some(body) = req.body_template {
        if body.trim().is_empty() {
            return Err(AppError::Validation("body_template must not be empty".into()));
        }
        template.body = body;
    }
    if let Some(vars) = req.variables {
        template.variables = vars;
    }
    if let Some(active) = req.is_active {
        template.is_active = active;
    }
    if let Some(purpose) = req.purpose {
        template.purpose = parse_purpose(Some(&purpose))?;
    }

    db.update_template(&template)
        .await
        .map_err(AppError::Internal)?;

    Ok::<_, AppError>((StatusCode::OK, Json(template)))
}

// ---------------------------------------------------------------------------
// Campaign handlers  (read-only — write ops live in the marketing service)
// ---------------------------------------------------------------------------

/// `GET /v1/campaigns`
///
/// Returns a lightweight campaign projection from the `engagement.campaigns`
/// view, letting the engagement frontend display send status alongside
/// notification activity without calling the marketing service directly.
async fn list_campaigns(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<ListCampaignsQuery>,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let limit  = q.limit.clamp(1, 100) as i64;
    let offset = ((q.page.saturating_sub(1)) * q.limit.clamp(1, 100)) as i64;

    let db = NotificationDb::new(state.db.clone());
    let campaigns = db
        .list_campaigns(claims.tenant_id, limit, offset)
        .await
        .map_err(AppError::Internal)?;

    let count = campaigns.len();
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "campaigns": campaigns,
            "page":      q.page,
            "limit":     limit,
            "count":     count,
        })),
    ))
}

/// `GET /v1/campaigns/:id`
async fn get_campaign(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let db = NotificationDb::new(state.db.clone());
    let campaign = db
        .find_campaign_by_id(id, claims.tenant_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "campaign", id: id.to_string() })?;

    Ok::<_, AppError>((StatusCode::OK, Json(campaign)))
}

/// `GET /v1/campaigns/:id/sends?page=&limit=`
///
/// Returns per-recipient send rows for one campaign.  Useful for Merchant Portal
/// drill-down: see exactly which recipients were sent to, which failed, and any
/// provider error messages — without requiring a separate query to the marketing
/// service.
async fn list_campaign_sends(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Query(q): Query<ListCampaignsQuery>,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let limit  = q.limit.clamp(1, 200) as i64;
    let offset = ((q.page.saturating_sub(1)) * q.limit.clamp(1, 200)) as i64;

    let db = NotificationDb::new(state.db.clone());

    // Verify the campaign exists and belongs to this tenant before listing sends.
    let campaign = db
        .find_campaign_by_id(id, claims.tenant_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "campaign", id: id.to_string() })?;

    let sends = db
        .list_campaign_sends(id, claims.tenant_id, limit, offset)
        .await
        .map_err(AppError::Internal)?;

    let count = sends.len();
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "campaign": campaign,
            "sends":    sends,
            "page":     q.page,
            "limit":    limit,
            "count":    count,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Customer communication history
// ---------------------------------------------------------------------------

/// `GET /v1/customers/:customer_id/sends?page=&limit=`
///
/// Returns all campaign sends addressed to a specific customer across all campaigns.
/// Powers the "Communication History" tab on the Merchant Portal customer detail page.
async fn customer_send_history(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(customer_id): Path<Uuid>,
    Query(q): Query<ListCampaignsQuery>,
) -> impl IntoResponse {
    claims.require_permission(PERM_READ)?;

    let limit  = q.limit.clamp(1, 200) as i64;
    let offset = ((q.page.saturating_sub(1)) * q.limit.clamp(1, 200)) as i64;

    let db   = NotificationDb::new(state.db.clone());
    let rows = db
        .campaign_send_history_for_customer(customer_id, claims.tenant_id, limit, offset)
        .await
        .map_err(AppError::Internal)?;

    let count = rows.len();
    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "customer_id": customer_id,
            "sends":       rows,
            "page":        q.page,
            "limit":       limit,
            "count":       count,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Observability handlers
// ---------------------------------------------------------------------------

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok", "service": "engagement" }))
}

async fn ready(State(state): State<AppState>) -> impl IntoResponse {
    // Light-weight connectivity check against the database pool.
    match sqlx::query("SELECT 1").execute(&state.db).await {
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ready", "database": "ok" })),
        ),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "degraded", "database": e.to_string() })),
        ),
    }
}

async fn metrics() -> &'static str {
    // Production: use `metrics-exporter-prometheus` and return `handle.render()`.
    "# HELP engagement_notifications_total Total notifications dispatched\n\
     # TYPE engagement_notifications_total counter\n\
     engagement_notifications_total 0\n\
     # HELP engagement_notifications_failed_total Total notification failures\n\
     # TYPE engagement_notifications_failed_total counter\n\
     engagement_notifications_failed_total 0\n"
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// Builds the Axum router for the engagement service.
/// Pass the fully-constructed `AppState` during bootstrap.
/// Liveness/readiness/metrics, deliberately kept out of `router()`.
///
/// `router()` is mounted behind `require_auth` in bootstrap, and a probe cannot
/// present a JWT — so a health route in there answers 401 forever, which is
/// what this service had been doing.
/// Takes state because `/ready` is a real check — it runs `SELECT 1` against
/// the pool, which is what makes it a readiness probe rather than a liveness one.
pub fn observability_router(state: AppState) -> Router {
    Router::new()
        .route("/health",  get(health))
        .route("/ready",   get(ready))
        .route("/metrics", get(metrics))
        .with_state(state)
}

pub fn router(state: AppState) -> Router {
    Router::new()
        // ── Notifications ───────────────────────────────────────────
        .route("/v1/notifications/send", post(send_notification))
        .route("/v1/notifications/:id",  get(get_notification))
        .route("/v1/notifications",      get(list_notifications))
        // ── Templates ───────────────────────────────────────────────
        .route("/v1/templates",          post(create_template).get(list_templates))
        .route("/v1/templates/:id",      get(get_template).put(update_template))
        // ── Campaigns (read-only projection) ────────────────────────
        .route("/v1/campaigns",              get(list_campaigns))
        .route("/v1/campaigns/:id",          get(get_campaign))
        .route("/v1/campaigns/:id/sends",    get(list_campaign_sends))
        // ── Customer communication history ──────────────────────────
        .route("/v1/customers/:customer_id/sends", get(customer_send_history))
        // ── Job chat (customer ↔ driver, one thread per shipment) ───
        // No permission gate: being on the job is the gate, and that is
        // answered by order-intake and driver-ops, not by this service.
        .route(
            "/v1/engagement/jobs/:shipment_id/messages",
            get(job_chat::list_messages).post(job_chat::send_message),
        )
        .route("/v1/engagement/jobs/:shipment_id/messages/read", post(job_chat::mark_read))
        .route("/v1/engagement/jobs/:shipment_id/messages/unread", get(job_chat::unread_badge))
        // Masked call: the platform rings the caller, then dials the other
        // side showing its own number. Neither app is given the other line.
        .route("/v1/engagement/jobs/:shipment_id/call", post(job_call::start_call))
        // ── Consent to marketing messages ──
        .route("/v1/engagement/consent/me", get(consent::mine).put(consent::set_mine))
        .route("/v1/engagement/consent", get(consent::look_up))
        .route("/v1/engagement/consent/stop", post(consent::stop))
        // ── The customer's campaign inbox (always the caller's own) ──
        .route("/v1/engagement/inbox", get(inbox::list))
        .route("/v1/engagement/inbox/read-all", post(inbox::mark_all_read))
        .route("/v1/engagement/inbox/:id/read", post(inbox::mark_read))
        .with_state(state)
}

/// Service-to-service routes: no JWT, the shared internal secret instead.
pub fn internal_router(state: AppState) -> Router {
    use logisticos_auth::internal::{protect_with, secret, InternalGuard};

    // It messages customers, so it is refused from the start: report mode does
    // not apply, and with no secret configured nobody gets through.
    let send = protect_with(
        Router::new().route("/v1/internal/notifications/send", post(internal_send::send)),
        InternalGuard::new(secret(), false),
    );
    logisticos_auth::internal::protect(Router::new()
        .route(
            "/v1/internal/campaign-sends/:campaign_id/:customer_id",
            get(internal_campaign_engagement),
        ))
        .merge(send)
        .with_state(state)
}

/// `GET /v1/internal/campaign-sends/:campaign_id/:customer_id`
/// Used by the marketing service's journey executor to evaluate "condition"
/// steps (has this customer opened/clicked a given campaign send?).
async fn internal_campaign_engagement(
    State(state): State<AppState>,
    Path((campaign_id, customer_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    let db = NotificationDb::new(state.db.clone());
    let (opened, clicked) = db
        .campaign_engagement_for_customer(campaign_id, customer_id)
        .await
        .map_err(AppError::Internal)?
        .unwrap_or((false, false));

    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "campaign_id": campaign_id,
            "customer_id": customer_id,
            "opened":      opened,
            "clicked":     clicked,
        })),
    ))
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn no_engagement_permission_is_refused() {
        assert_eq!(scope_for(false, false), None);
    }

    #[test]
    fn staff_read_is_tenant_wide_and_survives_holding_both() {
        assert_eq!(scope_for(true, false), Some(ReadScope::Tenant));
        assert_eq!(scope_for(true, true), Some(ReadScope::Tenant));
    }

    #[test]
    fn read_own_alone_is_self_scoped() {
        assert_eq!(scope_for(false, true), Some(ReadScope::OwnOnly));
    }

    /// The one that matters. The customer app sends `?customer_id=` from device
    /// storage, so a modified client can send anyone's id. Under OwnOnly the
    /// filter must come out as the token's user, whatever was asked for.
    #[test]
    fn a_self_scoped_caller_cannot_read_another_customer() {
        let me = Uuid::from_u128(1);
        let someone_else = Uuid::from_u128(2);
        assert_eq!(
            effective_customer_filter(ReadScope::OwnOnly, Some(someone_else), me),
            Some(me),
        );
    }

    /// Omitting the parameter is the dangerous case: for staff it means
    /// "whole tenant", so it must not mean that for a customer.
    #[test]
    fn a_self_scoped_caller_cannot_reach_the_tenant_wide_branch() {
        let me = Uuid::from_u128(1);
        assert_eq!(effective_customer_filter(ReadScope::OwnOnly, None, me), Some(me));
        // Staff, by contrast, keep the tenant-wide listing.
        assert_eq!(effective_customer_filter(ReadScope::Tenant, None, me), None);
    }

    #[test]
    fn staff_may_still_filter_to_any_customer() {
        let me = Uuid::from_u128(1);
        let target = Uuid::from_u128(2);
        assert_eq!(
            effective_customer_filter(ReadScope::Tenant, Some(target), me),
            Some(target),
        );
    }
}
