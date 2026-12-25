//! A box priced at a partner's saved rate. Carrier works the price out; this
//! side asks, checks the answer and never puts another price in its place.

use logisticos_errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::customer_price::{FreightMode, PriceRow};

/// The offer the customer picked, as the app sends it.
#[derive(Debug, Clone, Deserialize)]
pub struct ChosenPartner {
    pub carrier_id: Uuid,
    pub origin_name: String,
    /// The currency the offer was shown in.
    pub currency: String,
}

/// What a booking keeps about its partner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookedPartner {
    pub carrier_id: Uuid,
    pub rate_version: i32,
    pub origin_name: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct BoxSpec {
    pub weight_grams: u32,
    pub length_cm: Option<u32>,
    pub width_cm: Option<u32>,
    pub height_cm: Option<u32>,
}

/// Declared pieces, or the total weight shared over boxes of unknown size.
pub fn boxes_of(declared: Vec<BoxSpec>, piece_count: Option<u16>, weight_grams: u32) -> Vec<BoxSpec> {
    if !declared.is_empty() {
        return declared;
    }
    let count = u32::from(piece_count.unwrap_or(1).max(1));
    let each = BoxSpec { weight_grams: weight_grams / count, length_cm: None, width_cm: None, height_cm: None };
    vec![each; count as usize]
}

#[derive(Debug, Clone, Serialize)]
pub struct OfferFrom {
    pub country_code: String,
    pub city: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfferTo {
    pub country_code: String,
    pub city: Option<String>,
    pub province: Option<String>,
}

/// The body of carrier's `POST /v1/internal/box-offers`.
#[derive(Debug, Clone, Serialize)]
pub struct BoxOfferQuery {
    pub tenant_id: Uuid,
    pub currency: String,
    pub mode: FreightMode,
    pub carrier_id: Option<Uuid>,
    pub origin_name: Option<String>,
    pub from: OfferFrom,
    pub to: OfferTo,
    pub boxes: Vec<BoxSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoxOffer {
    pub carrier_id: Uuid,
    pub carrier_name: String,
    pub origin_name: String,
    pub rate_version: i32,
    pub currency: String,
    pub transit_days: String,
    pub total_cents: i64,
    pub rows: Vec<PriceRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoxOffers {
    pub has_rates: bool,
    pub offers: Vec<BoxOffer>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub enum BoxPricerError {
    /// Carrier refused the request itself.
    Invalid(String),
    Unavailable(String),
}

#[async_trait::async_trait]
pub trait BoxPricer: Send + Sync {
    async fn offers(&self, query: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError>;
}

/// Carrier is not configured.
pub struct NoBoxPricer;

#[async_trait::async_trait]
impl BoxPricer for NoBoxPricer {
    async fn offers(&self, _: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError> {
        Err(BoxPricerError::Unavailable("carrier is not configured".into()))
    }
}

/// An answer is money: it must be for what was asked and add up.
fn answers(offer: &BoxOffer, query: &BoxOfferQuery) -> bool {
    let sum = offer.rows.iter().try_fold(0_i64, |sum, r| sum.checked_add(r.amount_cents));
    query.carrier_id.is_none_or(|id| id == offer.carrier_id)
        && query.origin_name.as_ref().is_none_or(|name| *name == offer.origin_name)
        && offer.currency == query.currency
        && offer.total_cents > 0
        && sum == Some(offer.total_cents)
}

fn unavailable(why: &str) -> AppError {
    tracing::warn!(why, "partner box offers could not be used");
    AppError::ServiceUnavailable("Partner prices are not available right now. Please try again.".into())
}

/// Carrier's answer, checked.
pub async fn ask(pricer: &dyn BoxPricer, query: &BoxOfferQuery) -> AppResult<BoxOffers> {
    let answer = pricer.offers(query).await.map_err(|e| match e {
        BoxPricerError::Invalid(why) => {
            tracing::warn!(why, "carrier refused a box offer request");
            AppError::Validation("Check the box weights, sizes and addresses and try again".into())
        }
        BoxPricerError::Unavailable(why) => unavailable(&why),
    })?;
    if !answer.offers.iter().all(|o| answers(o, query)) {
        return Err(unavailable("the answer does not match the request"));
    }
    Ok(answer)
}

/// The offer of the named partner and origin, cheapest if it has two.
pub async fn chosen_offer(pricer: &dyn BoxPricer, query: &BoxOfferQuery) -> AppResult<BoxOffer> {
    let answer = ask(pricer, query).await?;
    answer
        .offers
        .into_iter()
        .min_by_key(|o| o.total_cents)
        .ok_or_else(|| AppError::Conflict(format!("{PARTNER_GONE}This partner can no longer take this box. Please choose again.")))
}

const PARTNER_GONE: &str = "PARTNER_UNAVAILABLE: ";

/// The message of a partner that no longer offers, for the HTTP layer.
pub fn partner_gone(error: &AppError) -> Option<&str> {
    match error {
        AppError::Conflict(m) => m.strip_prefix(PARTNER_GONE),
        _ => None,
    }
}
