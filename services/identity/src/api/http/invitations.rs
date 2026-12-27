use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, middleware::AuthClaims, rbac::permissions};
use logisticos_auth::require_permission;
use logisticos_errors::AppError;

use crate::{
    api::http::AppState,
    application::commands::CreateInvitationCommand,
    domain::entities::{Invitation, InvitationState, INVITABLE_ROLES, VENDOR_ROLE},
    infrastructure::db::NewAuditEntry,
};

/// An invitation as the company sees it. Never carries the token or its hash.
#[derive(Debug, Serialize)]
pub struct InvitationView {
    id: Uuid,
    email: String,
    role: String,
    first_name: String,
    last_name: String,
    phone: Option<String>,
    store_name: Option<String>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    state: InvitationState,
}

impl From<Invitation> for InvitationView {
    fn from(i: Invitation) -> Self {
        let state = i.state(Utc::now());
        Self {
            id: i.id, email: i.email, role: i.role, first_name: i.first_name, last_name: i.last_name,
            phone: i.phone, store_name: i.store_name, expires_at: i.expires_at,
            created_at: i.created_at, state,
        }
    }
}

/// Vendors are managed with `vendors:manage`, staff with `users:manage`.
fn permission_for(role: &str) -> &'static str {
    if role == VENDOR_ROLE { permissions::VENDORS_MANAGE } else { permissions::USERS_MANAGE }
}

fn audit(state: &AppState, claims: &Claims, action: &'static str, invitation: &Invitation) {
    let audit_log = Arc::clone(&state.audit_log);
    let entry = NewAuditEntry {
        tenant_id:   claims.tenant_id,
        actor_id:    claims.user_id,
        actor_email: claims.email.clone(),
        action:      action.into(),
        resource:    format!("{} {}", invitation.role, invitation.id),
    };
    tokio::spawn(async move {
        if let Err(err) = audit_log.append(&entry).await {
            tracing::warn!(err = %err, "could not write the audit entry");
        }
    });
}

/// `POST /v1/invitations`. The token is answered once, for the link.
pub async fn create(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<CreateInvitationCommand>,
) -> Result<Response, AppError> {
    require_permission!(claims, permission_for(&cmd.role));
    if !INVITABLE_ROLES.contains(&cmd.role.as_str()) {
        // `AppError` has no 400.
        let body = serde_json::json!({ "error": {
            "code": "VALIDATION_ERROR",
            "message": "That role cannot be invited",
        } });
        return Ok((StatusCode::BAD_REQUEST, Json(body)).into_response());
    }
    let (invitation, token) = state.invitation_service.create(claims.tenant_id, claims.user_id, cmd).await?;
    audit(&state, &claims, "invitation.created", &invitation);
    let body = serde_json::json!({ "data": { "invitation": InvitationView::from(invitation), "token": token } });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Staff,
    Vendor,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub kind: Kind,
}

pub async fn list(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let vendor = matches!(q.kind, Kind::Vendor);
    require_permission!(claims, permission_for(if vendor { VENDOR_ROLE } else { "" }));
    let found = state.invitation_service.list(claims.tenant_id, vendor).await?;
    let views: Vec<InvitationView> = found.into_iter().map(Into::into).collect();
    Ok(Json(serde_json::json!({ "data": views })))
}

/// The caller's own company's invitation, if their permission covers its role.
async fn managed(state: &AppState, claims: &Claims, id: Uuid) -> Result<Invitation, AppError> {
    if !claims.has_permission(permissions::VENDORS_MANAGE) {
        require_permission!(claims, permissions::USERS_MANAGE);
    }
    let invitation = state.invitation_service.find(claims.tenant_id, id).await?;
    require_permission!(claims, permission_for(&invitation.role));
    Ok(invitation)
}

pub async fn renew(
    AuthClaims(claims): AuthClaims,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    managed(&state, &claims, id).await?;
    let (invitation, token) = state.invitation_service.renew(claims.tenant_id, id).await?;
    audit(&state, &claims, "invitation.renewed", &invitation);
    Ok(Json(serde_json::json!({ "data": { "invitation": InvitationView::from(invitation), "token": token } })))
}

pub async fn cancel(
    AuthClaims(claims): AuthClaims,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, AppError> {
    let invitation = managed(&state, &claims, id).await?;
    state.invitation_service.cancel(claims.tenant_id, id).await?;
    audit(&state, &claims, "invitation.cancelled", &invitation);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct PreviewRequest {
    pub token: String,
}

/// `POST /v1/internal/invitations/preview`, for the landing app's server.
pub async fn preview_internal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PreviewRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let preview = state.invitation_service.preview(&req.token).await?;
    Ok(Json(serde_json::json!({ "data": preview })))
}

#[derive(Deserialize)]
pub struct ForEmailRequest {
    pub email: String,
}

/// `POST /v1/internal/invitations/for-email`. The caller must have verified
/// the address.
pub async fn for_email_internal(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ForEmailRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let open = state.invitation_service.for_email(&req.email).await?;
    Ok(Json(serde_json::json!({ "data": open })))
}
