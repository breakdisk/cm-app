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

#[derive(Debug, Clone, Serialize)]
pub struct BoxSpec {
    pub weight_grams: u32,
    pub length_cm: Option<u32>,
    pub width_cm: Option<u32>,
    pub height_cm: Option<u32>,
    /// That size of the card, instead of one fitted to the dimensions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_id: Option<String>,
}

/// Declared pieces, or the total weight shared over boxes of unknown size.
pub fn boxes_of(declared: Vec<BoxSpec>, piece_count: Option<u16>, weight_grams: u32) -> Vec<BoxSpec> {
    if !declared.is_empty() {
        return declared;
    }
    let count = u32::from(piece_count.unwrap_or(1).max(1));
    let each = BoxSpec { weight_grams: weight_grams / count, length_cm: None, width_cm: None, height_cm: None, size_id: None };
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
    /// Price with this saved rate version. Needs `carrier_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_version: Option<i32>,
    /// This prices an order that already exists: carrier's checks on taking
    /// new work do not apply to it.
    pub placed_order: bool,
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
    /// The partner accepts level discounts; a carrier that does not say, does not.
    #[serde(default)]
    pub member_discounts: bool,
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
    /// Carrier has no box sizes for this partner: it no longer takes the work.
    Gone,
}

/// The body of carrier's `POST /v1/internal/packing-offers`.
#[derive(Debug, Clone, Serialize)]
pub struct PackingQuery {
    pub tenant_id: Uuid,
    pub currency: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carrier_id: Option<Uuid>,
    pub from: OfferFrom,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackingSize {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub dimensions: serde_json::Value,
    #[serde(default)]
    pub max_weight_kg: f64,
    pub box_cents: i64,
    /// The part of the box price given back at pickup.
    #[serde(default)]
    pub refund_cents: i64,
    pub shipping_from_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackingExtra {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: serde_json::Value,
    pub unit_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackingPartner {
    pub carrier_id: Uuid,
    pub carrier_name: String,
    pub rate_version: i32,
    pub currency: String,
    pub origin_name: String,
    #[serde(default)]
    pub transit_days: String,
    pub taken_off_shipping: bool,
    pub delivery_fee_cents: i64,
    pub sizes: Vec<PackingSize>,
    pub extras: Vec<PackingExtra>,
    /// Set here for the caller; carrier knows nothing of it.
    #[serde(default, skip_deserializing)]
    pub card_available: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackingOffers {
    pub partners: Vec<PackingPartner>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoxSizeInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub dimensions: serde_json::Value,
    #[serde(default)]
    pub max_weight_kg: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoxSizes {
    pub sizes: Vec<BoxSizeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier_name: Option<String>,
}

#[async_trait::async_trait]
pub trait BoxPricer: Send + Sync {
    async fn offers(&self, query: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError>;

    /// An older carrier, or a double, offers no packing: not available.
    async fn packing_offers(&self, _query: &PackingQuery) -> Result<PackingOffers, BoxPricerError> {
        Err(BoxPricerError::Unavailable("packing offers are not available".into()))
    }

    async fn box_sizes(
        &self,
        _tenant_id: Uuid,
        _carrier_id: Uuid,
        _rate_version: Option<i32>,
        _placed_order: bool,
    ) -> Result<BoxSizes, BoxPricerError> {
        Err(BoxPricerError::Unavailable("box sizes are not available".into()))
    }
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
        // A carrier that ignores the pinned version must not price with another.
        && query.rate_version.is_none_or(|v| v == offer.rate_version)
        && offer.currency == query.currency
        && offer.total_cents > 0
        && sum == Some(offer.total_cents)
}

pub fn pricer_error(e: BoxPricerError) -> AppError {
    match e {
        BoxPricerError::Invalid(why) => {
            tracing::warn!(why, "carrier refused a box request");
            AppError::Validation("Check the box weights, sizes and addresses and try again".into())
        }
        BoxPricerError::Unavailable(why) => unavailable(&why),
        BoxPricerError::Gone => {
            partner_is_gone("This partner can no longer supply this order. Please choose again.")
        }
    }
}

fn unavailable(why: &str) -> AppError {
    tracing::warn!(why, "partner box offers could not be used");
    AppError::ServiceUnavailable("Partner prices are not available right now. Please try again.".into())
}

/// Carrier's answer, checked.
pub async fn ask(pricer: &dyn BoxPricer, query: &BoxOfferQuery) -> AppResult<BoxOffers> {
    let answer = pricer.offers(query).await.map_err(pricer_error)?;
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
        .ok_or_else(|| partner_is_gone("This partner can no longer take this box. Please choose again."))
}

pub fn partner_is_gone(message: &str) -> AppError {
    AppError::Conflict(format!("{PARTNER_GONE}{message}"))
}

const PARTNER_GONE: &str = "PARTNER_UNAVAILABLE: ";

/// The message of a partner that no longer offers, for the HTTP layer.
pub fn partner_gone(error: &AppError) -> Option<&str> {
    match error {
        AppError::Conflict(m) => m.strip_prefix(PARTNER_GONE),
        _ => None,
    }
}
