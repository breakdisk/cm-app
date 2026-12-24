//! `POST /v1/shipments/price` — what booking this would cost a customer. Stores
//! nothing and needs no payment token.

use axum::{extract::State, response::Json};
use serde::Deserialize;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::AppState;
use crate::domain::value_objects::customer_price::{gross_rows, DiscountRequest, FreightMode, Price, PriceInput};
use crate::domain::value_objects::ServiceType;

#[derive(Deserialize)]
pub struct Place {
    pub country_code: String,
}

#[derive(Deserialize)]
pub struct Piece {
    pub weight_grams: u32,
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
}

pub async fn get_price(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<PriceRequest>,
) -> Result<Json<Price>, AppError> {
    claims.require_permission(permissions::SHIPMENT_CREATE)?;
    // The customer's price: a merchant is billed otherwise.
    if !claims.roles.iter().any(|r| r == "customer") {
        return Err(AppError::Forbidden { resource: "customer price".into() });
    }
    let pieces: Vec<u32> = req.pieces.iter().flatten().map(|p| p.weight_grams).collect();
    let (rows, currency) = gross_rows(&PriceInput {
        service: ServiceType::parse(&req.service_type).map_err(AppError::Validation)?,
        pieces: &pieces,
        piece_count: req.piece_count,
        weight_grams: req.weight_grams,
        from_country: &req.origin.country_code,
        to_country: &req.destination.country_code,
        freight_mode: req.freight_mode,
        fragile: req.fragile,
        aed: claims.currency.as_deref() == Some("AED"),
    })
    .map_err(AppError::Validation)?;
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
        })
        .await;
    Ok(Json(Price::discounted(currency, rows, off)))
}
