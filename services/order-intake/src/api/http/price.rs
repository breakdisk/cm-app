//! `POST /v1/shipments/price` — what booking this would cost a customer. Stores
//! nothing and needs no payment token.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::AppState;
use crate::domain::value_objects::box_offer::{
    boxes_of, chosen_offer, partner_gone, BoxOfferQuery, BoxSpec, ChosenPartner, OfferFrom, OfferTo,
};
use crate::domain::value_objects::customer_price::{
    freight_mode_of, gross_rows, is_box_to_ph, DiscountRequest, FreightMode, Price, PriceInput, PriceRow,
};
use crate::domain::value_objects::ServiceType;

#[derive(Deserialize)]
pub struct Place {
    pub country_code: String,
    /// Only a partner's price depends on it.
    #[serde(default)]
    pub city: Option<String>,
    #[serde(default)]
    pub province: Option<String>,
}

#[derive(Deserialize)]
pub struct Piece {
    pub weight_grams: u32,
    #[serde(default)]
    pub length_cm: Option<u32>,
    #[serde(default)]
    pub width_cm: Option<u32>,
    #[serde(default)]
    pub height_cm: Option<u32>,
}

#[derive(Deserialize)]
pub struct PriceRequest {
    pub service_type: String,
    #[serde(default)]
    pub weight_grams: u32,
    #[serde(default)]
    pub piece_count: Option<u16>,
    #[serde(default)]
    pub pieces: Option<Vec<Piece>>,
    pub origin: Place,
    pub destination: Place,
    #[serde(default)]
    pub freight_mode: Option<FreightMode>,
    #[serde(default)]
    pub fragile: bool,
    #[serde(default)]
    pub redeem_points: bool,
    #[serde(default)]
    pub partner: Option<ChosenPartner>,
}

impl PriceRequest {
    /// The usual rows and the tenant's billing currency; refuses what booking would.
    pub(super) fn usual(&self, claims: &AuthClaims) -> Result<(ServiceType, Vec<PriceRow>, &'static str), AppError> {
        // The customer's price: a merchant is billed otherwise.
        if !claims.roles.iter().any(|r| r == "customer") {
            return Err(AppError::Forbidden { resource: "customer price".into() });
        }
        let service = ServiceType::parse(&self.service_type).map_err(AppError::Validation)?;
        let pieces: Vec<u32> = self.pieces.iter().flatten().map(|p| p.weight_grams).collect();
        let (rows, currency) = gross_rows(&PriceInput {
            service,
            pieces: &pieces,
            piece_count: self.piece_count,
            weight_grams: self.weight_grams,
            from_country: &self.origin.country_code,
            to_country: &self.destination.country_code,
            freight_mode: self.freight_mode,
            fragile: self.fragile,
            aed: claims.currency.as_deref() == Some("AED"),
        })
        .map_err(AppError::Validation)?;
        Ok((service, rows, currency))
    }

    pub(super) fn offer_query(
        &self,
        tenant_id: uuid::Uuid,
        service: ServiceType,
        currency: &str,
        partner: Option<&ChosenPartner>,
    ) -> BoxOfferQuery {
        let declared = self
            .pieces
            .iter()
            .flatten()
            .map(|p| BoxSpec {
                weight_grams: p.weight_grams,
                length_cm: p.length_cm,
                width_cm: p.width_cm,
                height_cm: p.height_cm,
                size_id: None,
            })
            .collect();
        BoxOfferQuery {
            tenant_id,
            currency: currency.to_owned(),
            mode: freight_mode_of(service, self.freight_mode),
            carrier_id: partner.map(|p| p.carrier_id),
            origin_name: partner.map(|p| p.origin_name.clone()),
            from: OfferFrom { country_code: self.origin.country_code.clone(), city: self.origin.city.clone() },
            to: OfferTo {
                country_code: self.destination.country_code.clone(),
                city: self.destination.city.clone(),
                province: self.destination.province.clone(),
            },
            boxes: boxes_of(declared, self.piece_count, self.weight_grams),
            rate_version: None,
            // A price shown before booking: there is no order yet.
            placed_order: false,
        }
    }
}

pub(super) fn partner_unavailable(error: &AppError) -> Response {
    let message = partner_gone(error).unwrap_or_default();
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({ "error": { "code": "PARTNER_UNAVAILABLE", "message": message } })),
    )
        .into_response()
}

pub async fn get_price(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<PriceRequest>,
) -> Result<Response, AppError> {
    claims.require_permission(permissions::SHIPMENT_CREATE)?;
    let (service, mut rows, currency) = req.usual(&claims)?;
    // The company's own price has it; a partner's offer says for itself.
    let mut member_discount = true;
    if let Some(partner) = &req.partner {
        let has_pieces = req.pieces.as_ref().is_some_and(|p| !p.is_empty());
        if !is_box_to_ph(service, has_pieces, &req.origin.country_code, &req.destination.country_code) {
            return Err(AppError::Validation("A partner can be chosen only for a box to the Philippines".into()));
        }
        let query = req.offer_query(claims.tenant_id, service, currency, Some(partner));
        rows = match chosen_offer(s.svc.box_pricer.as_ref(), &query).await {
            Ok(offer) => {
                member_discount = offer.member_discounts;
                offer.rows
            }
            Err(e) if partner_gone(&e).is_some() => return Ok(partner_unavailable(&e)),
            Err(e) => return Err(e),
        };
    }
    let gross = rows.iter().map(|r| r.amount_cents).sum();
    let off = s
        .svc
        .discounter
        .price(DiscountRequest {
            tenant_id: claims.tenant_id,
            account_id: claims.user_id,
            gross_cents: gross,
            currency,
            redeem_points: req.redeem_points,
            member_discount,
        })
        .await;
    Ok(Json(Price::discounted(currency, rows, off)).into_response())
}
