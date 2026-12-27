use axum::{extract::{FromRequestParts, State}, http::request::Parts, Json};
use serde::Deserialize;
use std::sync::Arc;
use logisticos_auth::claims::Claims;
use logisticos_common::client_ip::client_ip;
use logisticos_errors::AppError;
use crate::{
    api::http::AppState,
    application::commands::ExchangePlatformCommand,
    domain::entities::PlatformActor,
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
