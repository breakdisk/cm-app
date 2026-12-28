use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;
use logisticos_auth::claims::Claims;
use logisticos_common::client_ip::client_ip;
use logisticos_errors::AppError;
use crate::{
    api::http::{invitations::InvitationView, AppState},
    application::{
        commands::{
            AddStaffCommand, ApproveCompanyCommand, ChangeStaffCommand, CloseCompanyCommand,
            ExchangePlatformCommand, InviteAdminCommand, PlatformSettingsCommand, ReasonCommand,
            SetPlanCommand,
        },
        services::platform_service::Refusal,
    },
    domain::entities::{Company, HistoryEntry, Invitation, PlatformActor},
};

/// Use only on routes behind `require_platform_auth`. The person is read from
/// the database on every request, so a removal or a new level counts at once.
#[axum::async_trait]
impl FromRequestParts<Arc<AppState>> for PlatformActor {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, AppError> {
        let refused = || AppError::Forbidden { resource: "platform_refused".into() };
        let id = parts.extensions.get::<Claims>().filter(|c| c.platform).ok_or_else(refused)?.user_id;
        let staff = state.platform_auth.find_active(id).await?.ok_or_else(refused)?;
        Ok(Self { id: staff.id, email: staff.email, level: staff.level, ip: client_ip(&parts.headers).map(|ip| ip.to_string()) })
    }
}

/// `GET /v1/platform/me`
pub async fn me(actor: PlatformActor) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "data": { "id": actor.id, "email": actor.email, "level": actor.level }
    }))
}

#[derive(Deserialize)]
pub struct LookupStaff {
    pub email: String,
}

/// `POST /v1/internal/platform/lookup`
pub async fn lookup_internal(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<LookupStaff>,
) -> Result<Json<serde_json::Value>, AppError> {
    let staff = state.platform_auth.is_staff(&cmd.email).await?;
    Ok(Json(serde_json::json!({ "data": { "staff": staff } })))
}

/// `POST /v1/internal/auth/exchange-platform`
pub async fn exchange_internal(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<ExchangePlatformCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    let result = state.platform_auth.exchange(cmd).await?;
    Ok(Json(serde_json::json!({ "data": result })))
}

#[derive(Deserialize)]
pub struct CompanyQuery {
    pub state: Option<String>,
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

fn data(value: impl Serialize) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "data": value }))
}

/// `GET /v1/platform/companies`
pub async fn companies(
    _actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Query(query): Query<CompanyQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let companies = state
        .platform_service
        .companies(query.state.as_deref(), query.q.as_deref(), query.limit, query.offset)
        .await?;
    Ok(data(companies))
}

#[derive(Serialize)]
struct CompanyDetail {
    #[serde(flatten)]
    company: Company,
    admin_invitation: Option<InvitationView>,
    history: Vec<HistoryEntry>,
}

/// `GET /v1/platform/companies/:id`
pub async fn company(
    _actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (company, history) = state.platform_service.company(id).await?;
    let admin_invitation =
        state.platform_service.admin_invitation(&company.summary).await?.map(Into::into);
    Ok(data(CompanyDetail { company, admin_invitation, history }))
}

/// `POST /v1/platform/companies/:id/approve`
pub async fn approve(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<ApproveCompanyCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.approve(&actor, id, cmd).await?))
}

/// `POST /v1/platform/companies/:id/reject`
pub async fn reject(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<ReasonCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.reject(&actor, id, cmd).await?))
}

/// `POST /v1/platform/companies/:id/restrict`
pub async fn restrict(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<ReasonCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.restrict(&actor, id, cmd).await?))
}

/// `POST /v1/platform/companies/:id/close`
pub async fn close(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<CloseCompanyCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.close(&actor, id, cmd).await?))
}

/// `POST /v1/platform/companies/:id/reopen`
pub async fn reopen(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<ReasonCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.reopen(&actor, id, cmd).await?))
}

/// `PUT /v1/platform/companies/:id/plan`
pub async fn set_plan(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<SetPlanCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.set_plan(&actor, id, cmd).await?))
}

/// `AppError` answers every conflict with one code.
fn refused(refusal: Refusal) -> Response {
    let body = serde_json::json!({ "error": { "code": refusal.code, "message": refusal.message } });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

/// The token is answered once, for the link.
fn with_token(answer: Result<(Invitation, String), Refusal>) -> Response {
    match answer {
        Ok((invitation, token)) => {
            let invitation = InvitationView::from(invitation);
            data(serde_json::json!({ "invitation": invitation, "token": token })).into_response()
        }
        Err(refusal) => refused(refusal),
    }
}

/// `POST /v1/platform/companies/:id/admin-invitation`
pub async fn invite_admin(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<InviteAdminCommand>,
) -> Result<Response, AppError> {
    Ok(with_token(state.platform_service.invite_admin(&actor, id, cmd).await?))
}

/// `POST /v1/platform/companies/:id/admin-invitation/renew`
pub async fn renew_admin_invitation(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    Ok(with_token(state.platform_service.renew_admin_invitation(&actor, id).await?))
}

/// `DELETE /v1/platform/companies/:id/admin-invitation`
pub async fn cancel_admin_invitation(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    Ok(match state.platform_service.cancel_admin_invitation(&actor, id).await? {
        Ok(()) => data(serde_json::Value::Null).into_response(),
        Err(refusal) => refused(refusal),
    })
}

/// `GET /v1/platform/staff`
pub async fn staff(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.staff(&actor).await?))
}

/// `POST /v1/platform/staff`
pub async fn add_staff(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<AddStaffCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.add_staff(&actor, cmd).await?))
}

/// `PUT /v1/platform/staff/:id`
pub async fn change_staff(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(cmd): Json<ChangeStaffCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    Ok(data(state.platform_service.change_staff(&actor, id, cmd).await?))
}

/// `GET /v1/platform/settings`
pub async fn settings(
    _actor: PlatformActor,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let on = state.platform_service.review_new_companies().await?;
    Ok(data(serde_json::json!({ "review_new_companies": on })))
}

/// `PUT /v1/platform/settings`
pub async fn set_settings(
    actor: PlatformActor,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<PlatformSettingsCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.platform_service.set_review_new_companies(&actor, cmd.review_new_companies).await?;
    Ok(data(serde_json::json!({ "review_new_companies": cmd.review_new_companies })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::StaffLevel;

    #[test]
    fn only_an_owner_passes_the_owner_check() {
        let actor = |level| PlatformActor {
            id: uuid::Uuid::new_v4(), email: "s@example.test".into(), level, ip: None,
        };
        assert!(actor(StaffLevel::Owner).require_owner().is_ok());
        assert!(matches!(actor(StaffLevel::Reviewer).require_owner(), Err(AppError::Forbidden { .. })));
    }
}
