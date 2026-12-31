//! Parcels handed to neighborhood stores: custody, changed only by a scan.
//! Contract: docs/superpowers/plans/2026-12-22-neighborhood-store-delivery-mvp.md

pub mod consumers;
pub mod http;
mod outbox;
mod reservation;
mod service;
pub(crate) use service::{adjust_load, lock_shipment};

use std::collections::HashSet;

use axum::{http::StatusCode, response::IntoResponse, Json};
use chrono::{DateTime, Utc};
use logisticos_errors::AppError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) use outbox::enqueue_inbound_scan;
pub use outbox::ParcelEvents;
pub use reservation::ReservationClient;
pub use service::StoreParcels;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Status {
    Assigned,
    InTransit,
    Received,
    WithRider,
    Delivered,
    Failed,
    ReturnPending,
    Returned,
    Missing,
    Damaged,
}

impl Status {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::InTransit => "in_transit",
            Self::Received => "received",
            Self::WithRider => "with_rider",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::ReturnPending => "return_pending",
            Self::Returned => "returned",
            Self::Missing => "missing",
            Self::Damaged => "damaged",
        }
    }

    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Delivered | Self::Returned)
    }

    /// The 409 code for a scan that does not fit this state.
    pub const fn conflict_code(self) -> &'static str {
        match self {
            Self::Assigned => "parcel_assigned",
            Self::InTransit => "parcel_in_transit",
            Self::Received => "parcel_received",
            Self::WithRider => "parcel_with_rider",
            Self::Delivered => "parcel_delivered",
            Self::Failed => "parcel_failed",
            Self::ReturnPending => "parcel_return_pending",
            Self::Returned => "parcel_returned",
            Self::Missing => "parcel_missing",
            Self::Damaged => "parcel_damaged",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("No such parcel")]
    NotFound,
    #[error("The parcel is {}", .0.as_str())]
    State(Status),
    #[error("The job is not assigned to this rider")]
    NotAssignedToRider,
    #[error("This client_ref was already used for a different request")]
    ClientRefReused,
    #[error("The parcel is not waiting in this hub")]
    ParcelNotInHub,
    #[error("Dispatch refused the reservation")]
    Refused(String),
    #[error("Dispatch could not be reached: hold this parcel")]
    HoldParcel,
    #[error(transparent)]
    App(#[from] AppError),
    #[error("Database error")]
    Database(#[from] sqlx::Error),
}

impl StoreError {
    pub fn code(&self) -> &str {
        match self {
            Self::NotFound => "NOT_FOUND",
            Self::State(s) => s.conflict_code(),
            Self::NotAssignedToRider => "not_assigned_to_rider",
            Self::ClientRefReused => "client_ref_reused",
            Self::ParcelNotInHub => "parcel_not_in_hub",
            Self::Refused(code) => code,
            Self::HoldParcel => "hold_parcel",
            Self::App(e) => e.error_code(),
            Self::Database(_) => "DATABASE_ERROR",
        }
    }
}

impl IntoResponse for StoreError {
    fn into_response(self) -> axum::response::Response {
        let status = match &self {
            Self::App(_) | Self::Database(_) => {
                let app = match self {
                    Self::App(e) => e,
                    Self::Database(e) => AppError::Database(e),
                    _ => AppError::internal(anyhow::anyhow!("unreachable")),
                };
                return app.into_response();
            }
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::HoldParcel => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::CONFLICT,
        };
        let body = serde_json::json!({ "error": { "code": self.code(), "message": self.to_string() } });
        (status, Json(body)).into_response()
    }
}

/// A store parcel as of one custody event.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Parcel {
    pub id: Uuid,
    pub shipment_id: Uuid,
    pub awb: String,
    pub hub_id: Uuid,
    pub carrier_id: Uuid,
    pub job_id: Uuid,
    pub status: Status,
    pub version: i64,
    pub rider_user_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// All a store sees: nothing about the merchant, contents, value or recipient.
#[derive(Debug, Serialize)]
pub struct StoreView {
    pub id: Uuid,
    pub awb: String,
    pub status: Status,
    pub rider_user_id: Option<Uuid>,
    pub assigned_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct HubView {
    #[serde(flatten)]
    pub parcel: StoreView,
    pub shipment_id: Uuid,
    pub hub_id: Uuid,
    pub carrier_id: Uuid,
    pub store_name: Option<String>,
    pub job_id: Uuid,
    pub version: i64,
}

impl From<Parcel> for StoreView {
    fn from(p: Parcel) -> Self {
        Self {
            id: p.id,
            awb: p.awb,
            status: p.status,
            rider_user_id: p.rider_user_id,
            assigned_at: p.created_at,
            updated_at: p.updated_at,
        }
    }
}

impl HubView {
    pub fn new(p: Parcel, store_name: Option<String>) -> Self {
        Self {
            shipment_id: p.shipment_id,
            hub_id: p.hub_id,
            carrier_id: p.carrier_id,
            job_id: p.job_id,
            version: p.version,
            store_name,
            parcel: p.into(),
        }
    }
}

/// What keeps last-mile routing and store assignment off each other's parcels.
#[async_trait::async_trait]
pub trait StoreHold: Send + Sync {
    async fn held_shipments(&self, tenant_id: Uuid, shipment_ids: &[Uuid]) -> anyhow::Result<HashSet<Uuid>>;

    /// Record that a carrier is being asked for this shipment. `false`, and
    /// nothing recorded, when a store holds it. Commits before returning.
    async fn mark_carrier_routed(&self, tenant_id: Uuid, hub_id: Uuid, shipment_id: Uuid) -> anyhow::Result<bool>;
}
