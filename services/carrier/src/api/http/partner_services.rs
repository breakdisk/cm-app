//! `/v1/carriers/:id/services`: a partner applies for the services it can do.

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    response::Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use super::load_readable_carrier;
use crate::domain::entities::Carrier;
use crate::domain::partner_services::{
    today, Closed, Country, Details, Facts, Move, PartnerService, ProofRule, Service, Status,
};
use crate::infrastructure::compliance_client::PartnerDocument;
use crate::AppState;

const MAX_CITIES: usize = 50;
const MAX_CITY_CHARS: usize = 80;
const MAX_ROUTES_CHARS: usize = 1000;

/// One service as the partner and its company see it.
#[derive(Debug, Serialize)]
pub(super) struct ServiceView {
    service:         Service,
    can_apply:       bool,
    /// About this service alone.
    state:           ViewState,
    paused:          bool,
    details:         Details,
    pending_details: Option<Details>,
    valid_until:     Option<NaiveDate>,
    carried_over:    bool,
    reason:          Option<String>,
    /// 0 when the service is not offered.
    version:         i32,
    /// Why it brings no new work, by the whole rule.
    closed_because:  Option<Closed>,
    /// Empty without a country, or when the documents cannot be read.
    documents:       Vec<DocumentView>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ViewState { NotOffered, Draft, Waiting, Open, SentBack, Paused, Stopped, Expired }

#[derive(Debug, Serialize)]
struct DocumentView {
    code:             String,
    name:             String,
    needs_end_date:   bool,
    state:            DocumentState,
    document_id:      Option<Uuid>,
    expiry_date:      Option<NaiveDate>,
    rejection_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DocumentState { Missing, Waiting, Approved, Rejected, Expired }

impl DocumentState {
    /// Whether it is enough to send the service for approval.
    fn enough_to_send(self) -> bool {
        matches!(self, Self::Waiting | Self::Approved)
    }
}

/// The rule's document as the partner has it: its newest one that was not
/// replaced.
fn document_view(rule: ProofRule, documents: &[PartnerDocument], today: NaiveDate) -> DocumentView {
    let newest = documents.iter()
        .filter(|d| d.code == rule.code && d.status != "superseded")
        .max_by_key(|d| d.submitted_at);
    let state = match newest {
        None => DocumentState::Missing,
        Some(d) if d.status == "rejected" => DocumentState::Rejected,
        Some(d) if d.status == "expired" || d.expiry_date.is_some_and(|last| last < today) => {
            DocumentState::Expired
        }
        Some(d) if d.status == "approved" => DocumentState::Approved,
        Some(_) => DocumentState::Waiting,
    };
    DocumentView {
        code: rule.code,
        name: rule.name,
        needs_end_date: rule.needs_end_date,
        state,
        document_id: newest.map(|d| d.id),
        expiry_date: newest.and_then(|d| d.expiry_date),
        rejection_reason: newest.and_then(|d| d.rejection_reason.clone()),
    }
}

/// The documents `service` needs in `country`, as the partner has them.
async fn document_views(
    state: &AppState,
    service: Service,
    country: Country,
    documents: &[PartnerDocument],
    now: DateTime<Utc>,
) -> Result<Vec<DocumentView>, AppError> {
    let today = today(Some(country), now);
    Ok(state.partner_services.proof_rules(service, country).await?
        .into_iter()
        .map(|rule| document_view(rule, documents, today))
        .collect())
}

/// `documents` is `None` when they cannot be read.
pub(super) async fn service_view(
    state: &AppState,
    facts: &Facts,
    service: Service,
    documents: Option<&[PartnerDocument]>,
) -> Result<ServiceView, AppError> {
    let now = Utc::now();
    let row = facts.services.iter().find(|s| s.service == service);
    let shown = match row {
        None => ViewState::NotOffered,
        Some(s) => match s.status {
            Status::Draft => ViewState::Draft,
            Status::Submitted => ViewState::Waiting,
            Status::SentBack => ViewState::SentBack,
            Status::Stopped => ViewState::Stopped,
            Status::Approved if s.paused => ViewState::Paused,
            Status::Approved if s.valid_until.is_some_and(|last| last < today(s.details.country, now)) => {
                ViewState::Expired
            }
            Status::Approved => ViewState::Open,
        },
    };
    let country = row.and_then(|s| s.pending_details.as_ref().unwrap_or(&s.details).country);
    let documents = match (country, documents) {
        (Some(country), Some(documents)) => document_views(state, service, country, documents, now).await?,
        _ => Vec::new(),
    };
    Ok(ServiceView {
        service,
        can_apply: service.can_apply(),
        state: shown,
        paused: row.is_some_and(|s| s.paused),
        details: row.map(|s| s.details.clone()).unwrap_or_default(),
        pending_details: row.and_then(|s| s.pending_details.clone()),
        valid_until: row.and_then(|s| s.valid_until),
        carried_over: row.is_some_and(|s| s.carried_over),
        reason: row.and_then(|s| s.reason.clone()),
        version: row.map_or(0, |s| s.version),
        closed_because: facts.check(service, now).err(),
        documents,
    })
}

/// The partner record `id`, for a caller who may see it. Another partner's or
/// company's record is not found.
pub(super) async fn partner_record(
    state: &AppState,
    claims: &AuthClaims,
    id: Uuid,
) -> Result<Carrier, AppError> {
    // Whatever else its roles allow, a partner login reaches only its own.
    if claims.pid.is_some_and(|own| own != id) {
        return Err(not_found(id));
    }
    load_readable_carrier(state, claims, id).await
}

/// Only the partner itself applies: the id comes from its token.
async fn own_record(state: &AppState, claims: &AuthClaims, id: Uuid) -> Result<(), AppError> {
    partner_record(state, claims, id).await?;
    // A MicroHub is not found before it is forbidden.
    facts_of(state, claims.tenant_id, id).await?;
    claims.require_permission(permissions::CARRIERS_MANAGE_OWN)?;
    if claims.pid != Some(id) {
        return Err(AppError::Forbidden { resource: permissions::CARRIERS_MANAGE_OWN.to_owned() });
    }
    Ok(())
}

/// What the rule knows about one partner. A MicroHub has none.
async fn facts_of(state: &AppState, tenant: Uuid, id: Uuid) -> Result<Facts, AppError> {
    state.partner_services.facts(tenant, Some(id)).await?.pop().ok_or_else(|| not_found(id))
}

fn not_found(id: Uuid) -> AppError {
    AppError::NotFound { resource: "Carrier", id: id.to_string() }
}

fn service_named(name: &str) -> Result<Service, AppError> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|_| AppError::NotFound { resource: "Service", id: name.to_owned() })
}

fn stale() -> AppError {
    AppError::Conflict("This service was changed somewhere else. Reload the page and try again.".into())
}

pub(super) async fn list_services(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    claims.require_permission(permissions::CARRIERS_READ)?;
    partner_record(&state, &claims, id).await?;
    let facts = facts_of(&state, claims.tenant_id, id).await?;
    let documents = state.partner_documents.list(claims.tenant_id, id).await.ok();

    let mut services = Vec::with_capacity(Service::ALL.len());
    for service in Service::ALL {
        services.push(service_view(&state, &facts, service, documents.as_deref()).await?);
    }
    Ok(Json(json!({ "data": {
        "partner_active": facts.active,
        "enforced": state.enforce_partner_services,
        "documents_available": documents.is_some(),
        "services": services,
    } })))
}

#[derive(Debug, Deserialize)]
pub(super) struct SaveService {
    /// The version the page loaded; 0 when the service was not offered.
    version: i32,
    details: Details,
    submit:  bool,
}

/// Drops blank cities and refuses details that are too long.
fn within_limits(mut details: Details) -> Result<Details, AppError> {
    details.cities.retain(|c| !c.trim().is_empty());
    let refuse = |text: String| Err(AppError::Validation(text));
    if details.cities.len() > MAX_CITIES {
        return refuse(format!("Add at most {MAX_CITIES} cities."));
    }
    if details.cities.iter().any(|c| c.chars().count() > MAX_CITY_CHARS) {
        return refuse(format!("A city name can have at most {MAX_CITY_CHARS} characters."));
    }
    if details.routes.chars().count() > MAX_ROUTES_CHARS {
        return refuse(format!("Routes can have at most {MAX_ROUTES_CHARS} characters."));
    }
    Ok(details)
}

pub(super) async fn save_service(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path((id, name)): Path<(Uuid, String)>,
    body: Result<Json<SaveService>, JsonRejection>,
) -> Result<Json<ServiceView>, AppError> {
    own_record(&state, &claims, id).await?;
    let service = service_named(&name)?;
    let Json(save) = body.map_err(|e| AppError::Validation(e.body_text()))?;
    let details = within_limits(save.details)?;
    let action = if save.submit { "submitted" } else { "saved" };
    make_move(&state, &claims, id, service, save.version, Move::Save { details, submit: save.submit }, action).await
}

#[derive(Debug, Deserialize)]
pub(super) struct Loaded {
    version: i32,
}

fn loaded(body: Result<Json<Loaded>, JsonRejection>) -> Result<i32, AppError> {
    body.map(|Json(b)| b.version).map_err(|e| AppError::Validation(e.body_text()))
}

pub(super) async fn pause_service(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path((id, name)): Path<(Uuid, String)>,
    body: Result<Json<Loaded>, JsonRejection>,
) -> Result<Json<ServiceView>, AppError> {
    own_record(&state, &claims, id).await?;
    let version = loaded(body)?;
    make_move(&state, &claims, id, service_named(&name)?, version, Move::Pause, "paused").await
}

pub(super) async fn resume_service(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path((id, name)): Path<(Uuid, String)>,
    body: Result<Json<Loaded>, JsonRejection>,
) -> Result<Json<ServiceView>, AppError> {
    own_record(&state, &claims, id).await?;
    let version = loaded(body)?;
    make_move(&state, &claims, id, service_named(&name)?, version, Move::Resume, "resumed").await
}

/// Applies a partner's move to the version it loaded. The caller has checked
/// who is asking.
async fn make_move(
    state: &AppState,
    claims: &AuthClaims,
    id: Uuid,
    service: Service,
    version: i32,
    asked: Move,
    action: &str,
) -> Result<Json<ServiceView>, AppError> {
    let tenant = claims.tenant_id;
    let current = facts_of(state, tenant, id).await?
        .services.into_iter()
        .find(|s| s.service == service)
        .unwrap_or_else(|| PartnerService::new(tenant, id, service));
    if current.version != version {
        return Err(stale());
    }
    let sent = match &asked {
        Move::Save { details, submit: true } => details.country,
        _ => None,
    };
    let next = current.apply(asked, claims.user_id, Utc::now()).map_err(AppError::BusinessRule)?;

    // Sending needs every document; a draft needs none.
    let documents = match sent {
        Some(country) => {
            let documents = state.partner_documents.list(tenant, id).await?;
            let missing: Vec<String> = document_views(state, service, country, &documents, Utc::now()).await?
                .into_iter()
                .filter(|d| !d.state.enough_to_send())
                .map(|d| d.name)
                .collect();
            if !missing.is_empty() {
                return Err(AppError::BusinessRule(format!("Upload these documents first: {}.", missing.join(", "))));
            }
            Some(documents)
        }
        None => None,
    };

    if !state.partner_services.save(&next, version, action, claims.user_id).await? {
        return Err(stale());
    }
    let documents = match documents {
        Some(documents) => Some(documents),
        None => state.partner_documents.list(tenant, id).await.ok(),
    };
    let facts = facts_of(state, tenant, id).await?;
    Ok(Json(service_view(state, &facts, service, documents.as_deref()).await?))
}

pub(super) async fn list_service_events(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path((id, name)): Path<(Uuid, String)>,
) -> Result<Json<Value>, AppError> {
    claims.require_permission(permissions::CARRIERS_READ)?;
    partner_record(&state, &claims, id).await?;
    facts_of(&state, claims.tenant_id, id).await?;
    let events = state.partner_services.events(claims.tenant_id, id, service_named(&name)?).await?;
    Ok(Json(json!({ "data": events })))
}
