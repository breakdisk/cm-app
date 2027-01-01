//! Loading a container: scan boxes in, take them off, close it, send it off.
//!
//! Both screens (the container's own loading page and the 3D packing plan) load
//! through here, so there is one set of checks.

pub mod gates;
pub mod held;
pub mod http;
pub mod label;
mod service;

use axum::{http::StatusCode, response::IntoResponse, Json};
use logisticos_errors::AppError;
use uuid::Uuid;

pub use service::{ContainerLoading, Departed, Loaded, LoadingView, PlanProgress};

/// Why loading, closing or departing was refused. The message is what hub staff read.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("That is not a CargoMarket label.")]
    NotALabel,
    #[error("This container is closed. Nothing can be added or taken off.")]
    ContainerClosed,
    #[error("{0} has not been received at this hub. Scan it into the hub first.")]
    NotInHub(String),
    #[error("This shipment has {0} boxes. Scan the label on each box.")]
    ScanEachBox(i16),
    #[error("This shipment has only {0} boxes.")]
    NoSuchBox(i16),
    #[error("Could not check how many boxes this shipment has. Try again.")]
    PieceCountUnavailable,
    #[error("Held by a MicroHub: {}", .0.join(", "))]
    WithStore(Vec<String>),
    #[error("{0} has an unpaid invoice.")]
    Unpaid(String),
    #[error("{0} has no completed proof of pickup.")]
    NoPickup(String),
    #[error("{0} is already in this container.")]
    AlreadyLoaded(String),
    #[error("{piece} is in container {}.", &.container.to_string()[..8])]
    LoadedElsewhere { piece: String, container: Uuid },
    #[error("{0} is not in this container.")]
    NotLoaded(String),
    #[error("Seal the pallet before loading it.")]
    PalletNotSealed,
    #[error("Some shipments are missing boxes.")]
    PartLoaded(Vec<String>),
    #[error("Some shipments have not been received at this hub.")]
    NeverReceived(Vec<String>),
    #[error("Some shipments have an unpaid invoice.")]
    SomeUnpaid(Vec<String>),
    #[error("Some shipments have no completed proof of pickup.")]
    SomeWithoutPickup(Vec<String>),
    #[error("Some shipments are held by a MicroHub.")]
    SomeWithStore(Vec<String>),
    #[error("This container is empty.")]
    Empty,
    #[error("This container is already closed.")]
    NotOpen,
    #[error("Close the container first.")]
    NotClosed,
    #[error("Confirm the packing plan before scanning.")]
    PlanNotConfirmed,
    #[error("{0} is not in this packing plan.")]
    NotInPlan(String),
    #[error(transparent)]
    App(#[from] AppError),
}

impl From<sqlx::Error> for LoadError {
    fn from(e: sqlx::Error) -> Self {
        Self::App(AppError::Database(e))
    }
}

impl From<anyhow::Error> for LoadError {
    fn from(e: anyhow::Error) -> Self {
        Self::App(AppError::internal(e))
    }
}

impl LoadError {
    fn refusal(&self) -> (StatusCode, &'static str) {
        match self {
            Self::NotALabel => (StatusCode::UNPROCESSABLE_ENTITY, "not_a_label"),
            Self::ContainerClosed => (StatusCode::CONFLICT, "container_closed"),
            Self::NotInHub(_) | Self::NeverReceived(_) => (StatusCode::CONFLICT, "not_in_hub"),
            Self::ScanEachBox(_) => (StatusCode::CONFLICT, "scan_each_box"),
            Self::NoSuchBox(_) => (StatusCode::UNPROCESSABLE_ENTITY, "no_such_box"),
            Self::PieceCountUnavailable => (StatusCode::SERVICE_UNAVAILABLE, "piece_count_unavailable"),
            Self::WithStore(_) | Self::SomeWithStore(_) => (StatusCode::CONFLICT, "parcel_with_store"),
            Self::Unpaid(_) | Self::SomeUnpaid(_) => (StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"),
            Self::NoPickup(_) | Self::SomeWithoutPickup(_) => (StatusCode::UNPROCESSABLE_ENTITY, "pop_required"),
            Self::AlreadyLoaded(_) => (StatusCode::CONFLICT, "already_loaded"),
            Self::LoadedElsewhere { .. } => (StatusCode::CONFLICT, "loaded_elsewhere"),
            Self::NotLoaded(_) => (StatusCode::NOT_FOUND, "not_loaded"),
            Self::PalletNotSealed => (StatusCode::CONFLICT, "pallet_not_sealed"),
            Self::PartLoaded(_) => (StatusCode::CONFLICT, "part_loaded"),
            Self::Empty => (StatusCode::CONFLICT, "container_empty"),
            Self::NotOpen => (StatusCode::CONFLICT, "not_open"),
            Self::NotClosed => (StatusCode::CONFLICT, "not_closed"),
            Self::PlanNotConfirmed => (StatusCode::CONFLICT, "PLAN_NOT_CONFIRMED"),
            Self::NotInPlan(_) => (StatusCode::UNPROCESSABLE_ENTITY, "AWB_NOT_IN_PLAN"),
            Self::App(e) => (e.status_code(), e.error_code()),
        }
    }

    /// The shipments the refusal is about, for a screen to list.
    fn awbs(&self) -> &[String] {
        match self {
            Self::WithStore(awbs)
            | Self::SomeWithStore(awbs)
            | Self::PartLoaded(awbs)
            | Self::NeverReceived(awbs)
            | Self::SomeUnpaid(awbs)
            | Self::SomeWithoutPickup(awbs) => awbs,
            _ => &[],
        }
    }
}

impl IntoResponse for LoadError {
    fn into_response(self) -> axum::response::Response {
        if let Self::App(e) = self {
            return e.into_response();
        }
        let (status, code) = self.refusal();
        tracing::info!(code, "container loading refused");
        let mut error = serde_json::json!({ "code": code, "message": self.to_string() });
        if !self.awbs().is_empty() {
            error["awbs"] = serde_json::json!(self.awbs());
        }
        (status, Json(serde_json::json!({ "error": error }))).into_response()
    }
}
