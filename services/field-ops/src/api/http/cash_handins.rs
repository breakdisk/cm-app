//! Cash hand-ins: the courier declares one, ops confirms or rejects it.

use std::sync::Arc;

use axum::{extract::{Path, Query, State}, http::StatusCode, routing::{get, post}, Json, Router};
use logisticos_auth::{middleware::AuthClaims, rbac::permissions};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::entities::HandinStatus;
use crate::infrastructure::db::cash_handin_repo::{
    DecideOutcome, DeclareOutcome, HandinRow, HoldingRow, RecordOutcome,
};
use crate::infrastructure::db::PgCashHandinRepository;

type Repo = State<Arc<PgCashHandinRepository>>;

const MAX_REFERENCE: usize = 200;
const MAX_NOTE: usize = 500;

pub fn routes() -> Router<Arc<PgCashHandinRepository>> {
    Router::new()
        .route("/v1/field-ops/couriers/me/remit", post(declare))
        .route("/v1/field-ops/admin/cash-handins", get(list))
        .route("/v1/field-ops/admin/cash-handins/:id/confirm", post(confirm))
        .route("/v1/field-ops/admin/cash-handins/:id/reject", post(reject))
        .route("/v1/field-ops/admin/couriers/:id/cash-handins", post(record))
}

#[derive(Debug, Deserialize)]
pub struct RemitRequest {
    pub amount_cents: i64,
    /// Deposit slip, reference number, or who took the cash.
    #[serde(default)]
    pub reference: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RemitResponse {
    pub id: Uuid,
    pub status: &'static str,
    /// Unchanged by a declaration: it drops when ops confirms.
    pub cash_still_held_cents: i64,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub handins: Vec<HandinRow>,
    pub holding: Vec<HoldingRow>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ConfirmRequest {
    #[serde(default)]
    pub received_cents: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct RejectRequest {
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Deserialize)]
pub struct RecordRequest {
    pub received_cents: i64,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub idempotency_id: Option<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct DecisionResponse {
    pub id: Uuid,
    pub status: &'static str,
    pub cash_still_held_cents: i64,
}

fn internal(e: anyhow::Error) -> StatusCode {
    tracing::error!(err = %e, "cash hand-in failed");
    StatusCode::INTERNAL_SERVER_ERROR
}

fn require_reconcile(claims: &AuthClaims) -> Result<(), StatusCode> {
    if claims.has_permission(permissions::PAYMENTS_RECONCILE) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

fn check_reference(reference: Option<&str>) -> Result<(), StatusCode> {
    match reference {
        Some(r) if r.chars().count() > MAX_REFERENCE => Err(StatusCode::BAD_REQUEST),
        _ => Ok(()),
    }
}

async fn declare(
    State(repo): Repo,
    claims: AuthClaims,
    Json(req): Json<RemitRequest>,
) -> Result<Json<RemitResponse>, StatusCode> {
    if req.amount_cents <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    check_reference(req.reference.as_deref())?;

    let outcome = repo
        .declare(claims.tenant_id, claims.user_id, req.amount_cents, req.reference.as_deref())
        .await
        .map_err(internal)?;
    match outcome {
        DeclareOutcome::Declared { id, cash_held_cents } => Ok(Json(RemitResponse {
            id,
            status: HandinStatus::Pending.as_str(),
            cash_still_held_cents: cash_held_cents,
        })),
        DeclareOutcome::NotACourier => Err(StatusCode::NOT_FOUND),
        DeclareOutcome::ExceedsCashHeld { cash_held_cents } => {
            tracing::warn!(
                courier_user = %claims.user_id,
                attempted = req.amount_cents,
                cash_held = cash_held_cents,
                "hand-in refused: more than the courier is holding",
            );
            Err(StatusCode::CONFLICT)
        }
        DeclareOutcome::AlreadyPending => Err(StatusCode::CONFLICT),
    }
}

async fn list(
    State(repo): Repo,
    claims: AuthClaims,
    Query(q): Query<ListQuery>,
) -> Result<Json<ListResponse>, StatusCode> {
    require_reconcile(&claims)?;
    let status = match q.status.as_deref() {
        None => HandinStatus::Pending,
        Some(s) => HandinStatus::parse(s).ok_or(StatusCode::BAD_REQUEST)?,
    };
    Ok(Json(ListResponse {
        handins: repo.list(claims.tenant_id, status).await.map_err(internal)?,
        holding: repo.holding(claims.tenant_id).await.map_err(internal)?,
    }))
}

fn decided(id: Uuid, status: HandinStatus, outcome: DecideOutcome)
    -> Result<Json<DecisionResponse>, StatusCode> {
    match outcome {
        DecideOutcome::Decided { cash_still_held_cents } => Ok(Json(DecisionResponse {
            id,
            status: status.as_str(),
            cash_still_held_cents,
        })),
        DecideOutcome::NotFound => Err(StatusCode::NOT_FOUND),
        DecideOutcome::NotPending => Err(StatusCode::CONFLICT),
        DecideOutcome::ExceedsCashHeld { .. } => Err(StatusCode::UNPROCESSABLE_ENTITY),
    }
}

async fn confirm(
    State(repo): Repo,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ConfirmRequest>,
) -> Result<Json<DecisionResponse>, StatusCode> {
    require_reconcile(&claims)?;
    if req.received_cents.is_some_and(|c| c <= 0) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let outcome = repo
        .confirm(claims.tenant_id, id, req.received_cents, claims.user_id)
        .await
        .map_err(internal)?;
    if matches!(outcome, DecideOutcome::Decided { .. }) {
        tracing::info!(handin_id = %id, actor = %claims.user_id, "cash hand-in confirmed");
    }
    decided(id, HandinStatus::Confirmed, outcome)
}

async fn reject(
    State(repo): Repo,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<RejectRequest>,
) -> Result<Json<DecisionResponse>, StatusCode> {
    require_reconcile(&claims)?;
    let note = req.note.trim();
    if note.is_empty() || note.chars().count() > MAX_NOTE {
        return Err(StatusCode::BAD_REQUEST);
    }
    let outcome = repo
        .reject(claims.tenant_id, id, note, claims.user_id)
        .await
        .map_err(internal)?;
    if matches!(outcome, DecideOutcome::Decided { .. }) {
        tracing::info!(handin_id = %id, actor = %claims.user_id, "cash hand-in rejected");
    }
    decided(id, HandinStatus::Rejected, outcome)
}

async fn record(
    State(repo): Repo,
    claims: AuthClaims,
    Path(courier_id): Path<Uuid>,
    Json(req): Json<RecordRequest>,
) -> Result<Json<DecisionResponse>, StatusCode> {
    require_reconcile(&claims)?;
    if req.received_cents <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    check_reference(req.reference.as_deref())?;

    let outcome = repo
        .record(
            claims.tenant_id,
            courier_id,
            req.received_cents,
            req.reference.as_deref(),
            req.idempotency_id,
            claims.user_id,
        )
        .await
        .map_err(internal)?;
    match outcome {
        RecordOutcome::Recorded { id, cash_still_held_cents } => {
            tracing::info!(handin_id = %id, actor = %claims.user_id, "cash hand-in recorded");
            Ok(Json(DecisionResponse {
                id,
                status: HandinStatus::Confirmed.as_str(),
                cash_still_held_cents,
            }))
        }
        RecordOutcome::NotFound => Err(StatusCode::NOT_FOUND),
        RecordOutcome::PendingExists | RecordOutcome::IdConflict => Err(StatusCode::CONFLICT),
        RecordOutcome::ExceedsCashHeld { .. } => Err(StatusCode::UNPROCESSABLE_ENTITY),
    }
}

#[cfg(test)]
mod db_tests;
