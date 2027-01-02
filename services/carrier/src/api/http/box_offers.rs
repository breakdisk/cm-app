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
use crate::domain::partner_services::Service;
use crate::infrastructure::db::StoredBoxRates;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct InternalBoxOffers {
    pub tenant_id: Uuid,
    #[serde(flatten)]
    pub request:   OfferRequest,
    /// True for an order already placed, which is priced whatever the service.
    #[serde(default)]
    pub placed_order: bool,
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
    #[serde(default)]
    pub placed_order: bool,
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

/// Leaves out the cards of partners that may not be offered new box orders.
async fn keep_open(
    state: &AppState,
    tenant: Uuid,
    saved: &mut Vec<(Uuid, String, StoredBoxRates)>,
    at: &'static str,
) -> Result<(), AppError> {
    let ids: Vec<Uuid> = saved.iter().map(|(id, ..)| *id).collect();
    let open = state.gate.keep(tenant, Service::BalikbayanBox, &ids, at).await?;
    saved.retain(|(id, ..)| open.contains(id));
    Ok(())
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
    let had_cards = !saved.is_empty();
    let named = req.request.carrier_id;
    let had_named = saved.iter().any(|(id, ..)| Some(*id) == named);
    // A placed order is priced whatever the partner's service says now.
    if !req.placed_order {
        keep_open(&state, req.tenant_id, &mut saved, "box_offers").await?;
    }
    let mut priced = answer(&cards(&saved), &req.request);
    // Closing a partner is not "no partner rates": the customer is asked to
    // choose again, not moved to the company's own price.
    priced.has_rates |= had_cards;
    // Nor is it a route the named partner does not serve.
    if had_named && !saved.iter().any(|(id, ..)| Some(*id) == named) {
        priced.reason = None;
    }
    Ok(Json(priced))
}

/// `POST /v1/internal/packing-offers`
pub async fn internal_packing_offers(
    State(state): State<AppState>,
    Json(req): Json<InternalPackingOffers>,
) -> Result<Json<PackingAnswer>, AppError> {
    let mut saved = state.box_rates.latest_for_tenant(req.tenant_id).await?;
    keep_open(&state, req.tenant_id, &mut saved, "packing_offers").await?;
    let partners = packing_offers(&cards(&saved), &req.currency, req.carrier_id, &req.from);
    Ok(Json(PackingAnswer { partners }))
}

/// `GET /v1/internal/carriers/:carrier_id/box-sizes`
pub async fn internal_box_sizes(
    State(state): State<AppState>,
    Path(carrier_id): Path<Uuid>,
    Query(query): Query<SizesQuery>,
) -> Result<Json<SizesAnswer>, AppError> {
    let missing = || AppError::NotFound { resource: "Box rate card", id: carrier_id.to_string() };
    let (_, card) = state.box_rates
        .active_version(query.tenant_id, carrier_id, query.rate_version)
        .await?
        .ok_or_else(missing)?;
    if !query.placed_order {
        let open = state.gate
            .keep(query.tenant_id, Service::BalikbayanBox, &[carrier_id], "box_sizes")
            .await?;
        if !open.contains(&carrier_id) {
            return Err(missing());
        }
    }
    Ok(Json(SizesAnswer { sizes: size_list(&card.rates) }))
}
