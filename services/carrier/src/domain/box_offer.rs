//! What a partner's saved rate card charges for a customer's boxes. No I/O.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::box_rates::{AddOnCategory, AddOnRateType, AirCargoZone, BoxRates, BoxSize, PhDeliveryZone};

const MAX_BOXES: usize = 999;
const CM_PER_INCH: f64 = 2.54;
/// Keeps every amount in hundredths well inside `i64`.
const MAX_AMOUNT: f64 = 1e12;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode { Sea, Air }

#[derive(Debug, Clone, Deserialize)]
pub struct Sender {
    pub country_code: String,
    pub city:         Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Receiver {
    pub country_code: String,
    pub city:         Option<String>,
    pub province:     Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BoxSpec {
    pub weight_grams: u32,
    /// The size seen at the door; the box is then not fitted by its dimensions.
    pub size_id:      Option<String>,
    pub length_cm:    Option<f64>,
    pub width_cm:     Option<f64>,
    pub height_cm:    Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OfferRequest {
    pub currency:    String,
    pub mode:        Mode,
    pub carrier_id:  Option<Uuid>,
    /// Price with this saved version of `carrier_id`'s card, not the newest.
    pub rate_version: Option<i32>,
    pub origin_name: Option<String>,
    pub from:        Sender,
    pub to:          Receiver,
    pub boxes:       Vec<BoxSpec>,
}

impl OfferRequest {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_BOXES).contains(&self.boxes.len()) {
            return Err(format!("boxes: send from 1 to {MAX_BOXES} boxes"));
        }
        if self.boxes.iter().any(|b| b.weight_grams == 0) {
            return Err("boxes: every box needs a weight above 0".into());
        }
        if self.rate_version.is_some() && self.carrier_id.is_none() {
            return Err("rate_version: send carrier_id with it".into());
        }
        Ok(())
    }
}

/// Why nothing is offered. Ordered by how far pricing got, so the largest of
/// several is the one worth telling the customer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason { NeedsSize, Route, Currency, Zone, TooBig, Size }

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub label:        String,
    pub note:         String,
    pub amount_cents: i64,
}

/// One way a single card can carry the boxes.
#[derive(Debug, Clone, PartialEq)]
pub struct Priced {
    pub origin_name:  String,
    pub transit_days: String,
    pub total_cents:  i64,
    pub rows:         Vec<Row>,
}

/// One partner's latest saved card.
#[derive(Debug, Clone, Copy)]
pub struct PartnerCard<'a> {
    pub carrier_id: Uuid,
    pub name:       &'a str,
    pub version:    i32,
    pub rates:      &'a BoxRates,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Offer {
    pub carrier_id:   Uuid,
    pub carrier_name: String,
    pub origin_name:  String,
    pub rate_version: i32,
    pub currency:     String,
    pub transit_days: String,
    pub total_cents:  i64,
    pub rows:         Vec<Row>,
    /// Members' level discounts come off this price.
    pub member_discounts: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Answer {
    pub has_rates: bool,
    pub offers:    Vec<Offer>,
    pub reason:    Option<Reason>,
}

/// The offers of every card, cheapest first.
pub fn answer(cards: &[PartnerCard<'_>], request: &OfferRequest) -> Answer {
    let mut offers = Vec::new();
    let mut furthest = None;
    for card in cards.iter().filter(|c| request.carrier_id.is_none_or(|id| id == c.carrier_id)) {
        match price_card(card.rates, request, request.origin_name.as_deref()) {
            Ok(priced) => offers.extend(priced.into_iter().map(|p| Offer {
                carrier_id:   card.carrier_id,
                carrier_name: card.name.to_owned(),
                origin_name:  p.origin_name,
                rate_version: card.version,
                currency:     request.currency.clone(),
                transit_days: p.transit_days,
                total_cents:  p.total_cents,
                rows:         p.rows,
                member_discounts: card.rates.member_discounts,
            })),
            Err(reason) => furthest = furthest.max(Some(reason)),
        }
    }
    offers.sort_by(|a, b| {
        (a.total_cents, &a.carrier_name, &a.origin_name, a.carrier_id)
            .cmp(&(b.total_cents, &b.carrier_name, &b.origin_name, b.carrier_id))
    });
    let has_rates = !cards.is_empty();
    // A chosen partner that is no longer there has no failure of its own.
    let reason = (has_rates && offers.is_empty()).then(|| furthest.unwrap_or(Reason::Route));
    Answer { has_rates, offers, reason }
}

/// Every origin of one card that can carry the boxes, or why none can.
pub fn price_card(
    rates: &BoxRates,
    request: &OfferRequest,
    origin_name: Option<&str>,
) -> Result<Vec<Priced>, Reason> {
    let measured = request
        .boxes
        .iter()
        .map(|b| {
            if b.size_id.is_some() {
                return Ok(None);
            }
            let sides = || sorted_sides([b.length_cm?, b.width_cm?, b.height_cm?]);
            sides().map(Some).ok_or(Reason::NeedsSize)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !request.to.country_code.trim().eq_ignore_ascii_case("PH") {
        return Err(Reason::Route);
    }

    let legs: Vec<Leg<'_>> = match request.mode {
        Mode::Sea => matching(&rates.sea_cargo, |r| origin_parts(&r.origin), &request.from)
            .into_iter()
            .map(|r| Leg {
                origin_name:  &r.origin,
                transit_days: &r.transit_days,
                currency:     &r.currency,
                freight:      Freight::Sea(&r.prices),
            })
            .collect(),
        Mode::Air => {
            let parts = |z: &AirCargoZone| {
                let mut parts = origin_parts(&z.origins);
                parts.extend(origin_parts(&z.zone_name));
                parts
            };
            matching(&rates.air_cargo_zones, parts, &request.from)
                .into_iter()
                .map(|z| Leg {
                    origin_name:  &z.zone_name,
                    transit_days: &z.transit_days,
                    currency:     &z.currency,
                    freight:      Freight::Air(z),
                })
                .collect()
        }
    };

    let sizes = sizes(rates);
    let mut boxes = Vec::with_capacity(measured.len());
    let mut fitting = Vec::with_capacity(measured.len());
    for (b, own) in request.boxes.iter().zip(measured) {
        let kg = f64::from(b.weight_grams) / 1000.0;
        let fits: Vec<usize> = (0..sizes.len())
            .filter(|&i| match (&b.size_id, &own) {
                (Some(id), _) => sizes[i].id == id,
                (None, Some(sides)) => sizes[i].holds(sides, kg),
                (None, None) => false,
            })
            .collect();
        let sides = own.or_else(|| fits.first().and_then(|&i| sizes[i].sides));
        boxes.push((b.weight_grams, sides));
        fitting.push(fits);
    }
    let job = Job { rates, request, boxes, sizes, fitting, zone: delivery_zone(rates, &request.to) };

    let mut priced = Vec::new();
    let mut furthest = None;
    for leg in legs.iter().filter(|l| origin_name.is_none_or(|name| name == l.origin_name)) {
        match job.price(leg) {
            Ok(p) => priced.push(p),
            Err(reason) => furthest = furthest.max(Some(reason)),
        }
    }
    if priced.is_empty() {
        return Err(furthest.unwrap_or(Reason::Route));
    }
    Ok(priced)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SizeInfo {
    pub id:            String,
    pub name:          String,
    pub dimensions:    String,
    pub max_weight_kg: f64,
}

/// A card's sizes in the partner's own order.
pub fn size_list(rates: &BoxRates) -> Vec<SizeInfo> {
    ordered(rates).into_iter().map(SizeInfo::from).collect()
}

fn ordered(rates: &BoxRates) -> Vec<&BoxSize> {
    let mut all: Vec<&BoxSize> = rates.box_sizes.iter().collect();
    all.sort_by(|a, b| a.sort_order.total_cmp(&b.sort_order).then(a.id.cmp(&b.id)));
    all
}

impl From<&BoxSize> for SizeInfo {
    fn from(b: &BoxSize) -> Self {
        Self {
            id:            b.id.clone(),
            name:          b.name.clone(),
            dimensions:    b.dimensions.clone(),
            max_weight_kg: b.max_weight_kg,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PackingSize {
    #[serde(flatten)]
    pub size:                SizeInfo,
    pub box_cents:           i64,
    /// Given back at pickup; 0 = none, always 0 when `taken_off_shipping`.
    pub refund_cents:        i64,
    /// Sea freight plus the cheapest Philippine delivery for this size.
    pub shipping_from_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Extra {
    pub id:          String,
    pub name:        String,
    pub description: String,
    pub unit_cents:  i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PackingOffer {
    pub carrier_id:         Uuid,
    pub carrier_name:       String,
    pub rate_version:       i32,
    pub currency:           String,
    pub origin_name:        String,
    pub transit_days:       String,
    pub taken_off_shipping: bool,
    pub delivery_fee_cents: i64,
    pub sizes:              Vec<PackingSize>,
    pub extras:             Vec<Extra>,
}

/// The partners that sell boxes to this sender and can ship them by sea, one
/// entry per matching origin.
pub fn packing_offers(
    cards: &[PartnerCard<'_>],
    currency: &str,
    carrier_id: Option<Uuid>,
    from: &Sender,
) -> Vec<PackingOffer> {
    let mut offers = Vec::new();
    for card in cards.iter().filter(|c| carrier_id.is_none_or(|id| id == c.carrier_id)) {
        let rates = card.rates;
        let Some(packing) = rates.packing.as_ref().filter(|p| p.currency == currency) else { continue };
        if !rates.ph_delivery_zones.is_empty() && rates.ph_delivery_currency != currency {
            continue;
        }
        let Some(delivery_fee_cents) = cents(packing.delivery_fee) else { continue };
        let extras: Vec<Extra> = rates
            .addons
            .iter()
            .filter(|a| {
                a.category == AddOnCategory::Packing
                    && a.rate_type == AddOnRateType::Fixed
                    && a.currency == currency
            })
            .filter_map(|a| {
                Some(Extra {
                    id:          a.id.clone(),
                    name:        a.name.clone(),
                    description: a.description.clone(),
                    unit_cents:  cents(a.rate).filter(|c| *c > 0)?,
                })
            })
            .collect();
        for leg in matching(&rates.sea_cargo, |r| origin_parts(&r.origin), from) {
            if leg.currency != currency {
                continue;
            }
            let sizes: Vec<PackingSize> = ordered(rates)
                .into_iter()
                .filter_map(|b| {
                    let box_cents = packing.box_prices.get(&b.id).copied().and_then(cents).filter(|c| *c > 0)?;
                    let sea = sea_price(&leg.prices, &b.id)?;
                    let delivery = if rates.ph_delivery_zones.is_empty() {
                        0
                    } else {
                        rates.ph_delivery_zones.iter().filter_map(|z| z.prices.get(&b.id).copied().and_then(cents)).min()?
                    };
                    let refund_cents = match packing.refunds.get(&b.id).filter(|_| !packing.taken_off_shipping) {
                        Some(refund) => cents(*refund)?,
                        None => 0,
                    };
                    let shipping_from_cents = sea.checked_add(delivery)?;
                    Some(PackingSize { size: b.into(), box_cents, refund_cents, shipping_from_cents })
                })
                .collect();
            if sizes.is_empty() {
                continue;
            }
            offers.push(PackingOffer {
                carrier_id:         card.carrier_id,
                carrier_name:       card.name.to_owned(),
                rate_version:       card.version,
                currency:           currency.to_owned(),
                origin_name:        leg.origin.clone(),
                transit_days:       leg.transit_days.clone(),
                taken_off_shipping: packing.taken_off_shipping,
                delivery_fee_cents,
                sizes,
                extras:             extras.clone(),
            });
        }
    }
    offers.sort_by(|a, b| {
        (&a.carrier_name, &a.origin_name, a.carrier_id).cmp(&(&b.carrier_name, &b.origin_name, b.carrier_id))
    });
    offers
}

struct Leg<'a> {
    origin_name:  &'a str,
    transit_days: &'a str,
    currency:     &'a str,
    freight:      Freight<'a>,
}

enum Freight<'a> {
    Sea(&'a HashMap<String, f64>),
    Air(&'a AirCargoZone),
}

/// What is the same for every origin of one card.
struct Job<'a> {
    rates:   &'a BoxRates,
    request: &'a OfferRequest,
    /// Weight in grams and sides, smallest first. A named size lends its own.
    boxes:   Vec<(u32, Option<[f64; 3]>)>,
    sizes:   Vec<Size<'a>>,
    /// For each box, the sizes it fits (or the one it names), smallest first.
    fitting: Vec<Vec<usize>>,
    /// `None` when the card includes delivery.
    zone:    Result<Option<&'a PhDeliveryZone>, Reason>,
}

impl Job<'_> {
    fn price(&self, leg: &Leg<'_>) -> Result<Priced, Reason> {
        let asked = self.request.currency.as_str();
        let fixed = &self.rates.air_cargo_fixed;
        let fee_used = matches!(leg.freight, Freight::Air(_))
            && [fixed.awb_fee_usd, fixed.thc_usd, fixed.customs_clearance_usd].iter().any(|f| *f > 0.0);
        if leg.currency != asked
            || (fee_used && fixed.currency != asked)
            || (!self.rates.ph_delivery_zones.is_empty() && self.rates.ph_delivery_currency != asked)
        {
            return Err(Reason::Currency);
        }
        let zone = self.zone?;
        let unknown = self.request.boxes.iter().zip(&self.fitting).any(|(b, fits)| match b.size_id {
            Some(_) => fits.is_empty(),
            None => self.sizes.iter().all(|s| s.sides.is_none()),
        });
        if unknown {
            return Err(Reason::Size);
        }
        if self.fitting.iter().any(Vec::is_empty) {
            return Err(Reason::TooBig);
        }

        // Boxes per size used, keyed by position in `sizes`.
        let mut used: BTreeMap<usize, i64> = BTreeMap::new();
        for fits in &self.fitting {
            let size = fits
                .iter()
                .copied()
                .find(|&i| {
                    let id = self.sizes[i].id;
                    let freight = match leg.freight {
                        Freight::Sea(prices) => sea_price(prices, id).is_some(),
                        Freight::Air(_) => true,
                    };
                    freight && zone.is_none_or(|z| z.prices.get(id).copied().and_then(cents).is_some())
                })
                .ok_or(Reason::Size)?;
            *used.entry(size).or_default() += 1;
        }
        let mut used: Vec<(&Size<'_>, i64)> = used.into_iter().map(|(i, n)| (&self.sizes[i], n)).collect();
        used.sort_by(|a, b| a.0.sort_order.total_cmp(&b.0.sort_order));

        let mut rows = Vec::new();
        match leg.freight {
            Freight::Sea(prices) => {
                for (size, n) in &used {
                    let amount = sea_price(prices, size.id).and_then(|c| c.checked_mul(*n));
                    rows.push(row("Sea freight", format!("{} × {n}", size.name), amount)?);
                }
            }
            Freight::Air(air) => self.air_rows(air, &mut rows)?,
        }
        if let Some(zone) = zone {
            for (size, n) in &used {
                let amount = zone.prices.get(size.id).copied().and_then(cents).and_then(|c| c.checked_mul(*n));
                rows.push(row("Philippine delivery", zone.zone_name.clone(), amount)?);
            }
        }

        let total_cents = rows
            .iter()
            .try_fold(0_i64, |sum, r| sum.checked_add(r.amount_cents))
            .filter(|total| *total > 0)
            .ok_or(Reason::Size)?;
        Ok(Priced {
            origin_name: leg.origin_name.to_owned(),
            transit_days: leg.transit_days.to_owned(),
            total_cents,
            rows,
        })
    }

    /// The portal calculator's air maths, with each fee once per booking.
    fn air_rows(&self, zone: &AirCargoZone, rows: &mut Vec<Row>) -> Result<(), Reason> {
        let fixed = &self.rates.air_cargo_fixed;
        let rate = cents(zone.rate_per_kg_usd).filter(|r| *r > 0).ok_or(Reason::Size)?;
        if fixed.volumetric_divisor <= 0.0 || !(0.0..=1.0).contains(&fixed.fuel_surcharge_pct) {
            return Err(Reason::Size);
        }
        let actual: f64 = self.boxes.iter().map(|(grams, _)| f64::from(*grams)).sum();
        let volume = self.boxes.iter().map(|(_, s)| s.map(|s| s[0] * s[1] * s[2]));
        let volume: f64 = volume.sum::<Option<f64>>().ok_or(Reason::Size)?;
        // The tolerance keeps float noise from adding a gram.
        let volumetric = (volume / fixed.volumetric_divisor * 1000.0 - 1e-6).ceil();
        let grams = actual.max(volumetric).max((fixed.min_weight_kg * 1000.0).round());
        if !(grams.is_finite() && grams <= MAX_AMOUNT) {
            return Err(Reason::Size);
        }
        let grams = grams as i128;

        let freight = (grams * i128::from(rate) + 500) / 1000;
        let parts_per_million = (fixed.fuel_surcharge_pct * 1_000_000.0).round() as i128;
        let fuel = (freight * parts_per_million + 500_000) / 1_000_000;
        let tenths = (grams + 50) / 100;
        rows.push(row(
            "Air freight",
            format!("{}.{} kg chargeable", tenths / 10, tenths % 10),
            i64::try_from(freight).ok(),
        )?);
        if fuel > 0 {
            let note = format!("{}%", parts_per_million as f64 / 10_000.0);
            rows.push(row("Fuel surcharge", note, i64::try_from(fuel).ok())?);
        }
        for (label, fee) in [
            ("AWB fee", fixed.awb_fee_usd),
            ("Terminal handling", fixed.thc_usd),
            ("Customs clearance", fixed.customs_clearance_usd),
        ] {
            let amount = cents(fee).ok_or(Reason::Size)?;
            if amount > 0 {
                rows.push(row(label, String::new(), Some(amount))?);
            }
        }
        Ok(())
    }
}

fn row(label: &str, note: String, amount: Option<i64>) -> Result<Row, Reason> {
    let amount_cents = amount.ok_or(Reason::Size)?;
    Ok(Row { label: label.to_owned(), note, amount_cents })
}

/// A saved rate in hundredths; `None` for a number that is not a price.
fn cents(amount: f64) -> Option<i64> {
    (0.0..=MAX_AMOUNT).contains(&amount).then(|| (amount * 100.0).round() as i64)
}

/// Freight is never free: a size priced at 0 is not offered.
fn sea_price(prices: &HashMap<String, f64>, size_id: &str) -> Option<i64> {
    prices.get(size_id).copied().and_then(cents).filter(|c| *c > 0)
}

struct Size<'a> {
    id:         &'a str,
    name:       &'a str,
    /// `None` when the text cannot be read: such a size can only be named.
    sides:      Option<[f64; 3]>,
    max_kg:     f64,
    sort_order: f64,
}

impl Size<'_> {
    fn holds(&self, sides: &[f64; 3], kg: f64) -> bool {
        self.sides.is_some_and(|own| sides.iter().zip(&own).all(|(b, s)| b <= s))
            && (self.max_kg <= 0.0 || kg <= self.max_kg)
    }

    fn volume(&self) -> f64 {
        self.sides.map_or(f64::INFINITY, |s| s.iter().product())
    }
}

fn sorted_sides(mut sides: [f64; 3]) -> Option<[f64; 3]> {
    sides.sort_by(f64::total_cmp);
    sides.iter().all(|s| s.is_finite() && *s > 0.0).then_some(sides)
}

/// Every size, smallest first.
fn sizes(rates: &BoxRates) -> Vec<Size<'_>> {
    let mut sizes: Vec<Size<'_>> = rates
        .box_sizes
        .iter()
        .map(|b| Size {
            id:         &b.id,
            name:       &b.name,
            sides:      dimensions_cm(&b.dimensions),
            max_kg:     b.max_weight_kg,
            sort_order: b.sort_order,
        })
        .collect();
    sizes.sort_by(|a, b| {
        a.volume()
            .total_cmp(&b.volume())
            .then(a.sort_order.total_cmp(&b.sort_order))
            .then(a.id.cmp(b.id))
    });
    sizes
}

/// Three sides from text such as `61×46×46 cm` or `24x18x18 in`. The unit is
/// the first one written after a number; without one it is centimetres.
fn dimensions_cm(text: &str) -> Option<[f64; 3]> {
    let mut numbers = Vec::new();
    let mut scale = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut number = String::from(c);
            while let Some(d) = chars.next_if(|d| d.is_ascii_digit() || *d == '.') {
                number.push(d);
            }
            numbers.push(number.trim_end_matches('.').parse::<f64>().ok()?);
        } else if c.is_alphabetic() {
            let mut word = String::from(c);
            while let Some(d) = chars.next_if(|d| d.is_alphabetic()) {
                word.push(d);
            }
            if !numbers.is_empty() {
                scale = scale.or(match word.to_lowercase().as_str() {
                    "cm" => Some(1.0),
                    "in" | "inch" | "inches" => Some(CM_PER_INCH),
                    _ => None,
                });
            }
        } else if matches!(c, '"' | '″' | '”') && !numbers.is_empty() {
            scale = scale.or(Some(CM_PER_INCH));
        }
    }
    let scale = scale.unwrap_or(1.0);
    match numbers[..] {
        [a, b, c, ..] => sorted_sides([a * scale, b * scale, c * scale]),
        _ => None,
    }
}

/// Lower case, no accents, single spaces, punctuation dropped.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let c = match c {
            '\u{300}'..='\u{36f}' => continue,
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ē' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => 'u',
            other => other,
        };
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// A folded place name with `city of x` written as `x city`, so that it stays
/// apart from the province `x`.
fn exact_name(text: &str) -> String {
    let folded = fold(text);
    if let Some(name) = folded.strip_prefix("city of ") {
        format!("{name} city")
    } else if let Some(name) = folded.strip_prefix("province of ") {
        name.to_owned()
    } else {
        folded
    }
}

/// A folded place name without the words `city` and `province`.
fn bare_name(exact: &str) -> String {
    exact.split(' ').filter(|w| !matches!(*w, "city" | "province")).collect::<Vec<_>>().join(" ")
}

/// The delivery zone of the receiver: the city, then the province, each as
/// written before without `city` or `province`. Nothing is guessed: a bare name
/// that stands for two zones matches neither.
fn delivery_zone<'a>(rates: &'a BoxRates, to: &Receiver) -> Result<Option<&'a PhDeliveryZone>, Reason> {
    if rates.ph_delivery_zones.is_empty() {
        return Ok(None);
    }
    let map: Vec<(String, &str)> = rates
        .province_zone_map
        .iter()
        .map(|e| (exact_name(&e.province), e.zone_code.as_str()))
        .collect();
    let find = |place: &str| {
        let exact = exact_name(place);
        if exact.is_empty() {
            return None;
        }
        if let Some((_, code)) = map.iter().find(|(name, _)| *name == exact) {
            return Some(*code);
        }
        let bare = bare_name(&exact);
        let mut codes = map.iter().filter(|(name, _)| !bare.is_empty() && bare_name(name) == bare).map(|(_, c)| *c);
        let first = codes.next()?;
        codes.all(|c| c == first).then_some(first)
    };
    [&to.city, &to.province]
        .into_iter()
        .flatten()
        .find_map(|place| find(place))
        .and_then(|code| rates.ph_delivery_zones.iter().find(|z| z.zone_code == code))
        .map(Some)
        .ok_or(Reason::Zone)
}

/// The names a rate card may use for each country the customer app lists.
const COUNTRY_NAMES: &[(&str, &[&str])] = &[
    ("AE", &["uae", "united arab emirates", "emirates", "dubai", "abu dhabi", "sharjah", "ajman",
             "ras al khaimah", "fujairah", "umm al quwain"]),
    ("AT", &["austria"]),
    ("AU", &["australia"]),
    ("BE", &["belgium"]),
    ("BH", &["bahrain"]),
    ("BR", &["brazil"]),
    ("CA", &["canada"]),
    ("CH", &["switzerland"]),
    ("CN", &["china"]),
    ("DE", &["germany"]),
    ("DK", &["denmark"]),
    ("EG", &["egypt"]),
    ("ES", &["spain"]),
    ("FR", &["france"]),
    ("GB", &["uk", "united kingdom", "great britain", "britain", "england", "scotland", "wales",
             "northern ireland"]),
    ("GR", &["greece"]),
    ("HK", &["hong kong"]),
    ("ID", &["indonesia"]),
    ("IE", &["ireland"]),
    ("IN", &["india"]),
    ("IT", &["italy"]),
    ("JO", &["jordan"]),
    ("JP", &["japan"]),
    ("KR", &["south korea", "korea"]),
    ("KW", &["kuwait"]),
    ("LB", &["lebanon"]),
    ("MX", &["mexico"]),
    ("MY", &["malaysia"]),
    ("NL", &["netherlands", "holland"]),
    ("NO", &["norway"]),
    ("NZ", &["new zealand"]),
    ("OM", &["oman"]),
    ("PH", &["philippines"]),
    ("PK", &["pakistan"]),
    ("PT", &["portugal"]),
    ("QA", &["qatar"]),
    ("SA", &["saudi arabia", "saudi", "ksa"]),
    ("SE", &["sweden"]),
    ("SG", &["singapore"]),
    ("TH", &["thailand"]),
    ("TR", &["turkey", "turkiye"]),
    ("TW", &["taiwan"]),
    ("US", &["usa", "us", "united states", "united states of america"]),
    ("VN", &["vietnam", "viet nam"]),
    ("ZA", &["south africa"]),
];

/// Parts of a country with their own rates, and towns that say a sender is
/// there. Their rows are not for the rest of the country.
const TERRITORIES: &[(&str, &str, &[&str])] = &[
    ("US", "hawaii", &["honolulu", "hilo", "kailua", "kapolei", "pearl city", "waipahu", "kahului", "lihue"]),
    ("US", "alaska", &["anchorage", "fairbanks", "juneau", "kodiak"]),
    ("US", "guam", &["hagatna", "dededo", "tamuning", "tumon", "barrigada", "yigo", "mangilao"]),
    ("US", "saipan", &["garapan"]),
];

/// The places an origin names: text in brackets dropped, then split.
fn origin_parts(text: &str) -> Vec<String> {
    let mut depth = 0_u32;
    let mut plain = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '(' | '[' => depth = depth.saturating_add(1),
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    plain
        .replace(" - ", "/")
        .split(['—', '–', '/', ','])
        .map(fold)
        .filter(|p| !p.is_empty())
        .collect()
}

/// A part is the name itself or starts with it as a whole word.
fn names(parts: &[String], name: &str) -> bool {
    parts.iter().any(|p| p.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(' ')))
}

/// The rows naming the sender's city, else every row naming the country. A row
/// of another country is not taken for sharing the city's name.
fn matching<'a, T>(rows: &'a [T], parts_of: impl Fn(&T) -> Vec<String>, from: &Sender) -> Vec<&'a T> {
    let code = from.country_code.trim().to_ascii_uppercase();
    let mut city = fold(from.city.as_deref().unwrap_or_default());
    if let Some((_, territory, _)) =
        TERRITORIES.iter().find(|(country, _, towns)| *country == code && towns.contains(&city.as_str()))
    {
        city = (*territory).to_owned();
    }
    let mut in_country = Vec::new();
    let mut in_city = Vec::new();
    for row in rows {
        let parts = parts_of(row);
        let (mut own, mut other) = (false, false);
        for (country, aliases) in COUNTRY_NAMES {
            if aliases.iter().any(|a| names(&parts, a)) {
                if *country == code {
                    own = true;
                } else {
                    other = true;
                }
            }
        }
        // Belongs to the country without being for all of it.
        let mut territory = false;
        for (country, name, _) in TERRITORIES {
            if names(&parts, name) {
                if *country == code { territory = true } else { other = true }
            }
        }
        if own {
            in_country.push(row);
        }
        if !city.is_empty() && names(&parts, &city) && (own || territory || !other) {
            in_city.push(row);
        }
    }
    if in_city.is_empty() { in_country } else { in_city }
}

#[cfg(test)]
mod tests;
