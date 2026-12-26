//! Forward address → (lat, lng) resolution via Mapbox Geocoding v6.
//!
//! Graceful-degradation policy: on any failure (network timeout, 4xx/5xx,
//! empty result set), log a warning and return `coordinates: None`. The
//! shipment still gets created; the dispatch service will reject it with a
//! clean "no coordinates" error when someone tries to assign a driver. That
//! keeps geocoder outages from blocking the booking flow entirely. The
//! destination's geocoding quality is then `UNKNOWN`, never a new error.
//!
//! What is found is held against the typed city (`city_match`). A street in
//! another city is not used: a nearer answer is, or the middle of the city, or
//! no position at all, so a driver is never sent to the wrong one.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use chrono::{DateTime, Utc};
use logisticos_types::{Address, Coordinates, GeocodeQuality};

use super::city_match::{self, Found};
use crate::{
    application::{
        commands::AddressInput,
        services::shipment_service::AddressNormalizer,
    },
    domain::value_objects::{geocoding::SOURCE_PROVIDER, GeocodedAddress, GeocodingRecord},
};

const MAPBOX_FORWARD_URL: &str = "https://api.mapbox.com/search/geocode/v6/forward";
const GEOCODE_TIMEOUT: Duration = Duration::from_secs(5);

/// Enough answers to hold one in the typed city when the first is elsewhere.
const ANSWERS: &str = "5";

/// Areas a typed city may be; never a street or an address that has its name.
const CITY_TYPES: &str = "region,district,place,locality,neighborhood";

/// `dest_geocoding_provider` for results from this geocoder.
const PROVIDER: &str = "mapbox";

/// Map a Mapbox v6 result onto the quality table in the neighborhood network
/// design (section "Address quality"), then apply the `match_code.confidence`
/// cap: `medium` caps at INTERPOLATED, `low` at LOCALITY. A cap never raises.
///
/// - `address` + rooftop / point / parcel / interpolated: ROOFTOP / BUILDING /
///   PARCEL / INTERPOLATED. An `address` with any other accuracy, or none, is
///   UNKNOWN: the table does not say how precise it is, so it is not trusted.
/// - `street`, or accuracy `street` / `intersection`: STREET.
/// - accuracy `approximate`, or neighborhood / locality / place and the broader
///   areas (postcode, district, region, country): LOCALITY.
/// - anything else: UNKNOWN.
pub fn quality_from_mapbox(
    feature_type: &str,
    accuracy: Option<&str>,
    confidence: Option<&str>,
) -> GeocodeQuality {
    let feature_type = feature_type.trim().to_ascii_lowercase();
    let accuracy = accuracy.map(|a| a.trim().to_ascii_lowercase());
    let accuracy = accuracy.as_deref();

    let base = match feature_type.as_str() {
        "address" => match accuracy {
            Some("rooftop")      => GeocodeQuality::Rooftop,
            Some("point")        => GeocodeQuality::Building,
            Some("parcel")       => GeocodeQuality::Parcel,
            Some("interpolated") => GeocodeQuality::Interpolated,
            Some("street") | Some("intersection") => GeocodeQuality::Street,
            Some("approximate")  => GeocodeQuality::Locality,
            _                    => GeocodeQuality::Unknown,
        },
        "street" | "intersection" => GeocodeQuality::Street,
        "neighborhood" | "locality" | "place" | "postcode" | "district" | "region" | "country" => {
            GeocodeQuality::Locality
        }
        // A type this build does not know: the accuracy is all there is.
        _ => match accuracy {
            Some("street") | Some("intersection") => GeocodeQuality::Street,
            Some("approximate")                   => GeocodeQuality::Locality,
            _                                     => GeocodeQuality::Unknown,
        },
    };

    match confidence.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        None           => base,
        Some("exact") | Some("high") => base,
        Some("medium") => base.capped_at(GeocodeQuality::Interpolated),
        // `low`, and any value this build does not recognise: fail closed.
        Some(_)        => base.capped_at(GeocodeQuality::Locality),
    }
}

pub struct MapboxGeocoder {
    access_token: String,
    url: String,
    client: reqwest::Client,
    /// Send `permanent=true` and keep the provider's place id and confidence.
    /// Off by default: it is a separately-priced Mapbox mode.
    permanent: bool,
}

impl MapboxGeocoder {
    pub fn new(access_token: String) -> Self {
        let client = reqwest::Client::builder()
            .timeout(GEOCODE_TIMEOUT)
            .build()
            .expect("reqwest client must build");
        Self { access_token, url: MAPBOX_FORWARD_URL.into(), client, permanent: false }
    }

    /// Turn on Mapbox permanent geocoding (`MAPBOX__PERMANENT_GEOCODING`).
    pub fn with_permanent(mut self, permanent: bool) -> Self {
        self.permanent = permanent;
        self
    }

    fn build_query(input: &AddressInput) -> String {
        joined(&[
            input.line1.as_str(),
            city_match::respelled(&input.city, &input.country_code),
            city_match::respelled(&input.province, &input.country_code),
            input.country_code.as_str(),
        ])
    }

    /// Where the address is, in the city that was typed.
    async fn locate(&self, input: &AddressInput) -> anyhow::Result<Option<(Coordinates, GeocodingRecord)>> {
        let city = city_match::respelled(&input.city, &input.country_code);
        let resp = self.forward(&Self::build_query(input), &input.country_code, None).await?;
        let found = answers(&resp);
        let read = |f: &Found| parse_feature(&resp, f.index, self.permanent, Utc::now());

        if city_match::unchecked(city) {
            return Ok(found.first().and_then(read));
        }
        if let Some(f) = city_match::in_city(&found, city) {
            return Ok(read(f));
        }
        if found.is_empty() {
            return Ok(None);
        }

        // Everything found is somewhere else by name: ask where the city is.
        let province = city_match::respelled(&input.province, &input.country_code);
        let asked = if province == city { joined(&[city]) } else { joined(&[city, province]) };
        let cities = self.forward(&asked, &input.country_code, Some(CITY_TYPES)).await?;
        let listed = answers(&cities);
        if let Some(centre) = city_match::in_city(&listed, city) {
            if let Some(f) = city_match::near(&found, &centre.at) {
                return Ok(read(f));
            }
            tracing::warn!(city = %input.city, "address found only in another city — using the middle of the typed one");
            return Ok(parse_feature(&cities, centre.index, self.permanent, Utc::now()));
        }
        // A city nobody knows, in a province that fits.
        if let Some(f) = (!city_match::unchecked(province))
            .then(|| city_match::in_city(&found, province))
            .flatten()
        {
            return Ok(read(f));
        }
        tracing::warn!(city = %input.city, "address found only outside the typed city — no position used");
        Ok(None)
    }

    async fn forward(
        &self,
        query: &str,
        country: &str,
        types: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        let country_lc = country.to_lowercase();
        let mut params = vec![
            ("q", query),
            ("access_token", self.access_token.as_str()),
            ("country", country_lc.as_str()),
            ("limit", ANSWERS),
        ];
        if let Some(types) = types {
            params.push(("types", types));
        }
        if self.permanent {
            params.push(("permanent", "true"));
        }
        Ok(self
            .client
            .get(&self.url)
            .query(&params)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

fn joined(parts: &[&str]) -> String {
    parts.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", ")
}

/// The places in an answer, and where each one is. A whole country is no place
/// to send a driver.
fn answers(resp: &serde_json::Value) -> Vec<Found> {
    let Some(features) = resp.get("features").and_then(|f| f.as_array()) else { return Vec::new() };
    features
        .iter()
        .enumerate()
        .filter_map(|(index, f)| {
            let kind = f.pointer("/properties/feature_type").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "country" {
                return None;
            }
            let area = |level: &str| {
                f.pointer(&format!("/properties/context/{level}/name")).and_then(|v| v.as_str()).map(str::to_string)
            };
            let mut towns: Vec<String> =
                ["neighborhood", "locality", "place", "district"].iter().filter_map(|l| area(l)).collect();
            // A city found under another of its names answers to that one too.
            if matches!(kind, "neighborhood" | "locality" | "place" | "district" | "region") {
                towns.extend(f.pointer("/properties/name").and_then(|v| v.as_str()).map(str::to_string));
            }
            Some(Found { index, at: position(f)?, towns, region: area("region") })
        })
        .collect()
}

/// v6: `geometry.coordinates` = [lng, lat].
fn position(feature: &serde_json::Value) -> Option<Coordinates> {
    let at = feature.pointer("/geometry/coordinates")?.as_array().filter(|a| a.len() == 2)?;
    Some(Coordinates { lat: at[1].as_f64()?, lng: at[0].as_f64()? })
}

/// Pull coordinates and the geocoding record out of a v6 forward response.
///
/// Only with `permanent` set are the provider's place id and confidence kept:
/// storing them is what the `permanent` licence pays for.
fn parse_feature(
    resp: &serde_json::Value,
    index: usize,
    permanent: bool,
    now: DateTime<Utc>,
) -> Option<(Coordinates, GeocodingRecord)> {
    let feature = resp.get("features")?.get(index)?;
    let at = position(feature)?;

    let text = |path: &str| feature.pointer(path).and_then(|v| v.as_str());
    let feature_type = text("/properties/feature_type").unwrap_or("");
    let accuracy     = text("/properties/coordinates/accuracy");
    let confidence   = text("/properties/match_code/confidence");

    let record = GeocodingRecord {
        quality:     quality_from_mapbox(feature_type, accuracy, confidence),
        source:      Some(SOURCE_PROVIDER.to_string()),
        provider:    Some(PROVIDER.to_string()),
        place_id:    text("/properties/mapbox_id").filter(|_| permanent).map(str::to_string),
        confidence:  confidence.filter(|_| permanent).map(str::to_string),
        geocoded_at: Some(now),
    };
    Some((at, record))
}

impl AddressNormalizer for MapboxGeocoder {
    fn normalize<'a>(
        &'a self,
        input: &'a AddressInput,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Address>> + Send + 'a>> {
        Box::pin(async move { Ok(self.normalize_detailed(input).await?.address) })
    }

    fn normalize_detailed<'a>(
        &'a self,
        input: &'a AddressInput,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<GeocodedAddress>> + Send + 'a>> {
        Box::pin(async move {
            let query = Self::build_query(input);
            // A failed or empty geocode is UNKNOWN and never an error: the
            // booking goes ahead exactly as it always did.
            let (coords, geocoding) = if query.is_empty() {
                (None, GeocodingRecord::unknown())
            } else {
                match self.locate(input).await {
                    Ok(Some((c, record))) => (Some(c), record),
                    Ok(None) => {
                        tracing::warn!(
                            query = %query,
                            "Mapbox geocode returned no results"
                        );
                        (None, GeocodingRecord::unknown())
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            query = %query,
                            "Mapbox geocode failed — shipment will be created without coordinates"
                        );
                        (None, GeocodingRecord::unknown())
                    }
                }
            };

            Ok(GeocodedAddress {
                address: Address {
                    line1:        input.line1.clone(),
                    line2:        input.line2.clone(),
                    barangay:     input.barangay.clone(),
                    city:         input.city.clone(),
                    province:     input.province.clone(),
                    postal_code:  input.postal_code.clone(),
                    country_code: input.country_code.clone(),
                    coordinates:  coords,
                },
                geocoding,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GeocodeQuality::*;

    // ── The spec's Address quality table, one test per row ──────────────────

    #[test]
    fn address_rooftop_is_rooftop() {
        assert_eq!(quality_from_mapbox("address", Some("rooftop"), Some("exact")), Rooftop);
    }

    #[test]
    fn address_point_is_building() {
        assert_eq!(quality_from_mapbox("address", Some("point"), Some("exact")), Building);
    }

    #[test]
    fn address_parcel_is_parcel() {
        assert_eq!(quality_from_mapbox("address", Some("parcel"), Some("exact")), Parcel);
    }

    #[test]
    fn address_interpolated_is_interpolated() {
        assert_eq!(quality_from_mapbox("address", Some("interpolated"), Some("exact")), Interpolated);
    }

    #[test]
    fn street_and_intersection_are_street() {
        assert_eq!(quality_from_mapbox("street", None, Some("exact")), Street);
        assert_eq!(quality_from_mapbox("street", Some("street"), Some("high")), Street);
        assert_eq!(quality_from_mapbox("address", Some("intersection"), Some("exact")), Street);
        assert_eq!(quality_from_mapbox("intersection", None, None), Street);
    }

    #[test]
    fn approximate_neighborhood_locality_and_place_are_locality() {
        assert_eq!(quality_from_mapbox("address", Some("approximate"), Some("exact")), Locality);
        assert_eq!(quality_from_mapbox("neighborhood", None, Some("exact")), Locality);
        assert_eq!(quality_from_mapbox("locality", None, Some("exact")), Locality);
        assert_eq!(quality_from_mapbox("place", None, Some("exact")), Locality);
    }

    #[test]
    fn broader_areas_are_locality() {
        for t in ["postcode", "district", "region", "country"] {
            assert_eq!(quality_from_mapbox(t, None, Some("exact")), Locality, "{t}");
        }
    }

    #[test]
    fn none_or_invalid_is_unknown() {
        assert_eq!(quality_from_mapbox("", None, None), Unknown);
        assert_eq!(quality_from_mapbox("poi", None, Some("exact")), Unknown);
        assert_eq!(quality_from_mapbox("nonsense", Some("nonsense"), Some("exact")), Unknown);
    }

    #[test]
    fn address_without_a_known_accuracy_is_unknown() {
        // Not in the table: an address that does not say how precise it is.
        assert_eq!(quality_from_mapbox("address", None, Some("exact")), Unknown);
        assert_eq!(quality_from_mapbox("address", Some("nonsense"), Some("exact")), Unknown);
    }

    #[test]
    fn matching_is_case_and_whitespace_insensitive() {
        assert_eq!(quality_from_mapbox(" Address ", Some("ROOFTOP"), Some("EXACT")), Rooftop);
    }

    // ── match_code.confidence caps ──────────────────────────────────────────

    #[test]
    fn medium_confidence_caps_at_interpolated() {
        assert_eq!(quality_from_mapbox("address", Some("rooftop"), Some("medium")), Interpolated);
        assert_eq!(quality_from_mapbox("address", Some("point"), Some("medium")), Interpolated);
        assert_eq!(quality_from_mapbox("address", Some("parcel"), Some("medium")), Interpolated);
        assert_eq!(quality_from_mapbox("address", Some("interpolated"), Some("medium")), Interpolated);
    }

    #[test]
    fn low_confidence_caps_at_locality() {
        assert_eq!(quality_from_mapbox("address", Some("rooftop"), Some("low")), Locality);
        assert_eq!(quality_from_mapbox("street", None, Some("low")), Locality);
        assert_eq!(quality_from_mapbox("address", Some("interpolated"), Some("low")), Locality);
    }

    #[test]
    fn cap_never_raises_quality() {
        // Already below the cap: unchanged, not lifted up to it.
        assert_eq!(quality_from_mapbox("street", None, Some("medium")), Street);
        assert_eq!(quality_from_mapbox("place", None, Some("medium")), Locality);
        assert_eq!(quality_from_mapbox("place", None, Some("low")), Locality);
        assert_eq!(quality_from_mapbox("", None, Some("low")), Unknown);
        assert_eq!(quality_from_mapbox("", None, Some("medium")), Unknown);
    }

    #[test]
    fn exact_high_or_missing_confidence_does_not_cap() {
        for c in [Some("exact"), Some("high"), None] {
            assert_eq!(quality_from_mapbox("address", Some("rooftop"), c), Rooftop, "{c:?}");
        }
    }

    #[test]
    fn unrecognized_confidence_caps_at_locality() {
        // A confidence value this build does not know is not evidence of
        // precision: fail closed, like the quality table does.
        for c in ["weird", "", "very_high", "exactish"] {
            assert_eq!(quality_from_mapbox("address", Some("rooftop"), Some(c)), Locality, "{c:?}");
        }
        // Still never raises: below the cap stays put.
        assert_eq!(quality_from_mapbox("", None, Some("weird")), Unknown);
        // Absent confidence is unchanged.
        assert_eq!(quality_from_mapbox("address", Some("rooftop"), None), Rooftop);
    }

    // ── What is stored, with and without permanent geocoding ────────────────

    fn response() -> serde_json::Value {
        serde_json::json!({
            "features": [{
                "geometry": { "coordinates": [121.0, 14.5] },
                "properties": {
                    "mapbox_id": "dXJuOm1ieGFkcjoxMjM",
                    "feature_type": "address",
                    "coordinates": { "accuracy": "rooftop" },
                    "match_code": { "confidence": "exact" }
                }
            }]
        })
    }

    #[test]
    fn flag_off_stores_quality_and_source_but_no_place_id_or_confidence() {
        let now = Utc::now();
        let (coords, rec) = parse_feature(&response(), 0, false, now).expect("a feature");
        assert_eq!((coords.lat, coords.lng), (14.5, 121.0));
        assert_eq!(rec.quality, Rooftop);
        assert_eq!(rec.source.as_deref(), Some("provider"));
        assert_eq!(rec.provider.as_deref(), Some("mapbox"));
        assert_eq!(rec.geocoded_at, Some(now));
        assert_eq!(rec.place_id, None);
        assert_eq!(rec.confidence, None);
    }

    #[test]
    fn flag_on_also_stores_place_id_and_confidence() {
        let (_, rec) = parse_feature(&response(), 0, true, Utc::now()).expect("a feature");
        assert_eq!(rec.quality, Rooftop);
        assert_eq!(rec.place_id.as_deref(), Some("dXJuOm1ieGFkcjoxMjM"));
        assert_eq!(rec.confidence.as_deref(), Some("exact"));
    }

    #[test]
    fn a_feature_with_no_properties_has_coordinates_and_unknown_quality() {
        let resp = serde_json::json!({ "features": [{ "geometry": { "coordinates": [1.0, 2.0] } }] });
        let (_, rec) = parse_feature(&resp, 0, true, Utc::now()).expect("a feature");
        assert_eq!(rec.quality, Unknown);
        assert_eq!(rec.place_id, None);
    }

    #[test]
    fn no_features_gives_nothing() {
        assert!(parse_feature(&serde_json::json!({ "features": [] }), 0, false, Utc::now()).is_none());
    }

    // ── The typed city ──────────────────────────────────────────────────────

    fn place(kind: &str, name: &str, town: &str, region: &str, lat: f64, lng: f64) -> serde_json::Value {
        serde_json::json!({
            "geometry": { "coordinates": [lng, lat] },
            "properties": {
                "feature_type": kind,
                "name": name,
                "context": { "place": { "name": town }, "region": { "name": region } }
            }
        })
    }

    /// The geocoder against a stand-in: what it answers for an address, and
    /// for a city. Returns what was asked too.
    async fn locate(
        address: Vec<serde_json::Value>,
        cities: Vec<serde_json::Value>,
        line: (&str, &str, &str, &str),
    ) -> (Option<(Coordinates, GeocodingRecord)>, Vec<String>) {
        use axum::{extract::Query, routing::get, Json, Router};
        use std::{collections::HashMap, sync::{Arc, Mutex}};

        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&asked);
        let app = Router::new().route("/", get(move |Query(q): Query<HashMap<String, String>>| {
            seen.lock().unwrap().push(q["q"].clone());
            let list = if q.contains_key("types") { cities.clone() } else { address.clone() };
            async move { Json(serde_json::json!({ "features": list })) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let geocoder = MapboxGeocoder { url, ..MapboxGeocoder::new("t".into()) };
        let input: AddressInput = serde_json::from_value(serde_json::json!({
            "line1": line.0, "city": line.1, "province": line.2, "postal_code": "0000", "country_code": line.3
        }))
        .unwrap();
        let out = geocoder.locate(&input).await.unwrap();
        let asked = asked.lock().unwrap().clone();
        (out, asked)
    }

    fn at(out: &Option<(Coordinates, GeocodingRecord)>) -> Option<(f64, f64)> {
        out.as_ref().map(|(c, _)| (c.lat, c.lng))
    }

    #[tokio::test]
    async fn a_run_together_city_is_asked_for_by_its_name() {
        let street = place("street", "Some Street", "Abu Dhabi", "Abu Dhabi", 24.51, 54.38);
        let (out, asked) = locate(vec![street], vec![], ("Some Street", "ABUDHABI", "ABUDHABI", "AE")).await;
        assert_eq!(asked, ["Some Street, Abu Dhabi, Abu Dhabi, AE"]);
        assert_eq!(at(&out), Some((24.51, 54.38)));
        assert_eq!(out.unwrap().1.quality, Street);
    }

    #[tokio::test]
    async fn a_street_only_in_another_city_gives_the_middle_of_the_typed_one() {
        let sharjah = place("street", "Some Street", "Sharjah", "Sharjah", 25.34, 55.37);
        let city = place("place", "Abu Dhabi", "Abu Dhabi", "Abu Dhabi", 24.45, 54.38);
        let (out, asked) = locate(vec![sharjah], vec![city], ("Some Street", "Abu Dhabi", "", "AE")).await;
        assert_eq!(asked[1], "Abu Dhabi");
        assert_eq!(at(&out), Some((24.45, 54.38)));
        assert_eq!(out.unwrap().1.quality, Locality);
    }

    #[tokio::test]
    async fn a_town_under_another_name_keeps_its_street() {
        // The city answers to the typed name, the street to the official one.
        let street = place("street", "Calle Real", "Manila", "Manila", 14.60, 120.99);
        let city = place("place", "Maynila", "Manila", "Manila", 14.59, 120.98);
        let (out, _) = locate(vec![street], vec![city], ("Calle Real", "Maynila", "Maynila", "PH")).await;
        assert_eq!(at(&out), Some((14.60, 120.99)));
    }

    #[tokio::test]
    async fn an_unknown_city_is_held_to_the_province_or_gets_no_position() {
        let away = place("street", "Some Street", "Dubai", "Dubai", 25.3, 55.4);
        let right = place("street", "Some Street", "Bani Yas", "Abu Dhabi", 24.31, 54.66);
        let both = vec![away, right];
        let (out, _) = locate(both.clone(), vec![], ("Some Street", "Mussafah", "Abu Dhabi", "AE")).await;
        assert_eq!(at(&out), Some((24.31, 54.66)));
        let (out, _) = locate(both, vec![], ("Some Street", "Mussafah", "Mussafah", "AE")).await;
        assert_eq!(at(&out), None);
    }

    #[tokio::test]
    async fn something_wider_than_a_city_takes_the_first_answer_as_before() {
        let street = place("street", "Ayala Avenue", "Makati", "Makati", 14.56, 121.02);
        let (out, asked) = locate(vec![street], vec![], ("Ayala Avenue", "Metro Manila", "Metro Manila", "PH")).await;
        assert_eq!(at(&out), Some((14.56, 121.02)));
        assert_eq!(asked.len(), 1);
    }

    #[tokio::test]
    async fn a_whole_country_is_no_position() {
        let country = place("country", "United Arab Emirates", "", "", 23.85, 54.26);
        let (out, _) = locate(vec![country], vec![], ("Nowhere 1", "Abu Dhabi", "", "AE")).await;
        assert_eq!(at(&out), None);
    }
}
