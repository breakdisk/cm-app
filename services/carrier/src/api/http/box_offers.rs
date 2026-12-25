//! `POST /v1/internal/box-offers`, called by order-intake. No JWT; the shared
//! secret on `internal_router` stands in for one, as for the quote breakdown.

use axum::{extract::State, response::Json};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_errors::AppError;

use crate::domain::box_offer::{answer, Answer, OfferRequest, PartnerCard};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct InternalBoxOffers {
    pub tenant_id: Uuid,
    #[serde(flatten)]
    pub request:   OfferRequest,
}

pub async fn internal_box_offers(
    State(state): State<AppState>,
    Json(req): Json<InternalBoxOffers>,
) -> Result<Json<Answer>, AppError> {
    req.request.validate().map_err(AppError::Validation)?;
    let saved = state.box_rates.latest_for_tenant(req.tenant_id).await?;
    let cards: Vec<PartnerCard<'_>> = saved
        .iter()
        .map(|(carrier_id, name, card)| PartnerCard {
            carrier_id: *carrier_id,
            name,
            version: card.version,
            rates: &card.rates,
        })
        .collect();
    Ok(Json(answer(&cards, &req.request)))
}
