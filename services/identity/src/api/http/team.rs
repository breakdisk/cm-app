//! The office staff of the caller's company.

use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, middleware::AuthClaims, rbac::permissions};
use logisticos_auth::require_permission;
use logisticos_errors::AppError;
use logisticos_types::TenantId;

use crate::{
    api::http::AppState,
    domain::{
        entities::{team_role, User, VENDOR_ROLE},
        repositories::{TeamEdit, TeamReach},
    },
    infrastructure::db::NewAuditEntry,
};

#[derive(Debug, Serialize)]
pub struct TeamMember {
    id: Uuid,
    name: String,
    email: String,
    role: &'static str,
    active: bool,
    signed_in: bool,
    last_login_at: Option<DateTime<Utc>>,
    is_me: bool,
}

impl TeamMember {
    fn new(user: User, role: &'static str, signed_in: bool, claims: &Claims) -> Self {
        Self {
            id: user.id.inner(),
            name: user.full_name().trim().to_owned(),
            email: user.email,
            role,
            active: user.is_active,
            signed_in,
            last_login_at: user.last_login_at,
            is_me: user.id.inner() == claims.user_id,
        }
    }
}

pub async fn list(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, permissions::USERS_MANAGE);
    let team = state.tenant_service.team(&TenantId::from_uuid(claims.tenant_id)).await?;
    let team: Vec<TeamMember> = team
        .into_iter()
        .map(|(user, role, signed_in)| TeamMember::new(user, role, signed_in, &claims))
        .collect();
    Ok(Json(serde_json::json!({ "data": team })))
}

#[derive(Deserialize)]
pub struct RoleRequest {
    pub role: String,
}

/// `PUT /v1/team/:id/role`
pub async fn set_role(
    AuthClaims(claims): AuthClaims,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RoleRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, permissions::USERS_MANAGE);
    apply(&state, &claims, id, TeamEdit::Role(req.role), "team.role_changed").await
}

#[derive(Deserialize)]
pub struct ActiveRequest {
    pub active: bool,
}

/// `PUT /v1/team/:id/active`, for team members and for vendors.
pub async fn set_active(
    AuthClaims(claims): AuthClaims,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<ActiveRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !claims.has_permission(permissions::VENDORS_MANAGE) {
        require_permission!(claims, permissions::USERS_MANAGE);
    }
    let action = if req.active { "team.switched_on" } else { "team.switched_off" };
    apply(&state, &claims, id, TeamEdit::Active(req.active), action).await
}

async fn apply(
    state: &AppState,
    claims: &Claims,
    id: Uuid,
    edit: TeamEdit,
    action: &'static str,
) -> Result<Json<serde_json::Value>, AppError> {
    let reach = TeamReach {
        staff: claims.has_permission(permissions::USERS_MANAGE),
        vendors: claims.has_permission(permissions::VENDORS_MANAGE),
    };
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let user = state.tenant_service.edit_team_user(&tenant_id, claims.user_id, id, edit, reach).await?;
    // A vendor has no staff role to show.
    let role = team_role(&user.roles).unwrap_or(VENDOR_ROLE);

    let audit_log = Arc::clone(&state.audit_log);
    let entry = NewAuditEntry {
        tenant_id:   claims.tenant_id,
        actor_id:    claims.user_id,
        actor_email: claims.email.clone(),
        action:      action.into(),
        resource:    format!("{role} {id}"),
    };
    tokio::spawn(async move {
        if let Err(err) = audit_log.append(&entry).await {
            tracing::warn!(err = %err, "could not write the audit entry");
        }
    });

    let signed_in = user.last_login_at.is_some()
        || state
            .tenant_service
            .user_repo_ref()
            .signed_in_ids(&tenant_id)
            .await
            .map_err(AppError::Internal)?
            .contains(&user.id);
    Ok(Json(serde_json::json!({ "data": TeamMember::new(user, role, signed_in, claims) })))
}
