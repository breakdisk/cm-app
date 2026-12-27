use serde_json::{json, Value};

use super::*;

/// A small card with every section, in the shape the portal sends.
pub(crate) fn card_json() -> Value {
    json!({
        "box_sizes": [
            { "id": "xl", "name": "XL", "dimensions": "61×46×46 cm", "max_weight_kg": 25, "sort_order": 0 },
            { "id": "jumbo", "name": "Jumbo", "dimensions": "61×61×61 cm", "max_weight_kg": 30, "sort_order": 1 }
        ],
        "sea_cargo": [
            { "origin": "USA West Coast (CA, WA, OR)", "currency": "USD", "transit_days": "30–45",
              "prices": { "xl": 120, "jumbo": 150.55 } },
            { "origin": "Hawaii", "currency": "USD", "transit_days": "25–35", "prices": { "xl": 110 } }
        ],
        "air_cargo_zones": [
            { "zone_name": "Zone 1", "currency": "USD", "origins": "Hong Kong, Japan", "rate_per_kg_usd": 5.5,
              "distance_surcharge_per_km": 0.018, "transit_days": "2–5" }
        ],
        "air_cargo_fixed": { "currency": "USD", "awb_fee_usd": 25, "fuel_surcharge_pct": 0.18, "thc_usd": 15,
            "customs_clearance_usd": 20, "min_weight_kg": 5, "volumetric_divisor": 5000 },
        "ph_delivery_zones": [
            { "zone_code": "Zone 1A", "zone_name": "Metro Manila", "coverage": "All NCR", "transit_days": "1–2 days",
              "prices": { "xl": 850, "jumbo": 1000 } }
        ],
        "ph_delivery_currency": "PHP",
        "province_zone_map": [ { "province": "Makati", "zone_code": "Zone 1A" } ],
        "volumetric_groups": [
            { "group": "Manila", "currency": "USD", "divisor": 5000, "base_rate_usd": 12,
              "rate_per_cbm_usd": 85, "min_charge_usd": 12, "surcharge_pct": 0 }
        ],
        "bundles": [
            { "id": "starter", "name": "Starter", "description": "d", "items": [ { "size_id": "jumbo", "quantity": 1 } ],
              "currency": "USD", "price_usd": 195, "valid_for": "sea", "notes": "" }
        ],
        "addons": [
            { "id": "ins", "name": "Insurance", "category": "insurance", "currency": "USD", "rate": 0.015,
              "rate_type": "percent", "min_charge": 15, "description": "d" },
            { "id": "crate", "name": "Crate", "category": "crate", "currency": "USD", "rate": 55,
              "rate_type": "fixed", "min_charge": 55, "description": "d" }
        ]
    })
}

pub(crate) fn card() -> BoxRates {
    serde_json::from_value(card_json()).expect("card")
}

#[track_caller]
fn refused(change: impl FnOnce(&mut BoxRates), expected: &[&str]) {
    let mut rates = card();
    change(&mut rates);
    let message = rates.validate().expect_err("should be refused");
    for part in expected {
        assert!(message.contains(part), "`{message}` does not name `{part}`");
    }
}

#[test]
fn the_portal_shape_is_accepted() {
    assert_eq!(card().validate(), Ok(()));
}

#[test]
fn the_limits_themselves_are_accepted() {
    let mut r = card();
    r.air_cargo_fixed.thc_usd = 0.0;
    r.air_cargo_fixed.awb_fee_usd = 10_000_000.0;
    r.air_cargo_fixed.fuel_surcharge_pct = 1.0;
    r.sea_cargo[0].prices.clear();
    r.sea_cargo[0].origin = "é".repeat(500);
    r.air_cargo_zones.clear();
    // A fixed add-on's rate is money, not a fraction.
    r.addons[1].rate = 55.0;
    assert_eq!(r.validate(), Ok(()));
}

#[test]
fn numbers_outside_the_range_are_refused() {
    refused(|r| r.box_sizes[1].max_weight_kg = f64::NAN, &["box_sizes row 2", "max_weight_kg"]);
    refused(|r| r.box_sizes[0].sort_order = -1.0, &["box_sizes row 1", "sort_order"]);
    refused(|r| r.sea_cargo[1].prices.insert("xl".into(), f64::INFINITY).map_or((), drop), &["sea_cargo row 2", "xl"]);
    refused(|r| r.ph_delivery_zones[0].prices.insert("xl".into(), -5.0).map_or((), drop), &["ph_delivery_zones row 1", "xl"]);
    refused(|r| r.air_cargo_zones[0].distance_surcharge_per_km = 10_000_001.0, &["air_cargo_zones row 1", "distance_surcharge_per_km"]);
    refused(|r| r.air_cargo_fixed.awb_fee_usd = -0.01, &["air_cargo_fixed", "awb_fee_usd"]);
    refused(|r| r.air_cargo_fixed.thc_usd = f64::NAN, &["air_cargo_fixed", "thc_usd"]);
    refused(|r| r.air_cargo_fixed.customs_clearance_usd = -1.0, &["air_cargo_fixed", "customs_clearance_usd"]);
    refused(|r| r.air_cargo_fixed.min_weight_kg = -1.0, &["air_cargo_fixed", "min_weight_kg"]);
    refused(|r| r.volumetric_groups[0].base_rate_usd = -1.0, &["volumetric_groups row 1", "base_rate_usd"]);
    refused(|r| r.volumetric_groups[0].rate_per_cbm_usd = -1.0, &["volumetric_groups row 1", "rate_per_cbm_usd"]);
    refused(|r| r.volumetric_groups[0].min_charge_usd = -1.0, &["volumetric_groups row 1", "min_charge_usd"]);
    refused(|r| r.bundles[0].price_usd = -1.0, &["bundles row 1", "price_usd"]);
    refused(|r| r.bundles[0].items[0].quantity = -1.0, &["bundles row 1", "quantity"]);
    refused(|r| r.addons[1].rate = -1.0, &["addons row 2", "rate"]);
    refused(|r| r.addons[1].min_charge = -1.0, &["addons row 2", "min_charge"]);
}

#[test]
fn a_sea_price_and_an_air_rate_must_be_above_zero() {
    refused(|r| r.sea_cargo[1].prices.insert("xl".into(), 0.0).map_or((), drop), &["sea_cargo row 2", "xl"]);
    refused(|r| r.air_cargo_zones[0].rate_per_kg_usd = 0.0, &["air_cargo_zones row 1", "rate_per_kg_usd"]);
}

#[test]
fn fractions_are_between_zero_and_one() {
    refused(|r| r.air_cargo_fixed.fuel_surcharge_pct = 18.0, &["air_cargo_fixed", "fuel_surcharge_pct"]);
    refused(|r| r.volumetric_groups[0].surcharge_pct = 1.5, &["volumetric_groups row 1", "surcharge_pct"]);
    refused(|r| r.addons[0].rate = 1.5, &["addons row 1", "rate"]);
}

#[test]
fn a_currency_is_three_capital_letters() {
    refused(|r| r.sea_cargo[1].currency = "usd".into(), &["sea_cargo row 2", "currency"]);
    refused(|r| r.air_cargo_zones[0].currency = "US".into(), &["air_cargo_zones row 1", "currency"]);
    refused(|r| r.air_cargo_fixed.currency = String::new(), &["air_cargo_fixed", "currency"]);
    refused(|r| r.ph_delivery_currency = "PESO".into(), &["ph_delivery_currency"]);
    refused(|r| r.volumetric_groups[0].currency = "U$D".into(), &["volumetric_groups row 1", "currency"]);
    refused(|r| r.bundles[0].currency = "usd".into(), &["bundles row 1", "currency"]);
    refused(|r| r.addons[0].currency = "usd".into(), &["addons row 1", "currency"]);
}

#[test]
fn names_are_present_and_not_repeated() {
    refused(|r| r.box_sizes[1].id = "xl".into(), &["box_sizes row 2", "id", "xl"]);
    refused(|r| r.box_sizes[0].id = "  ".into(), &["box_sizes row 1", "id"]);
    refused(|r| r.sea_cargo[1].origin = r.sea_cargo[0].origin.clone(), &["sea_cargo row 2", "origin"]);
    refused(|r| r.sea_cargo[0].origin = String::new(), &["sea_cargo row 1", "origin"]);
    refused(|r| { let z = r.air_cargo_zones[0].clone(); r.air_cargo_zones.push(z); }, &["air_cargo_zones row 2", "zone_name"]);
    refused(|r| { let z = r.ph_delivery_zones[0].clone(); r.ph_delivery_zones.push(z); }, &["ph_delivery_zones row 2", "zone_code"]);
    refused(|r| { let b = r.bundles[0].clone(); r.bundles.push(b); }, &["bundles row 2", "id"]);
    refused(|r| r.addons[1].id = "ins".into(), &["addons row 2", "id"]);
}

#[test]
fn references_must_exist() {
    refused(|r| r.sea_cargo[1].prices.insert("ghost".into(), 1.0).map_or((), drop), &["sea_cargo row 2", "ghost"]);
    refused(|r| r.ph_delivery_zones[0].prices.insert("ghost".into(), 1.0).map_or((), drop), &["ph_delivery_zones row 1", "ghost"]);
    refused(|r| r.bundles[0].items[0].size_id = "ghost".into(), &["bundles row 1", "ghost"]);
    refused(|r| r.province_zone_map[0].zone_code = "Zone 9".into(), &["province_zone_map row 1", "Zone 9"]);
}

#[test]
fn a_divisor_is_above_zero() {
    refused(|r| r.air_cargo_fixed.volumetric_divisor = 0.0, &["air_cargo_fixed", "volumetric_divisor"]);
    refused(|r| r.volumetric_groups[0].divisor = 0.0, &["volumetric_groups row 1", "divisor"]);
}

#[test]
fn a_card_offers_at_least_one_size_and_one_rate() {
    refused(
        |r| {
            r.box_sizes.clear();
            r.sea_cargo.clear();
            r.ph_delivery_zones.clear();
            r.province_zone_map.clear();
            r.bundles.clear();
        },
        &["box_sizes"],
    );
    refused(|r| { r.sea_cargo.clear(); r.air_cargo_zones.clear(); }, &["sea_cargo", "air_cargo_zones"]);
}

#[test]
fn lists_and_text_have_a_maximum_size() {
    refused(
        |r| r.sea_cargo = (0..501).map(|i| SeaCargoRate { origin: format!("o{i}"), ..r.sea_cargo[0].clone() }).collect(),
        &["sea_cargo", "500"],
    );
    refused(|r| r.bundles[0].items = vec![r.bundles[0].items[0].clone(); 501], &["bundles row 1", "500"]);
    let mut many = card();
    many.province_zone_map = vec![many.province_zone_map[0].clone(); 2_000];
    assert_eq!(many.validate(), Ok(()));
    refused(|r| r.province_zone_map = vec![r.province_zone_map[0].clone(); 2_001], &["province_zone_map", "2000"]);
    refused(|r| r.bundles[0].notes = "a".repeat(501), &["bundles row 1", "notes", "500"]);
    refused(|r| r.province_zone_map[0].province = "a".repeat(501), &["province_zone_map row 1", "province"]);
    refused(|r| r.box_sizes[1].dimensions = "a".repeat(501), &["box_sizes row 2", "dimensions"]);
}

fn packing() -> Packing {
    serde_json::from_value(json!({
        "currency": "AED", "box_prices": { "xl": 20, "jumbo": 0 }, "delivery_fee": 0, "taken_off_shipping": false
    })).expect("packing")
}

#[test]
fn a_card_saved_before_packing_still_loads() {
    let rates = card();
    assert_eq!(rates.packing, None);
    assert!(serde_json::to_value(&rates).expect("json")["packing"].is_null());
}

#[test]
fn packing_prices_are_checked() {
    let mut ok = card();
    ok.packing = Some(packing());
    assert_eq!(ok.validate(), Ok(()));

    let with = |change: fn(&mut Packing)| {
        move |r: &mut BoxRates| {
            let mut p = packing();
            change(&mut p);
            r.packing = Some(p);
        }
    };
    refused(with(|p| p.currency = "aed".into()), &["packing", "currency"]);
    refused(with(|p| p.delivery_fee = -1.0), &["packing", "delivery_fee"]);
    refused(with(|p| p.delivery_fee = f64::NAN), &["packing", "delivery_fee"]);
    refused(with(|p| { p.box_prices.insert("xl".into(), f64::INFINITY); }), &["packing", "xl"]);
    refused(with(|p| { p.box_prices.insert("ghost".into(), 1.0); }), &["packing", "ghost"]);
}

#[test]
fn packing_refunds_are_checked() {
    // Absent is none; the whole price is the most.
    assert!(packing().refunds.is_empty());
    let mut ok = card();
    let mut p = packing();
    p.refunds = [("xl".to_string(), 20.0), ("jumbo".to_string(), 0.0)].into();
    ok.packing = Some(p);
    assert_eq!(ok.validate(), Ok(()));

    let with = |change: fn(&mut Packing)| {
        move |r: &mut BoxRates| {
            let mut p = packing();
            change(&mut p);
            r.packing = Some(p);
        }
    };
    refused(with(|p| { p.refunds.insert("ghost".into(), 1.0); }), &["packing", "ghost"]);
    refused(with(|p| { p.refunds.insert("xl".into(), -1.0); }), &["packing", "refund", "xl"]);
    refused(with(|p| { p.refunds.insert("xl".into(), f64::NAN); }), &["packing", "refund", "xl"]);
    refused(with(|p| { p.refunds.insert("xl".into(), 20.5); }), &["refund", "xl", "more than the box price"]);
    // A size that is not sold has no price to give back from.
    refused(with(|p| { p.refunds.insert("jumbo".into(), 1.0); }), &["refund", "jumbo"]);
    refused(with(|p| {
        p.taken_off_shipping = true;
        p.refunds.insert("xl".into(), 5.0);
    }), &["refund", "xl", "shipping"]);
}

#[test]
fn level_discounts_are_off_until_the_partner_accepts_them() {
    let mut rates = card();
    assert!(!rates.member_discounts);
    assert!(serde_json::to_value(&rates).expect("json").get("member_discounts").is_none());

    rates.member_discounts = true;
    let saved = serde_json::to_value(&rates).expect("json");
    assert_eq!(saved["member_discounts"], true);
    assert_eq!(serde_json::from_value::<BoxRates>(saved).expect("rates"), rates);
}
