//! A partner's Balikbayan box rate card. Field names are the portal's wire
//! names (`apps/partner-portal/src/lib/api/balikbayan-rates.ts`): the `_usd`
//! amounts are in the currency named beside them.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

const MAX_NUMBER: f64 = 10_000_000.0;
const MAX_ROWS: usize = 500;
const MAX_PROVINCE_ROWS: usize = 2_000;
const MAX_TEXT: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxSize {
    pub id:            String,
    pub name:          String,
    pub dimensions:    String,
    pub max_weight_kg: f64,
    pub sort_order:    f64,
}

/// `prices` is keyed by `BoxSize::id`; a size that is not offered has no key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeaCargoRate {
    pub origin:       String,
    pub transit_days: String,
    pub currency:     String,
    pub prices:       HashMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AirCargoZone {
    pub zone_name:                 String,
    pub origins:                   String,
    pub currency:                  String,
    pub rate_per_kg_usd:           f64,
    pub distance_surcharge_per_km: f64,
    pub transit_days:              String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AirCargoFixed {
    pub currency:              String,
    pub awb_fee_usd:           f64,
    pub fuel_surcharge_pct:    f64,
    pub thc_usd:               f64,
    pub customs_clearance_usd: f64,
    pub min_weight_kg:         f64,
    pub volumetric_divisor:    f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhDeliveryZone {
    pub zone_code:    String,
    pub zone_name:    String,
    pub coverage:     String,
    pub prices:       HashMap<String, f64>,
    pub transit_days: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProvinceZoneEntry {
    pub province:  String,
    pub zone_code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum VolumetricGroupName { Manila, Luzon, Visayas, Mindanao, Islands }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VolumetricGroup {
    pub group:            VolumetricGroupName,
    pub currency:         String,
    pub divisor:          f64,
    pub base_rate_usd:    f64,
    pub rate_per_cbm_usd: f64,
    pub min_charge_usd:   f64,
    pub surcharge_pct:    f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleItem {
    pub size_id:  String,
    pub quantity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleScope { Sea, Air, Both }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bundle {
    pub id:          String,
    pub name:        String,
    pub description: String,
    pub items:       Vec<BundleItem>,
    pub currency:    String,
    pub price_usd:   f64,
    pub valid_for:   BundleScope,
    pub notes:       String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddOnCategory { Insurance, Crate, Packing, Surcharge }

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddOnRateType { Fixed, Percent, PerKg, PerDay }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddOn {
    pub id:          String,
    pub name:        String,
    pub category:    AddOnCategory,
    pub currency:    String,
    pub rate:        f64,
    pub rate_type:   AddOnRateType,
    pub min_charge:  f64,
    pub description: String,
}

/// What the partner sells before the boxes are shipped. Prices are in `currency`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Packing {
    pub currency:           String,
    pub box_prices:         HashMap<String, f64>,
    pub delivery_fee:       f64,
    pub taken_off_shipping: bool,
    /// Part of a box's price given back at pickup, by size. Not with
    /// `taken_off_shipping`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub refunds:            HashMap<String, f64>,
}

/// The whole card. Every section is required, so a partial body cannot erase one.
/// `packing` came later: `None` means the partner sells none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxRates {
    pub box_sizes:            Vec<BoxSize>,
    pub sea_cargo:            Vec<SeaCargoRate>,
    pub air_cargo_zones:      Vec<AirCargoZone>,
    pub air_cargo_fixed:      AirCargoFixed,
    pub ph_delivery_zones:    Vec<PhDeliveryZone>,
    pub ph_delivery_currency: String,
    pub province_zone_map:    Vec<ProvinceZoneEntry>,
    pub volumetric_groups:    Vec<VolumetricGroup>,
    pub bundles:              Vec<Bundle>,
    pub addons:               Vec<AddOn>,
    #[serde(default)]
    pub packing:              Option<Packing>,
    /// The partner gives members their level discount on its prices, and pays it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub member_discounts:     bool,
}

impl BoxRates {
    /// The first broken rule, naming the row it is on (rows count from 1).
    pub fn validate(&self) -> Result<(), String> {
        list("box_sizes", self.box_sizes.len(), MAX_ROWS)?;
        list("sea_cargo", self.sea_cargo.len(), MAX_ROWS)?;
        list("air_cargo_zones", self.air_cargo_zones.len(), MAX_ROWS)?;
        list("ph_delivery_zones", self.ph_delivery_zones.len(), MAX_ROWS)?;
        list("province_zone_map", self.province_zone_map.len(), MAX_PROVINCE_ROWS)?;
        list("volumetric_groups", self.volumetric_groups.len(), MAX_ROWS)?;
        list("bundles", self.bundles.len(), MAX_ROWS)?;
        list("addons", self.addons.len(), MAX_ROWS)?;
        if self.box_sizes.is_empty() {
            return Err("box_sizes: add at least one box size".into());
        }
        if self.sea_cargo.is_empty() && self.air_cargo_zones.is_empty() {
            return Err("sea_cargo, air_cargo_zones: add at least one sea or air price row".into());
        }

        let mut sizes = HashSet::new();
        for (i, b) in self.box_sizes.iter().enumerate() {
            let at = row("box_sizes", i);
            key(&mut sizes, &at, "id", &b.id)?;
            text(&at, "name", &b.name)?;
            text(&at, "dimensions", &b.dimensions)?;
            number(&at, "max_weight_kg", b.max_weight_kg)?;
            number(&at, "sort_order", b.sort_order)?;
        }

        let mut origins = HashSet::new();
        for (i, r) in self.sea_cargo.iter().enumerate() {
            let at = row("sea_cargo", i);
            key(&mut origins, &at, "origin", &r.origin)?;
            text(&at, "transit_days", &r.transit_days)?;
            currency(&at, "currency", &r.currency)?;
            for (size, price) in prices(&at, &r.prices, &sizes)? {
                above_zero(&at, &format!("price for `{size}`"), price)?;
            }
        }

        let mut air_names = HashSet::new();
        for (i, z) in self.air_cargo_zones.iter().enumerate() {
            let at = row("air_cargo_zones", i);
            key(&mut air_names, &at, "zone_name", &z.zone_name)?;
            text(&at, "origins", &z.origins)?;
            text(&at, "transit_days", &z.transit_days)?;
            currency(&at, "currency", &z.currency)?;
            above_zero(&at, "rate_per_kg_usd", z.rate_per_kg_usd)?;
            number(&at, "distance_surcharge_per_km", z.distance_surcharge_per_km)?;
        }

        let fixed = &self.air_cargo_fixed;
        let at = "air_cargo_fixed";
        currency(at, "currency", &fixed.currency)?;
        number(at, "awb_fee_usd", fixed.awb_fee_usd)?;
        fraction(at, "fuel_surcharge_pct", fixed.fuel_surcharge_pct)?;
        number(at, "thc_usd", fixed.thc_usd)?;
        number(at, "customs_clearance_usd", fixed.customs_clearance_usd)?;
        number(at, "min_weight_kg", fixed.min_weight_kg)?;
        above_zero(at, "volumetric_divisor", fixed.volumetric_divisor)?;

        currency("ph_delivery_currency", "value", &self.ph_delivery_currency)?;
        let mut zone_codes = HashSet::new();
        for (i, z) in self.ph_delivery_zones.iter().enumerate() {
            let at = row("ph_delivery_zones", i);
            key(&mut zone_codes, &at, "zone_code", &z.zone_code)?;
            text(&at, "zone_name", &z.zone_name)?;
            text(&at, "coverage", &z.coverage)?;
            text(&at, "transit_days", &z.transit_days)?;
            for (size, price) in prices(&at, &z.prices, &sizes)? {
                number(&at, &format!("price for `{size}`"), price)?;
            }
        }

        for (i, p) in self.province_zone_map.iter().enumerate() {
            let at = row("province_zone_map", i);
            text(&at, "province", &p.province)?;
            if !zone_codes.contains(p.zone_code.as_str()) {
                return Err(format!(
                    "{at}: zone_code `{}` is not in ph_delivery_zones",
                    shown(&p.zone_code)
                ));
            }
        }

        for (i, g) in self.volumetric_groups.iter().enumerate() {
            let at = row("volumetric_groups", i);
            currency(&at, "currency", &g.currency)?;
            above_zero(&at, "divisor", g.divisor)?;
            number(&at, "base_rate_usd", g.base_rate_usd)?;
            number(&at, "rate_per_cbm_usd", g.rate_per_cbm_usd)?;
            number(&at, "min_charge_usd", g.min_charge_usd)?;
            fraction(&at, "surcharge_pct", g.surcharge_pct)?;
        }

        let mut bundle_ids = HashSet::new();
        for (i, b) in self.bundles.iter().enumerate() {
            let at = row("bundles", i);
            key(&mut bundle_ids, &at, "id", &b.id)?;
            text(&at, "name", &b.name)?;
            text(&at, "description", &b.description)?;
            text(&at, "notes", &b.notes)?;
            currency(&at, "currency", &b.currency)?;
            number(&at, "price_usd", b.price_usd)?;
            list(&format!("{at}: items"), b.items.len(), MAX_ROWS)?;
            for item in &b.items {
                if !sizes.contains(item.size_id.as_str()) {
                    return Err(format!(
                        "{at}: size_id `{}` is not in box_sizes",
                        shown(&item.size_id)
                    ));
                }
                number(&at, "quantity", item.quantity)?;
            }
        }

        let mut addon_ids = HashSet::new();
        for (i, a) in self.addons.iter().enumerate() {
            let at = row("addons", i);
            key(&mut addon_ids, &at, "id", &a.id)?;
            text(&at, "name", &a.name)?;
            text(&at, "description", &a.description)?;
            currency(&at, "currency", &a.currency)?;
            if a.rate_type == AddOnRateType::Percent {
                fraction(&at, "rate", a.rate)?;
            } else {
                number(&at, "rate", a.rate)?;
            }
            number(&at, "min_charge", a.min_charge)?;
        }

        if let Some(p) = &self.packing {
            currency("packing", "currency", &p.currency)?;
            number("packing", "delivery_fee", p.delivery_fee)?;
            for (size, price) in prices("packing", &p.box_prices, &sizes)? {
                number("packing", &format!("price for `{size}`"), price)?;
            }
            for (size, refund) in prices("packing refunds", &p.refunds, &sizes)? {
                let field = format!("refund for `{}`", shown(size));
                number("packing", &field, refund)?;
                if refund > p.box_prices.get(size).copied().unwrap_or(0.0) {
                    return Err(format!("packing: {field} is more than the box price"));
                }
                if refund > 0.0 && p.taken_off_shipping {
                    return Err(format!("packing: {field} cannot be given when packing is taken off the shipping price"));
                }
            }
        }
        Ok(())
    }
}

fn row(list: &str, index: usize) -> String {
    format!("{list} row {}", index + 1)
}

/// A value quoted back in a message, cut so the message stays short.
fn shown(value: &str) -> String {
    value.chars().take(60).collect()
}

fn list(name: &str, len: usize, max: usize) -> Result<(), String> {
    if len > max {
        return Err(format!("{name}: at most {max} rows"));
    }
    Ok(())
}

fn text(at: &str, field: &str, value: &str) -> Result<(), String> {
    if value.chars().count() > MAX_TEXT {
        return Err(format!("{at}: {field} is longer than {MAX_TEXT} characters"));
    }
    Ok(())
}

/// A name other rows are told apart by: present, short and not repeated.
fn key<'a>(seen: &mut HashSet<&'a str>, at: &str, field: &str, value: &'a str) -> Result<(), String> {
    text(at, field, value)?;
    if value.trim().is_empty() {
        return Err(format!("{at}: {field} is blank"));
    }
    if !seen.insert(value) {
        return Err(format!("{at}: {field} `{}` is already used", shown(value)));
    }
    Ok(())
}

/// The prices of one row in box id order, so the same card reports the same
/// problem every time.
fn prices<'a>(
    at: &str,
    prices: &'a HashMap<String, f64>,
    sizes: &HashSet<&str>,
) -> Result<Vec<(&'a str, f64)>, String> {
    let mut all: Vec<_> = prices.iter().map(|(size, price)| (size.as_str(), *price)).collect();
    all.sort_by(|a, b| a.0.cmp(b.0));
    if let Some((size, _)) = all.iter().find(|(size, _)| !sizes.contains(size)) {
        return Err(format!("{at}: price for `{}`, which is not in box_sizes", shown(size)));
    }
    Ok(all)
}

/// False for NaN and infinity too.
fn number(at: &str, field: &str, value: f64) -> Result<(), String> {
    if !(0.0..=MAX_NUMBER).contains(&value) {
        return Err(format!("{at}: {field} must be a number from 0 to {MAX_NUMBER}"));
    }
    Ok(())
}

fn above_zero(at: &str, field: &str, value: f64) -> Result<(), String> {
    number(at, field, value)?;
    if value <= 0.0 {
        return Err(format!("{at}: {field} must be above 0"));
    }
    Ok(())
}

fn fraction(at: &str, field: &str, value: f64) -> Result<(), String> {
    if !(0.0..=1.0).contains(&value) {
        return Err(format!("{at}: {field} must be a fraction from 0 to 1"));
    }
    Ok(())
}

fn currency(at: &str, field: &str, value: &str) -> Result<(), String> {
    if value.len() != 3 || !value.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(format!("{at}: {field} must be 3 capital letters, such as PHP"));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
