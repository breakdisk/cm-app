//! Loading routes. Hub staff only: a partner's login is refused.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use logisticos_auth::{middleware::AuthClaims, partner::require_unscoped, rbac::permissions};
use logisticos_events::{topics, Event};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{ContainerLoading, LoadError, Loaded, LoadingView, PlanProgress};
use crate::{
    api::http::driver_scope, application::services::TransferEvents, infrastructure::hub_ws::HubBroadcaster,
};

#[derive(Clone)]
pub struct Dock {
    pub loading: Arc<ContainerLoading>,
    /// Screens open on a hub.
    pub screens: HubBroadcaster,
    pub events: Arc<dyn TransferEvents>,
}

type Reply = Result<Json<Value>, LoadError>;

pub fn routes(dock: Dock) -> Router {
    Router::new()
        .route("/v1/containers/:id/loading", get(view_loading))
        .route("/v1/containers/:id/pieces", post(load_piece))
        .route("/v1/containers/:id/unload", post(unload_piece))
        .route("/v1/containers/:id/load-loose-piece", post(load_loose_piece))
        .route("/v1/consolidation/plans/:id/scan", post(scan_plan_piece))
        .with_state(dock)
}

#[derive(Deserialize)]
struct ScanBody {
    awb: String,
}

async fn view_loading(
    State(dock): State<Dock>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<LoadingView>, LoadError> {
    claims.require_permission(permissions::SHIPMENT_READ)?;
    driver_scope::require_office(&claims)?;
    require_unscoped(&claims, "hub operations")?;
    Ok(Json(dock.loading.view(claims.tenant_id, id).await?))
}

async fn load_piece(
    State(dock): State<Dock>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<ScanBody>,
) -> Result<Json<Loaded>, LoadError> {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    require_unscoped(&claims, "hub operations")?;
    dock.load(&claims, id, &body.awb).await.map(Json)
}

async fn unload_piece(
    State(dock): State<Dock>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<ScanBody>,
) -> Reply {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    require_unscoped(&claims, "hub operations")?;
    dock.loading.unload(claims.tenant_id, id, &body.awb).await?;
    Ok(Json(json!({ "container_id": id })))
}

/// `master_awb` is still sent by older callers and not needed: the box label
/// names its shipment.
#[derive(Deserialize)]
struct LoosePieceBody {
    piece_awb: String,
}

async fn load_loose_piece(
    State(dock): State<Dock>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<LoosePieceBody>,
) -> Reply {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    require_unscoped(&claims, "hub operations")?;
    let loaded = dock.load(&claims, id, &body.piece_awb).await?;
    Ok(Json(json!({
        "container_id": id,
        "piece_awb": loaded.piece_awb,
        "master_awb": loaded.master_awb,
    })))
}

/// A scan on the 3D packing plan: the box goes into the plan's container.
/// Finishing the plan does not close the container; staff do that.
async fn scan_plan_piece(
    State(dock): State<Dock>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<ScanBody>,
) -> Reply {
    claims.require_permission(permissions::SHIPMENT_UPDATE)?;
    require_unscoped(&claims, "hub operations")?;
    let container = dock.loading.plan_container(claims.tenant_id, id, &body.awb).await?;
    let loaded = dock.load(&claims, container, &body.awb).await?;
    let plan = loaded.plan.ok_or_else(|| LoadError::NotInPlan(loaded.master_awb.clone()))?;
    Ok(Json(json!({
        "awb": plan.awb,
        "awb_complete": loaded.loaded_pieces >= i64::from(loaded.expected_pieces),
        "loaded_pieces": loaded.loaded_pieces,
        "expected_pieces": loaded.expected_pieces,
        "loaded_count": plan.loaded_count,
        "total_count": plan.total_count,
        "plan_status": if plan.loaded_count >= plan.total_count { "loaded" } else { "confirmed" },
    })))
}

#[derive(Serialize)]
struct PlanLoaded<'a> {
    plan_id: Uuid,
    container_id: Uuid,
    master_awbs: &'a [String],
}

impl Dock {
    async fn load(&self, claims: &AuthClaims, container: Uuid, raw: &str) -> Result<Loaded, LoadError> {
        let loaded = self.loading.load(claims.tenant_id, claims.user_id, container, raw).await?;
        if let Some(plan) = &loaded.plan {
            let complete = loaded.loaded_pieces >= i64::from(loaded.expected_pieces);
            self.tell_plan(claims.tenant_id, container, plan, complete).await;
        }
        Ok(loaded)
    }

    /// Moves the open 3D screens along, and tells order-intake when the plan is
    /// finished. The box is in either way, so a failure here is only logged.
    async fn tell_plan(&self, tenant: Uuid, container: Uuid, plan: &PlanProgress, complete: bool) {
        if complete {
            let news = json!({
                "type": "box_scanned",
                "awb": plan.awb,
                "plan_id": plan.plan_id,
                "hub_id": plan.hub_id,
                "loaded_count": plan.loaded_count,
                "total_count": plan.total_count,
            });
            self.screens.broadcast(plan.hub_id, news.to_string()).await;
        }
        if !plan.just_completed {
            return;
        }
        let news = json!({
            "type": "plan_loaded",
            "plan_id": plan.plan_id,
            "container_id": container,
            "hub_id": plan.hub_id,
        });
        self.screens.broadcast(plan.hub_id, news.to_string()).await;
        self.publish(
            topics::CONSOLIDATION_PLAN_LOADED,
            tenant,
            PlanLoaded { plan_id: plan.plan_id, container_id: container, master_awbs: &plan.awbs },
        )
        .await;
    }

    async fn publish<T: Serialize>(&self, topic: &str, tenant: Uuid, data: T) {
        let event = Event::new("logisticos/hub-ops", topic, tenant, data);
        let sent = match serde_json::to_string(&event) {
            Ok(body) => self.events.publish_raw(topic, &tenant.to_string(), &body).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            tracing::warn!(topic, err = %e, "event not sent");
        }
    }
}
