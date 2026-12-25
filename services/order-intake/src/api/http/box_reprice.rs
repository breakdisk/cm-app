//! Internal routes pod uses when a box turns out to be another size at the door.

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Json, Response},
};
use uuid::Uuid;

use logisticos_errors::AppError;

use crate::api::http::{refusal_response, AppState};
use crate::application::services::box_order_service::RepriceRequest;

pub async fn box_sizes(State(s): State<AppState>, Path(id): Path<Uuid>) -> Result<Response, AppError> {
    match s.box_orders().reprice_sizes(id).await {
        Ok(sizes) => Ok(Json(sizes).into_response()),
        Err(e) => refusal_response(e),
    }
}

pub async fn box_price(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<RepriceRequest>,
) -> Result<Response, AppError> {
    match s.box_orders().reprice(id, req).await {
        Ok(price) => Ok(Json(price).into_response()),
        Err(e) => refusal_response(e),
    }
}
