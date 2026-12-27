//! The one server price of a customer's parcel or box: what the app shows.
//! Merchant bookings, whole-home and vehicle moves are not priced here.
//! `booking_kind` tells the three things a customer books apart.

use serde::{Deserialize, Serialize};

use super::{ServiceType, ShipmentWeight};
use crate::domain::entities::shipment::{ae_base_fee_for, ae_piece_fee_for};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FreightMode {
    Sea,
    Air,
}

pub const PIECES_NOT_ALLOWED: &str =
    "Per-piece declarations are only valid for Balikbayan and International shipments.";

const BOX_CENTS: i64 = 50_000;
const AIR_CENTS: i64 = 80_000;
const PARCEL_CENTS: i64 = 8_500;
const FRAGILE_CENTS: i64 = 3_000;
const HALF_KILO_CENTS: i64 = 1_000;

/// What a customer booked. A move has no server price and earns no points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookingKind {
    Parcel,
    Box,
    Move,
}

impl BookingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parcel => "parcel",
            Self::Box => "box",
            Self::Move => "move",
        }
    }
}

/// What the booking request shows about itself.
#[derive(Clone, Copy)]
pub struct KindSigns {
    pub home_move: bool,
    /// Read from the prompt box, which only the move screen sends.
    pub intake: bool,
    /// `Some(true)`: a quote bound to a route or priced off a rate card.
    pub move_quote: Option<bool>,
    pub is_box: bool,
    /// The parcel screen always sends a declared value (or, later, the price
    /// it showed); the move screen never does.
    pub parcel_screen: bool,
}

/// A move looks like a parcel to the server (`standard`), so anything not
/// shown to be a box or a parcel is a move.
pub fn booking_kind(s: KindSigns) -> BookingKind {
    if s.home_move || s.intake || s.move_quote == Some(true) {
        BookingKind::Move
    } else if s.is_box {
        BookingKind::Box
    } else if s.parcel_screen || s.move_quote == Some(false) {
        BookingKind::Parcel
    } else {
        BookingKind::Move
    }
}

pub struct PriceInput<'a> {
    pub service: ServiceType,
    /// The typed weight of each declared box; empty when none were declared.
    pub pieces: &'a [u32],
    pub piece_count: Option<u16>,
    pub weight_grams: u32,
    pub from_country: &'a str,
    pub to_country: &'a str,
    pub freight_mode: Option<FreightMode>,
    pub fragile: bool,
    /// The tenant's token says AED: the existing AE tariff applies.
    pub aed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceRow {
    pub label: String,
    pub note: String,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Discounts {
    pub tier_off_cents: i64,
    pub points_off_cents: i64,
    pub points_spent: i64,
}

/// Whose discount, on what. Both ids come from the caller's token.
#[derive(Debug, Clone, Copy)]
pub struct DiscountRequest<'a> {
    pub tenant_id: uuid::Uuid,
    pub account_id: uuid::Uuid,
    pub gross_cents: i64,
    pub currency: &'a str,
    pub redeem_points: bool,
    /// Whether the level discount applies: always on the company's own price,
    /// on a partner's only if that partner accepts it.
    pub member_discount: bool,
}

/// The loyalty ledger. `None` means it could not be asked: no discount.
#[async_trait::async_trait]
pub trait Discounter: Send + Sync {
    async fn price(&self, req: DiscountRequest<'_>) -> Option<Discounts>;
    /// Take the points for this shipment; answers what was really taken.
    async fn spend(&self, req: DiscountRequest<'_>, shipment_id: uuid::Uuid) -> Option<Discounts>;
    /// Give back what a booking that never came to be had spent.
    async fn release(&self, shipment_id: uuid::Uuid);
}

/// Promotions is not configured.
pub struct NoDiscount;

#[async_trait::async_trait]
impl Discounter for NoDiscount {
    async fn price(&self, _: DiscountRequest<'_>) -> Option<Discounts> {
        None
    }
    async fn spend(&self, _: DiscountRequest<'_>, _: uuid::Uuid) -> Option<Discounts> {
        None
    }
    async fn release(&self, _: uuid::Uuid) {}
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Price {
    /// Net: what is charged.
    pub amount_cents: i64,
    pub currency: String,
    pub gross_cents: i64,
    pub rows: Vec<PriceRow>,
    pub tier_discount_cents: i64,
    pub points_discount_cents: i64,
    pub points_spent: i64,
    /// Promotions could not be asked, so a discount may be missing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub discounts_unavailable: bool,
}

impl Price {
    pub fn new(currency: &str, rows: Vec<PriceRow>, off: Discounts) -> Self {
        let gross_cents = rows.iter().map(|r| r.amount_cents).sum::<i64>();
        // Never more off than there is, whatever promotions answered.
        let tier_off = off.tier_off_cents.clamp(0, gross_cents.max(0));
        let points_off = off.points_off_cents.clamp(0, gross_cents.max(0) - tier_off);
        Self {
            amount_cents: gross_cents - tier_off - points_off,
            currency: currency.to_owned(),
            gross_cents,
            rows,
            tier_discount_cents: tier_off,
            points_discount_cents: points_off,
            points_spent: off.points_spent.max(0),
            discounts_unavailable: false,
        }
    }

    /// The price with what the ledger answered; `None` if it could not be asked.
    pub fn discounted(currency: &str, rows: Vec<PriceRow>, off: Option<Discounts>) -> Self {
        Self { discounts_unavailable: off.is_none(), ..Self::new(currency, rows, off.unwrap_or_default()) }
    }
}

/// A box is a balikbayan booking, or an express or international one with
/// declared pieces going to another country (how the app books an air box).
pub fn is_box(service: ServiceType, has_pieces: bool, from_country: &str, to_country: &str) -> bool {
    match service {
        ServiceType::Balikbayan => true,
        ServiceType::Express | ServiceType::International => {
            has_pieces && !from_country.eq_ignore_ascii_case(to_country)
        }
        _ => false,
    }
}

/// A box with no mode named goes by sea only as a balikbayan box.
pub fn freight_mode_of(service: ServiceType, named: Option<FreightMode>) -> FreightMode {
    named.unwrap_or(if service == ServiceType::Balikbayan { FreightMode::Sea } else { FreightMode::Air })
}

/// The boxes a customer may have priced by a partner.
pub fn is_box_to_ph(service: ServiceType, has_pieces: bool, from_country: &str, to_country: &str) -> bool {
    to_country.eq_ignore_ascii_case("PH") && is_box(service, has_pieces, from_country, to_country)
}

/// Started half kilos over `free_grams`.
fn half_kilos_over(grams: u64, free_grams: u64) -> i64 {
    grams.saturating_sub(free_grams).div_ceil(500) as i64
}

fn row(label: &str, note: String, amount_cents: i64) -> PriceRow {
    PriceRow { label: label.to_owned(), note, amount_cents }
}

/// The rows of the price before discounts, and their currency.
pub fn gross_rows(i: &PriceInput) -> Result<(Vec<PriceRow>, &'static str), String> {
    if i.service == ServiceType::HomeMove {
        return Err("A move is priced by its own quote".into());
    }
    if i.service == ServiceType::PackingDelivery {
        return Err("Packing is priced by its box order".into());
    }
    if i.pieces.len() > 999 || i.piece_count.is_some_and(|n| n > 999) {
        return Err("Shipment cannot exceed 999 pieces.".into());
    }
    let declared: u64 = i.pieces.iter().map(|&g| u64::from(g)).sum();
    let total = if i.pieces.is_empty() { u64::from(i.weight_grams) } else { declared };
    if total == 0 {
        return Err("A weight is needed to price this shipment".into());
    }
    // What booking would refuse, refused in the same words.
    let boxed = is_box(i.service, !i.pieces.is_empty(), i.from_country, i.to_country);
    if i.pieces.is_empty() {
        ShipmentWeight::from_grams(i.weight_grams).validate().map_err(str::to_owned)?;
    } else if !boxed && i.service != ServiceType::International {
        return Err(PIECES_NOT_ALLOWED.into());
    }

    if !boxed {
        if i.aed {
            let grams = u32::try_from(total).unwrap_or(u32::MAX);
            let fee = ae_base_fee_for(i.service, grams).amount;
            return Ok((vec![row("Parcel", String::new(), fee)], "AED"));
        }
        return Ok((
            vec![
                row("Parcel", "Up to 1 kg".into(), PARCEL_CENTS),
                row("Extra weight", "Per 0.5 kg over 1 kg".into(), half_kilos_over(total, 1_000) * HALF_KILO_CENTS),
                row("Fragile", String::new(), if i.fragile { FRAGILE_CENTS } else { 0 }),
            ],
            "PHP",
        ));
    }

    // Today's app sends an air box as `express`; it cannot also go by sea.
    if i.service == ServiceType::Express && i.freight_mode == Some(FreightMode::Sea) {
        return Err("An express box travels by air; book sea freight as balikbayan".into());
    }
    let air = freight_mode_of(i.service, i.freight_mode) == FreightMode::Air;
    let weights: Vec<u32> = if i.pieces.is_empty() {
        let count = u32::from(i.piece_count.unwrap_or(1).max(1));
        vec![i.weight_grams / count; count as usize]
    } else {
        i.pieces.to_vec()
    };
    let boxes = weights.len();
    if i.aed {
        let fee = ae_piece_fee_for(&weights).amount;
        return Ok((vec![row("Boxes", format!("{boxes}"), fee)], "AED"));
    }
    let extra: i64 = weights.iter().map(|&g| half_kilos_over(u64::from(g), 25_000) * HALF_KILO_CENTS).sum();
    Ok((
        vec![
            row("Boxes", format!("{boxes}"), boxes as i64 * BOX_CENTS),
            row("Extra weight", "Per 0.5 kg over 25 kg a box".into(), extra),
            row("Air freight", String::new(), if air { AIR_CENTS } else { 0 }),
        ],
        "PHP",
    ))
}

const PRICE_CHANGED: &str = "PRICE_CHANGED: ";

/// The refusal of a booking whose customer was shown less than the price is now.
/// The price travels in the message so the HTTP layer can answer with it.
pub fn price_changed(price: &Price) -> logisticos_errors::AppError {
    let json = serde_json::to_string(price).unwrap_or_default();
    logisticos_errors::AppError::Conflict(format!("{PRICE_CHANGED}{json}"))
}

/// The price inside a [`price_changed`] refusal.
pub fn changed_price(error: &logisticos_errors::AppError) -> Option<serde_json::Value> {
    match error {
        logisticos_errors::AppError::Conflict(m) => {
            serde_json::from_str(m.strip_prefix(PRICE_CHANGED)?).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signs() -> KindSigns {
        KindSigns { home_move: false, intake: false, move_quote: None, is_box: false, parcel_screen: false }
    }

    #[test]
    fn a_move_sign_beats_everything_and_doubt_is_a_move() {
        let marked = KindSigns { is_box: true, parcel_screen: true, ..signs() };
        for s in [
            KindSigns { home_move: true, ..marked },
            KindSigns { intake: true, ..marked },
            KindSigns { move_quote: Some(true), ..marked },
            signs(),
        ] {
            assert_eq!(booking_kind(s), BookingKind::Move);
        }
        assert_eq!(booking_kind(marked), BookingKind::Box);
        assert_eq!(booking_kind(KindSigns { parcel_screen: true, ..signs() }), BookingKind::Parcel);
        assert_eq!(booking_kind(KindSigns { move_quote: Some(false), ..signs() }), BookingKind::Parcel);
    }

    #[test]
    fn discounts_come_off_the_gross() {
        let off = Discounts { tier_off_cents: 500, points_off_cents: 300, points_spent: 30 };
        let p = Price::new("PHP", vec![row("Parcel", String::new(), 8_500)], off);
        assert_eq!((p.gross_cents, p.amount_cents, p.points_spent), (8_500, 7_700, 30));
    }
}
