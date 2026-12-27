//! `POST /v1/internal/notifications/send`: a message one of our services asks
//! for, such as an automation rule's "Notify customer". The same render,
//! record and dispatch as `POST /v1/notifications/send`; the tenant comes from
//! the body and the template is named as the rule stores it.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use logisticos_errors::AppError;

use super::{parse_channel, refused_without_consent, AppState};
use crate::{
    application::services::notification_service::NotificationService,
    domain::entities::notification::{NotificationPriority, NotificationStatus},
    infrastructure::db::NotificationDb,
};

#[derive(Debug, Deserialize)]
pub(super) struct InternalSendRequest {
    /// The caller's id for this one message. A repeat of it is not sent again.
    id:          Uuid,
    tenant_id:   Uuid,
    customer_id: Uuid,
    channel:     String,
    /// A template's slug, or its row id.
    template_id: String,
    /// Phone number or email address.
    recipient:   String,
    #[serde(default)]
    variables:   Value,
}

/// The names the templates use, where the caller's data calls them something
/// else or leaves them out. Matches what the event consumer fills in.
fn with_defaults(variables: Value) -> Value {
    let mut vars = match variables {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let text = |vars: &Map<String, Value>, key: &str| {
        vars.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_owned)
    };
    if text(&vars, "customer_name").is_none() {
        vars.insert("customer_name".into(), "Customer".into());
    }
    if let (None, Some(reason)) = (text(&vars, "failed_reason"), text(&vars, "reason")) {
        vars.insert("failed_reason".into(), reason.into());
    }
    if let (None, Some(number)) = (text(&vars, "tracking_url"), text(&vars, "tracking_number")) {
        vars.insert("tracking_url".into(), format!("https://track.logisticos.app/{number}").into());
    }
    Value::Object(vars)
}

pub(super) async fn send(
    State(state): State<AppState>,
    Json(req): Json<InternalSendRequest>,
) -> Result<impl IntoResponse, AppError> {
    let db = NotificationDb::new(state.db.clone());
    let channel = parse_channel(&req.channel)?;
    if req.recipient.is_empty() {
        return Err(AppError::Validation("recipient must not be empty".into()));
    }

    let template = match req.template_id.parse::<Uuid>() {
        Ok(id) => db.find_template_by_id(id, req.tenant_id).await,
        Err(_) => db.find_template_by_slug(&req.template_id, channel, req.tenant_id).await,
    }
    .map_err(AppError::Internal)?
    .filter(|t| t.is_active && t.channel == channel)
    .ok_or_else(|| AppError::NotFound { resource: "template", id: req.template_id.clone() })?;

    // Before the claim below, so that a skipped id is not filed.
    if let Some(skipped) = refused_without_consent(&state.db, &template, req.tenant_id, &req.recipient).await? {
        return Ok((StatusCode::OK, Json(skipped)));
    }

    let mut notification = NotificationService::build_from_template(
        &template,
        req.tenant_id,
        req.customer_id,
        req.recipient,
        &with_defaults(req.variables),
        NotificationPriority::Normal,
    )?;
    notification.id = req.id;

    // Claimed before sending, so a concurrent repeat cannot send as well.
    if !db.claim_notification(&notification).await.map_err(AppError::Internal)? {
        return Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "id": req.id, "duplicate": true })),
        ));
    }

    // `dispatch` answers Ok for a failure that could be retried, so the status
    // is what says whether it went.
    let outcome = state.notification_svc.dispatch(&mut notification).await;
    db.update_status(notification.id, notification.status, notification.provider_message_id.clone())
        .await
        .map_err(AppError::Internal)?;
    outcome?;
    if notification.status != NotificationStatus::Sent {
        return Err(AppError::ExternalService {
            service: notification.channel.as_str().into(),
            message: notification.error_message.unwrap_or_default(),
        });
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": notification.id, "status": notification.status })),
    ))
}
