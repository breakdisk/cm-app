//! What order-intake asks about partners' box rates. No JWT; the shared secret
//! on `internal_router` stands in for one, as for the quote breakdown.

use axum::{
    extract::{Path, Query, State},
    response::Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use logisticos_errors::AppError;

use crate::domain::box_offer::{
    answer, packing_offers, size_list, Answer, OfferRequest, PackingOffer, PartnerCard, Sender, SizeInfo,
};
use crate::infrastructure::db::StoredBoxRates;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct InternalBoxOffers {
    pub tenant_id: Uuid,
    #[serde(flatten)]
    pub request:   OfferRequest,
}

#[derive(Debug, Deserialize)]
pub struct InternalPackingOffers {
    pub tenant_id:  Uuid,
    pub currency:   String,
    pub carrier_id: Option<Uuid>,
    pub from:       Sender,
}

#[derive(Debug, Serialize)]
pub struct PackingAnswer {
    pub partners: Vec<PackingOffer>,
}

#[derive(Debug, Deserialize)]
pub struct SizesQuery {
    pub tenant_id:    Uuid,
    pub rate_version: i32,
}

#[derive(Debug, Serialize)]
pub struct SizesAnswer {
    pub sizes: Vec<SizeInfo>,
}

fn cards(saved: &[(Uuid, String, StoredBoxRates)]) -> Vec<PartnerCard<'_>> {
    saved
        .iter()
        .map(|(carrier_id, name, card)| PartnerCard {
            carrier_id: *carrier_id,
            name,
            version: card.version,
            rates: &card.rates,
        })
        .collect()
}

/// `POST /v1/internal/box-offers`
pub async fn internal_box_offers(
    State(state): State<AppState>,
    Json(req): Json<InternalBoxOffers>,
) -> Result<Json<Answer>, AppError> {
    req.request.validate().map_err(AppError::Validation)?;
    let mut saved = state.box_rates.latest_for_tenant(req.tenant_id).await?;
    if let (Some(version), Some(id)) = (req.request.rate_version, req.request.carrier_id) {
        saved.retain(|(carrier_id, ..)| *carrier_id != id);
        if let Some((name, card)) = state.box_rates.active_version(req.tenant_id, id, version).await? {
            saved.push((id, name, card));
        }
    }
    Ok(Json(answer(&cards(&saved), &req.request)))
}

/// `POST /v1/internal/packing-offers`
pub async fn internal_packing_offers(
    State(state): State<AppState>,
    Json(req): Json<InternalPackingOffers>,
) -> Result<Json<PackingAnswer>, AppError> {
    let saved = state.box_rates.latest_for_tenant(req.tenant_id).await?;
    let partners = packing_offers(&cards(&saved), &req.currency, req.carrier_id, &req.from);
    Ok(Json(PackingAnswer { partners }))
}

/// `GET /v1/internal/carriers/:carrier_id/box-sizes`
pub async fn internal_box_sizes(
    State(state): State<AppState>,
    Path(carrier_id): Path<Uuid>,
    Query(query): Query<SizesQuery>,
) -> Result<Json<SizesAnswer>, AppError> {
    let (_, card) = state.box_rates
        .active_version(query.tenant_id, carrier_id, query.rate_version)
        .await?
        .ok_or_else(|| AppError::NotFound { resource: "Box rate card", id: carrier_id.to_string() })?;
    Ok(Json(SizesAnswer { sizes: size_list(&card.rates) }))
}
