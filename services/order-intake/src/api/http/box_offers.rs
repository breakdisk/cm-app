//! `POST /v1/shipments/box-offers` — the partners who can carry a customer's
//! boxes, with their prices. Stores nothing.

use axum::{extract::State, response::Json};

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::{price::PriceRequest, AppState};
use crate::domain::value_objects::box_offer::{ask, BoxOffers};
use crate::domain::value_objects::customer_price::is_box;

pub async fn list_box_offers(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<PriceRequest>,
) -> Result<Json<BoxOffers>, AppError> {
    claims.require_permission(permissions::SHIPMENT_CREATE)?;
    let (service, _, currency) = req.usual(&claims)?;
    let has_pieces = req.pieces.as_ref().is_some_and(|p| !p.is_empty());
    if !is_box(service, has_pieces, &req.origin.country_code, &req.destination.country_code) {
        return Err(AppError::Validation("Partner offers are for boxes only".into()));
    }
    let query = req.offer_query(claims.tenant_id, service, currency, None);
    Ok(Json(ask(s.svc.box_pricer.as_ref(), &query).await?))
}
