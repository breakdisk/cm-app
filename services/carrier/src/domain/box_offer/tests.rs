use serde_json::{json, Value};
use uuid::Uuid;

use super::*;
use crate::domain::box_rates::{tests::card_json, BoxRates};

fn size(id: &str, dimensions: &str, max_weight_kg: f64, sort_order: f64) -> Value {
    let name = match id { "xl" => "XL", "jumbo" => "Jumbo", "large" => "Large", other => other };
    json!({ "id": id, "name": name, "dimensions": dimensions,
            "max_weight_kg": max_weight_kg, "sort_order": sort_order })
}

fn sea(origin: &str, currency: &str, jumbo: f64) -> Value {
    json!({ "origin": origin, "currency": currency, "transit_days": "18–28",
            "prices": { "jumbo": jumbo, "xl": jumbo - 92.0, "large": jumbo - 166.0 } })
}

fn zone(code: &str, name: &str, jumbo: f64) -> Value {
    json!({ "zone_code": code, "zone_name": name, "coverage": "c", "transit_days": "3–5 days",
            "prices": { "jumbo": jumbo, "xl": jumbo - 350.0, "large": jumbo - 650.0 } })
}

/// The portal template's sizes, UAE row and Cebu zones, billed in AED.
fn template() -> BoxRates {
    let mut card = card_json();
    card["box_sizes"] = json!([
        size("xl", "61×46×46 cm", 25.0, 0.0),
        size("jumbo", "61×61×61 cm", 30.0, 1.0),
        size("large", "51×41×41 cm", 20.0, 2.0),
    ]);
    card["sea_cargo"] = json!([sea("UAE — Dubai / Abu Dhabi", "AED", 460.0)]);
    card["ph_delivery_zones"] = json!([zone("Zone 5A", "Metro Cebu", 1700.0),
                                       zone("Zone 5B", "Cebu Province", 2100.0)]);
    card["ph_delivery_currency"] = json!("AED");
    card["province_zone_map"] = json!([
        { "province": "Cebu City", "zone_code": "Zone 5A" },
        { "province": "Cebu", "zone_code": "Zone 5B" },
        { "province": "San Juan", "zone_code": "Zone 5A" },
        { "province": "Las Piñas", "zone_code": "Zone 5A" },
    ]);
    card["bundles"] = json!([]);
    serde_json::from_value(card).expect("card")
}

fn boxed(weight_grams: u32, l: f64, w: f64, h: f64) -> BoxSpec {
    BoxSpec { weight_grams, size_id: None, length_cm: Some(l), width_cm: Some(w), height_cm: Some(h) }
}

fn jumbo() -> BoxSpec { boxed(20_000, 61.0, 61.0, 61.0) }

fn request(boxes: Vec<BoxSpec>) -> OfferRequest {
    OfferRequest {
        currency: "AED".into(),
        mode: Mode::Sea,
        carrier_id: None,
        rate_version: None,
        origin_name: None,
        from: Sender { country_code: "AE".into(), city: Some("Dubai".into()) },
        to: Receiver { country_code: "PH".into(), city: Some("Cebu City".into()), province: Some("Cebu".into()) },
        boxes,
    }
}

fn one(rates: &BoxRates, request: &OfferRequest) -> Priced {
    let mut all = price_card(rates, request, None).expect("priced");
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn refused(rates: &BoxRates, request: &OfferRequest) -> Reason {
    price_card(rates, request, None).expect_err("not offered")
}

fn amounts(priced: &Priced) -> Vec<(&str, &str, i64)> {
    priced.rows.iter().map(|r| (r.label.as_str(), r.note.as_str(), r.amount_cents)).collect()
}

#[test]
fn a_uae_jumbo_to_cebu_city_is_freight_plus_the_zone_price() {
    let priced = one(&template(), &request(vec![jumbo()]));
    assert_eq!(priced.origin_name, "UAE — Dubai / Abu Dhabi");
    assert_eq!(priced.transit_days, "18–28");
    assert_eq!(priced.total_cents, 216_000);
    assert_eq!(amounts(&priced), [
        ("Sea freight", "Jumbo × 1", 46_000),
        ("Philippine delivery", "Metro Cebu", 170_000),
    ]);
}

#[test]
fn boxes_of_two_sizes_get_a_row_each() {
    let large = boxed(10_000, 41.0, 51.0, 41.0);
    let priced = one(&template(), &request(vec![jumbo(), large.clone(), large]));
    assert_eq!(amounts(&priced), [
        ("Sea freight", "Jumbo × 1", 46_000),
        ("Sea freight", "Large × 2", 58_800),
        ("Philippine delivery", "Metro Cebu", 170_000),
        ("Philippine delivery", "Metro Cebu", 210_000),
    ]);
    assert_eq!(priced.total_cents, 484_800);
}

#[test]
fn a_weight_limit_pushes_to_the_next_size() {
    let priced = one(&template(), &request(vec![boxed(26_000, 61.0, 46.0, 46.0)]));
    assert_eq!(priced.rows[0].note, "Jumbo × 1");
    assert_eq!(refused(&template(), &request(vec![boxed(30_001, 61.0, 46.0, 46.0)])), Reason::TooBig);
}

#[test]
fn a_side_just_over_takes_the_bigger_size() {
    let priced = one(&template(), &request(vec![boxed(5_000, 46.4, 61.0, 46.0)]));
    assert_eq!(priced.rows[0].note, "Jumbo × 1");
    assert_eq!(refused(&template(), &request(vec![boxed(5_000, 61.4, 61.0, 61.0)])), Reason::TooBig);
}

#[test]
fn sizes_in_inches_are_converted() {
    let mut rates = template();
    rates.box_sizes[1].dimensions = "24x24x24 in".into();
    assert_eq!(one(&rates, &request(vec![boxed(5_000, 60.9, 60.9, 60.9)])).rows[0].note, "Jumbo × 1");
    assert_eq!(refused(&rates, &request(vec![jumbo()])), Reason::TooBig);
}

#[test]
fn a_box_without_dimensions_needs_a_size() {
    let mut bare = jumbo();
    bare.height_cm = None;
    assert_eq!(refused(&template(), &request(vec![jumbo(), bare.clone()])), Reason::NeedsSize);
    bare.height_cm = Some(0.0);
    assert_eq!(refused(&template(), &request(vec![bare])), Reason::NeedsSize);
}

#[test]
fn delivery_or_freight_in_another_currency_is_not_offered() {
    let mut rates = template();
    rates.ph_delivery_currency = "PHP".into();
    assert_eq!(refused(&rates, &request(vec![jumbo()])), Reason::Currency);
    let mut asked = request(vec![jumbo()]);
    asked.currency = "PHP".into();
    assert_eq!(refused(&template(), &asked), Reason::Currency);
}

#[test]
fn a_card_without_delivery_zones_includes_delivery() {
    let mut rates = template();
    rates.ph_delivery_zones.clear();
    rates.province_zone_map.clear();
    rates.ph_delivery_currency = "PHP".into();
    assert_eq!(one(&rates, &request(vec![jumbo()])).total_cents, 46_000);
}

fn to(city: &str, province: &str) -> OfferRequest {
    let mut asked = request(vec![jumbo()]);
    asked.to.city = Some(city.into());
    asked.to.province = Some(province.into());
    asked
}

fn delivery_zone(asked: &OfferRequest) -> String {
    one(&template(), asked).rows[1].note.clone()
}

#[test]
fn cebu_city_and_cebu_are_different_zones() {
    assert_eq!(delivery_zone(&to("Cebu City", "Cebu")), "Metro Cebu");
    assert_eq!(delivery_zone(&to("City of Cebu", "")), "Metro Cebu");
    assert_eq!(delivery_zone(&to("Cebu", "")), "Cebu Province");
    assert_eq!(delivery_zone(&to("Carcar City", "Province of Cebu")), "Cebu Province");
    assert_eq!(delivery_zone(&to("  las pinas CITY ", "")), "Metro Cebu");
}

#[test]
fn a_destination_is_not_guessed_from_a_prefix() {
    assert_eq!(refused(&template(), &to("San", "")), Reason::Zone);
    assert_eq!(refused(&template(), &to("", "")), Reason::Zone);
    assert_eq!(refused(&template(), &to("Ceb", "Cebuano")), Reason::Zone);
}

#[test]
fn only_the_philippines_is_a_destination() {
    let mut asked = request(vec![jumbo()]);
    asked.to.country_code = "SG".into();
    assert_eq!(refused(&template(), &asked), Reason::Route);
}

fn us_card() -> BoxRates {
    let mut rates = template();
    rates.sea_cargo = serde_json::from_value(json!([
        sea("USA West Coast (CA, WA, OR)", "AED", 500.0),
        sea("USA East Coast (NY, NJ, CT, MA)", "AED", 600.0),
        sea("Hawaii", "AED", 450.0),
        sea("Guam / Saipan (CNMI)", "AED", 400.0),
        sea("United Kingdom — London", "AED", 300.0),
    ]))
    .expect("rows");
    rates
}

fn from(country: &str, city: &str) -> OfferRequest {
    let mut asked = request(vec![jumbo()]);
    asked.from = Sender { country_code: country.into(), city: Some(city.into()) };
    asked
}

fn origins(rates: &BoxRates, asked: &OfferRequest) -> Vec<String> {
    price_card(rates, asked, None).map(|all| all.into_iter().map(|p| p.origin_name).collect()).unwrap_or_default()
}

#[test]
fn a_sender_without_a_city_match_gets_every_row_of_the_country() {
    assert_eq!(origins(&us_card(), &from("US", "London")), [
        "USA West Coast (CA, WA, OR)", "USA East Coast (NY, NJ, CT, MA)",
    ]);
}

#[test]
fn a_territorys_rate_is_for_senders_who_are_there() {
    assert_eq!(origins(&us_card(), &from("US", "Honolulu")), ["Hawaii"]);
    assert_eq!(origins(&us_card(), &from("US", "Tamuning")), ["Guam / Saipan (CNMI)"]);
    assert!(origins(&us_card(), &from("GB", "Hawaii")).iter().all(|o| o != "Hawaii"));
    let mut only_guam = us_card();
    only_guam.sea_cargo.retain(|r| r.origin.starts_with("Guam"));
    assert_eq!(refused(&only_guam, &from("US", "New York")), Reason::Route);
}

#[test]
fn a_city_match_narrows_the_rows() {
    assert_eq!(origins(&us_card(), &from("US", "Saipan")), ["Guam / Saipan (CNMI)"]);
    assert_eq!(origins(&us_card(), &from("GB", "London")), ["United Kingdom — London"]);
    assert_eq!(refused(&us_card(), &from("IN", "Pune")), Reason::Route);
    assert_eq!(refused(&us_card(), &from("IN", "")), Reason::Route);
}

#[test]
fn aliases_match_a_row_that_starts_with_them() {
    let mut rates = template();
    rates.sea_cargo[0].origin = "Korea (Busan)".into();
    assert_eq!(origins(&rates, &from("KR", "Seoul")).len(), 1);
    rates.sea_cargo[0].origin = "Northern Ireland".into();
    assert!(origins(&rates, &from("IE", "Cork")).is_empty());
}

fn air_card() -> BoxRates {
    let mut rates = template();
    rates.air_cargo_zones = serde_json::from_value(json!([{
        "zone_name": "Zone 3 — Middle East", "currency": "AED", "origins": "UAE, Saudi Arabia (all cities), Qatar",
        "rate_per_kg_usd": 8.0, "distance_surcharge_per_km": 0.025, "transit_days": "5–9"
    }]))
    .expect("zone");
    rates.air_cargo_fixed = serde_json::from_value(json!({
        "currency": "AED", "awb_fee_usd": 25.0, "fuel_surcharge_pct": 0.18, "thc_usd": 0.0,
        "customs_clearance_usd": 20.0, "min_weight_kg": 30.0, "volumetric_divisor": 5000.0
    }))
    .expect("fixed");
    rates.ph_delivery_zones.clear();
    rates.province_zone_map.clear();
    rates
}

fn by_air(boxes: Vec<BoxSpec>) -> OfferRequest {
    let mut asked = request(boxes);
    asked.mode = Mode::Air;
    asked
}

#[test]
fn air_charges_the_minimum_weight_with_fuel_and_fees_once() {
    let small = boxed(2_000, 20.0, 20.0, 20.0);
    let priced = one(&air_card(), &by_air(vec![small.clone(), small]));
    assert_eq!(priced.origin_name, "Zone 3 — Middle East");
    assert_eq!(priced.transit_days, "5–9");
    assert_eq!(amounts(&priced), [
        ("Air freight", "30.0 kg chargeable", 24_000),
        ("Fuel surcharge", "18%", 4_320),
        ("AWB fee", "", 2_500),
        ("Customs clearance", "", 2_000),
    ]);
    assert_eq!(priced.total_cents, 32_820);
}

#[test]
fn air_charges_volumetric_weight_when_it_is_the_larger() {
    // 61³ / 5000 = 45.3962 kg, twice.
    let priced = one(&air_card(), &by_air(vec![jumbo(), jumbo()]));
    assert_eq!(priced.rows[0].amount_cents, 72_634);
    assert_eq!(priced.rows[0].note, "90.8 kg chargeable");
    assert_eq!(priced.rows[1].amount_cents, 13_074);
}

#[test]
fn air_fees_in_another_currency_matter_only_when_one_is_charged() {
    let mut rates = air_card();
    rates.air_cargo_fixed.currency = "USD".into();
    assert_eq!(refused(&rates, &by_air(vec![jumbo()])), Reason::Currency);
    rates.air_cargo_fixed.awb_fee_usd = 0.0;
    rates.air_cargo_fixed.customs_clearance_usd = 0.0;
    assert_eq!(one(&rates, &by_air(vec![jumbo()])).rows.len(), 2);
}

#[test]
fn a_size_without_a_price_is_skipped_or_reported() {
    let mut rates = template();
    rates.sea_cargo[0].prices.remove("xl");
    let xl = boxed(5_000, 61.0, 46.0, 46.0);
    assert_eq!(one(&rates, &request(vec![xl.clone()])).rows[0].note, "Jumbo × 1");
    rates.sea_cargo[0].prices.clear();
    assert_eq!(refused(&rates, &request(vec![xl])), Reason::Size);
}

#[test]
fn a_total_that_is_zero_or_too_large_is_not_offered() {
    let mut rates = template();
    rates.sea_cargo[0].prices.insert("jumbo".into(), 0.001);
    assert_eq!(refused(&rates, &request(vec![jumbo()])), Reason::Size);
    rates.sea_cargo[0].prices.insert("jumbo".into(), f64::MAX);
    assert_eq!(refused(&rates, &request(vec![jumbo()])), Reason::Size);
}

#[test]
fn odd_text_is_harmless() {
    let long = "ü—(/,".repeat(20_000);
    let mut asked = from("AE", &long);
    asked.to.city = Some(long.clone());
    asked.to.province = Some("\u{0301}\u{130}".into());
    assert_eq!(refused(&template(), &asked), Reason::Zone);
}

fn partner<'a>(id: u128, name: &'a str, rates: &'a BoxRates) -> PartnerCard<'a> {
    PartnerCard { carrier_id: Uuid::from_u128(id), name, version: 3, rates }
}

fn priced_at(jumbo: f64) -> BoxRates {
    let mut rates = template();
    rates.sea_cargo[0].prices.insert("jumbo".into(), jumbo);
    rates
}

#[test]
fn offers_are_cheapest_first_then_by_name() {
    let (dear, cheap) = (priced_at(500.0), priced_at(400.0));
    let cards = [partner(1, "Bravo", &dear), partner(2, "Delta", &cheap), partner(3, "Alpha", &dear)];
    let answer = answer(&cards, &request(vec![jumbo()]));
    let names: Vec<_> = answer.offers.iter().map(|o| o.carrier_name.as_str()).collect();
    assert_eq!(names, ["Delta", "Alpha", "Bravo"]);
    assert!(answer.has_rates);
    assert_eq!(answer.reason, None);
}

#[test]
fn an_offer_says_whether_its_partner_accepts_level_discounts() {
    let plain = template();
    let accepting = BoxRates { member_discounts: true, ..template() };
    let cards = [partner(1, "Atlas", &plain), partner(2, "Bahay", &accepting)];
    let offers = answer(&cards, &request(vec![jumbo()])).offers;
    let flags: Vec<_> = offers.iter().map(|o| (o.carrier_name.as_str(), o.member_discounts)).collect();
    assert_eq!(flags, [("Atlas", false), ("Bahay", true)]);
}

#[test]
fn a_chosen_partner_and_origin_give_only_that_offer() {
    let rates = us_card();
    let cards = [partner(1, "One", &rates), partner(2, "Two", &rates)];
    let mut asked = from("US", "");
    asked.carrier_id = Some(Uuid::from_u128(2));
    asked.origin_name = Some("USA East Coast (NY, NJ, CT, MA)".into());
    let chosen = answer(&cards, &asked);
    assert_eq!(chosen.offers.len(), 1);
    assert_eq!((chosen.offers[0].carrier_name.as_str(), chosen.offers[0].origin_name.as_str()), ("Two", "USA East Coast (NY, NJ, CT, MA)"));

    asked.carrier_id = Some(Uuid::from_u128(9));
    let gone = answer(&cards, &asked);
    assert!(gone.has_rates && gone.offers.is_empty());
    assert_eq!(gone.reason, Some(Reason::Route));
}

#[test]
fn the_reason_is_the_one_that_got_furthest() {
    let mut other_currency = template();
    other_currency.ph_delivery_currency = "PHP".into();
    let mut unpriced = template();
    unpriced.sea_cargo[0].prices.clear();
    let cards = [partner(1, "One", &unpriced), partner(2, "Two", &other_currency)];
    assert_eq!(answer(&cards, &request(vec![jumbo()])).reason, Some(Reason::Size));
    assert_eq!(answer(&cards[1..], &request(vec![jumbo()])).reason, Some(Reason::Currency));
}

#[test]
fn no_saved_card_is_not_a_reason() {
    let none = answer(&[], &request(vec![jumbo()]));
    assert_eq!(serde_json::to_value(&none).expect("json"),
        json!({ "has_rates": false, "offers": [], "reason": null }));
}

#[test]
fn box_count_and_weight_are_checked() {
    assert!(request(vec![jumbo(); 999]).validate().is_ok());
    assert!(request(vec![]).validate().is_err());
    assert!(request(vec![jumbo(); 1000]).validate().is_err());
    assert!(request(vec![boxed(0, 1.0, 1.0, 1.0)]).validate().is_err());
}

#[test]
fn the_wire_names_are_the_contract() {
    let asked: OfferRequest = serde_json::from_value(json!({
        "tenant_id": Uuid::nil(), "currency": "AED", "mode": "sea",
        "carrier_id": null, "origin_name": null,
        "from": { "country_code": "AE", "city": "Dubai" },
        "to": { "country_code": "PH", "city": "Cebu City", "province": "Cebu" },
        "boxes": [ { "weight_grams": 20000, "length_cm": 61, "width_cm": 61, "height_cm": 61 } ]
    }))
    .expect("request");
    let rates = template();
    let wire = serde_json::to_value(answer(&[partner(7, "Atlas", &rates)], &asked)).expect("json");
    assert_eq!(wire["offers"][0], json!({
        "carrier_id": Uuid::from_u128(7), "carrier_name": "Atlas", "origin_name": "UAE — Dubai / Abu Dhabi",
        "rate_version": 3, "currency": "AED", "transit_days": "18–28", "total_cents": 216000,
        "member_discounts": false,
        "rows": [ { "label": "Sea freight", "note": "Jumbo × 1", "amount_cents": 46000 },
                  { "label": "Philippine delivery", "note": "Metro Cebu", "amount_cents": 170000 } ]
    }));
    assert_eq!(serde_json::to_value(Reason::NeedsSize).expect("json"), json!("needs_size"));
    assert_eq!(serde_json::to_value(Reason::TooBig).expect("json"), json!("too_big"));
}

fn named(id: &str) -> BoxSpec {
    BoxSpec { weight_grams: 90_000, size_id: Some(id.into()), length_cm: None, width_cm: None, height_cm: None }
}

#[test]
fn a_named_size_is_priced_without_fitting_or_weight() {
    let priced = one(&template(), &request(vec![named("jumbo")]));
    assert_eq!(priced.rows[0].note, "Jumbo × 1");
    assert_eq!(priced.total_cents, 216_000);
    // Dimensions that would fit a smaller size change nothing.
    let mut small = named("jumbo");
    (small.length_cm, small.width_cm, small.height_cm) = (Some(10.0), Some(10.0), Some(10.0));
    assert_eq!(one(&template(), &request(vec![small])).rows[0].note, "Jumbo × 1");
}

#[test]
fn a_named_size_and_a_measured_box_go_together() {
    let large = boxed(10_000, 41.0, 51.0, 41.0);
    let priced = one(&template(), &request(vec![named("jumbo"), large]));
    assert_eq!(priced.rows[0].note, "Jumbo × 1");
    assert_eq!(priced.rows[1].note, "Large × 1");
}

#[test]
fn an_unknown_size_is_not_offered() {
    assert_eq!(refused(&template(), &request(vec![named("ghost")])), Reason::Size);
    assert_eq!(refused(&template(), &request(vec![jumbo(), named("ghost")])), Reason::Size);
}

#[test]
fn a_named_size_needs_readable_dimensions_for_air_only() {
    let mut rates = template();
    rates.box_sizes[1].dimensions = "as agreed".into();
    assert_eq!(one(&rates, &request(vec![named("jumbo")])).total_cents, 216_000);
}

#[test]
fn air_with_a_named_size_uses_its_dimensions() {
    let mut rates = template();
    rates.air_cargo_zones[0].origins = "Dubai".into();
    rates.air_cargo_zones[0].currency = "AED".into();
    rates.air_cargo_fixed.currency = "AED".into();
    let mut light = named("jumbo");
    light.weight_grams = 1_000;
    let mut air = request(vec![light]);
    air.mode = Mode::Air;
    // 61 cm cubed over 5000 is 45.4 kg.
    assert_eq!(one(&rates, &air).rows[0].note, "45.4 kg chargeable");
}

#[test]
fn a_saved_version_needs_a_partner() {
    let mut r = request(vec![jumbo()]);
    r.rate_version = Some(1);
    assert!(r.validate().is_err());
    r.carrier_id = Some(Uuid::new_v4());
    assert_eq!(r.validate(), Ok(()));
}

// ── Packing offers ──────────────────────────────────────────────

fn packed() -> BoxRates {
    let mut rates = template();
    rates.packing = Some(serde_json::from_value(json!({
        "currency": "AED", "box_prices": { "jumbo": 25.5, "xl": 20, "large": 0 },
        "delivery_fee": 15, "taken_off_shipping": true
    })).expect("packing"));
    let addon = |id: &str, category: &str, currency: &str, rate: f64, rate_type: &str| {
        json!({ "id": id, "name": id, "category": category, "currency": currency, "rate": rate,
                "rate_type": rate_type, "min_charge": 0, "description": "d" })
    };
    rates.addons = serde_json::from_value(json!([
        addon("tape", "packing", "AED", 5.0, "fixed"),
        addon("free", "packing", "AED", 0.0, "fixed"),
        addon("usd", "packing", "USD", 5.0, "fixed"),
        addon("share", "packing", "AED", 0.5, "percent"),
        addon("crate", "crate", "AED", 5.0, "fixed"),
    ])).expect("addons");
    rates
}

fn packing(rates: &BoxRates, currency: &str, carrier_id: Option<Uuid>, city: &str) -> Vec<PackingOffer> {
    let card = PartnerCard { carrier_id: Uuid::from_u128(1), name: "Ace", version: 4, rates };
    let from = Sender { country_code: "AE".into(), city: Some(city.into()) };
    packing_offers(&[card], currency, carrier_id, &from)
}

#[test]
fn a_packing_offer_lists_boxes_that_can_also_be_shipped() {
    let all = packing(&packed(), "AED", None, "Dubai");
    assert_eq!(all.len(), 1);
    let o = &all[0];
    assert_eq!((o.carrier_name.as_str(), o.rate_version, o.currency.as_str()), ("Ace", 4, "AED"));
    assert_eq!((o.origin_name.as_str(), o.transit_days.as_str()), ("UAE — Dubai / Abu Dhabi", "18–28"));
    assert_eq!((o.taken_off_shipping, o.delivery_fee_cents), (true, 1_500));
    // "large" has no box price. Shipping is sea plus the cheapest zone.
    let sizes: Vec<_> = o.sizes.iter().map(|s| (s.size.id.as_str(), s.box_cents, s.shipping_from_cents)).collect();
    assert_eq!(sizes, [("xl", 2_000, 36_800 + 135_000), ("jumbo", 2_550, 46_000 + 170_000)]);
    let extras: Vec<_> = o.extras.iter().map(|e| (e.id.as_str(), e.unit_cents)).collect();
    assert_eq!(extras, [("tape", 500)]);
}

#[test]
fn a_packing_offer_says_what_is_given_back_at_pickup() {
    let refunds = |rates: &BoxRates| -> Vec<i64> {
        packing(rates, "AED", None, "Dubai")[0].sizes.iter().map(|s| s.refund_cents).collect()
    };
    let mut rates = packed();
    let p = rates.packing.as_mut().expect("packing");
    p.refunds = [("xl".to_string(), 7.5)].into();
    // Taken off the shipping price, nothing else is given back.
    assert_eq!(refunds(&rates), [0, 0]);
    rates.packing.as_mut().expect("packing").taken_off_shipping = false;
    assert_eq!(refunds(&rates), [750, 0]);
    // A refund that is not an amount drops the size, as a bad price does.
    rates.packing.as_mut().expect("packing").refunds.insert("xl".into(), -1.0);
    assert_eq!(refunds(&rates), [0]);
}

#[test]
fn a_size_without_a_sea_price_or_any_zone_price_is_left_out() {
    let mut rates = packed();
    rates.sea_cargo[0].prices.remove("xl");
    assert_eq!(packing(&rates, "AED", None, "Dubai")[0].sizes.len(), 1);
    for zone in &mut rates.ph_delivery_zones {
        zone.prices.remove("jumbo");
    }
    assert!(packing(&rates, "AED", None, "Dubai").is_empty());
}

#[test]
fn a_card_with_delivery_included_ships_for_the_sea_price() {
    let mut rates = packed();
    rates.ph_delivery_zones.clear();
    assert_eq!(packing(&rates, "AED", None, "Dubai")[0].sizes[1].shipping_from_cents, 46_000);
}

#[test]
fn packing_needs_the_currency_the_origin_and_the_partner() {
    assert!(packing(&template(), "AED", None, "Dubai").is_empty(), "sells no packing");
    assert!(packing(&packed(), "PHP", None, "Dubai").is_empty());
    let mut rates = packed();
    rates.packing.as_mut().expect("packing").currency = "USD".into();
    assert!(packing(&rates, "AED", None, "Dubai").is_empty());
    let mut rates = packed();
    rates.sea_cargo[0].currency = "USD".into();
    assert!(packing(&rates, "AED", None, "Dubai").is_empty());
    let mut rates = packed();
    rates.ph_delivery_currency = "PHP".into();
    assert!(packing(&rates, "AED", None, "Dubai").is_empty());
    assert!(packing(&packed(), "AED", Some(Uuid::from_u128(2)), "Dubai").is_empty());
    assert_eq!(packing(&packed(), "AED", Some(Uuid::from_u128(1)), "Dubai").len(), 1);
    let card = packed();
    let card = PartnerCard { carrier_id: Uuid::from_u128(1), name: "Ace", version: 1, rates: &card };
    let japan = Sender { country_code: "JP".into(), city: None };
    assert!(packing_offers(&[card], "AED", None, &japan).is_empty());
}

#[test]
fn each_matching_origin_is_its_own_entry() {
    let mut rates = packed();
    let mut second = rates.sea_cargo[0].clone();
    second.origin = "UAE — Sharjah".into();
    rates.sea_cargo.push(second);
    assert_eq!(packing(&rates, "AED", None, "Ajman").len(), 2);
}
