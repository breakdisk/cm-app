//! Is a place the geocoder found in the city that was typed?
//!
//! A forward search always answers with its best street, wherever that is:
//! "…, Abudhabi" once came back as a street in Sharjah. So the city is spelled
//! the way the geocoder knows it, and what it finds is held against it.

use logisticos_types::Coordinates;

/// A place this near the middle of the typed city is in it, whatever name the
/// geocoder gives the town.
const SAME_CITY_KM: f64 = 40.0;

/// Names people write for a city, letters only, and the name the geocoder knows.
const SPELLINGS: &[(&str, &str, &str)] = &[
    ("AE", "abudhabi", "Abu Dhabi"),
    ("AE", "abudabi", "Abu Dhabi"),
    ("AE", "abudhabicity", "Abu Dhabi"),
    ("AE", "auh", "Abu Dhabi"),
    ("AE", "dubaicity", "Dubai"),
    ("AE", "dxb", "Dubai"),
    ("AE", "sharja", "Sharjah"),
    ("AE", "shj", "Sharjah"),
    ("AE", "alain", "Al Ain"),
    ("AE", "alaincity", "Al Ain"),
    ("AE", "rasalkhaimah", "Ras Al Khaimah"),
    ("AE", "rasalkhaima", "Ras Al Khaimah"),
    ("AE", "rak", "Ras Al Khaimah"),
    ("AE", "ummalquwain", "Umm Al Quwain"),
    ("AE", "ummalqaiwain", "Umm Al Quwain"),
    ("AE", "uaq", "Umm Al Quwain"),
    ("AE", "alfujairah", "Fujairah"),
    ("PH", "qc", "Quezon City"),
];

/// Written where a city belongs, but no single town: nothing to hold a place to.
const TOO_WIDE: &[&str] = &[
    "metromanila", "ncr", "nationalcapitalregion", "philippines", "uae", "unitedarabemirates",
];

/// The city or province as the geocoder spells it; anything else as typed.
pub fn respelled<'a>(name: &'a str, country_code: &str) -> &'a str {
    let key = letters(name);
    SPELLINGS
        .iter()
        .find(|(country, typed, _)| country.eq_ignore_ascii_case(country_code.trim()) && *typed == key)
        .map_or(name, |(_, _, known)| known)
}

/// Letters and digits only, lower case, without the accents of Filipino names.
fn letters(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            c => c,
        })
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// "Makati City" and "City of Makati" are Makati. Quezon City is not Quezon,
/// a province 100 km away.
fn without_city(key: &str) -> &str {
    let bare = key.strip_prefix("cityof").or_else(|| key.strip_suffix("city")).unwrap_or(key);
    if bare.is_empty() || bare == "quezon" { key } else { bare }
}

/// One answer of the geocoder.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// Its place in the answer's list.
    pub index: usize,
    pub at: Coordinates,
    /// The town, district and neighbourhood it is in; for a city, its own name.
    pub towns: Vec<String>,
    pub region: Option<String>,
}

impl Found {
    /// How well it fits the typed name, 0 best; `None` when it is elsewhere.
    fn fit(&self, typed: &str) -> Option<u8> {
        let want = letters(typed);
        let is = |name: &String| letters(name) == want;
        let is_bare = |name: &String| without_city(&letters(name)) == without_city(&want);
        if self.towns.iter().any(is) {
            Some(0)
        } else if self.towns.iter().any(is_bare) {
            Some(1)
        } else if self.region.iter().any(is_bare) {
            Some(2)
        } else {
            None
        }
    }
}

/// No city to hold an answer to: none was typed, or something wider.
pub fn unchecked(city: &str) -> bool {
    let key = letters(city);
    key.is_empty() || TOO_WIDE.contains(&key.as_str())
}

/// The answer that lies in the typed city; the geocoder's order decides a tie.
pub fn in_city<'a>(found: &'a [Found], city: &str) -> Option<&'a Found> {
    found
        .iter()
        .filter_map(|f| Some((f.fit(city)?, f)))
        .min_by_key(|(fit, _)| *fit)
        .map(|(_, f)| f)
}

/// The answer near the middle of the typed city, for a town the geocoder
/// writes in another way.
pub fn near<'a>(found: &'a [Found], centre: &Coordinates) -> Option<&'a Found> {
    found.iter().find(|f| f.at.distance_km(centre) <= SAME_CITY_KM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(index: usize, lat: f64, lng: f64, towns: &[&str], region: &str) -> Found {
        Found {
            index,
            at: Coordinates { lat, lng },
            towns: towns.iter().map(|t| t.to_string()).collect(),
            region: Some(region.into()),
        }
    }

    #[test]
    fn a_city_is_spelled_the_way_the_geocoder_knows_it() {
        for typed in ["ABUDHABI", "Abudhabi", "abu dhabi", "Abu-Dhabi", " Abu Dabi ", "Abu Dhabi City"] {
            assert_eq!(respelled(typed, "AE"), "Abu Dhabi", "{typed}");
        }
        assert_eq!(respelled("RAK", "ae"), "Ras Al Khaimah");
        assert_eq!(respelled("QC", "PH"), "Quezon City");
        // Only in its own country, and nothing else is touched.
        assert_eq!(respelled("QC", "AE"), "QC");
        assert_eq!(respelled("Mussafah", "AE"), "Mussafah");
        assert_eq!(respelled("", "AE"), "");
    }

    #[test]
    fn a_street_in_another_emirate_is_not_in_the_city() {
        let sharjah = [found(0, 25.34, 55.37, &["Sharjah", "Al Nahda"], "Sharjah")];
        assert_eq!(in_city(&sharjah, "Abu Dhabi"), None);
        assert_eq!(in_city(&sharjah, "Sharjah"), Some(&sharjah[0]));
    }

    #[test]
    fn a_later_answer_in_the_city_beats_the_first_elsewhere() {
        let list = [
            found(0, 25.3, 55.4, &["Dubai"], "Dubai"),
            found(1, 24.31, 54.66, &["Bani Yas", "Abu Dhabi"], "Abu Dhabi"),
        ];
        assert_eq!(in_city(&list, "Abu Dhabi").map(|f| f.index), Some(1));
    }

    #[test]
    fn the_town_beats_the_emirate_of_the_same_name() {
        let list = [
            found(0, 23.64, 55.56, &["Al Wagan"], "Abu Dhabi"),
            found(1, 24.31, 54.66, &["Abu Dhabi"], "Abu Dhabi"),
        ];
        assert_eq!(in_city(&list, "Abu Dhabi").map(|f| f.index), Some(1));
        // Alone, the emirate is good enough.
        assert_eq!(in_city(&list[..1], "Abu Dhabi").map(|f| f.index), Some(0));
    }

    #[test]
    fn city_accents_and_neighbourhoods_do_not_hide_a_match() {
        let makati = [found(0, 14.56, 121.02, &["San Lorenzo", "Makati"], "Makati")];
        assert!(in_city(&makati, "Makati City").is_some());
        assert!(in_city(&makati, "City of Makati").is_some());
        assert!(in_city(&makati, "San Lorenzo").is_some());
        let cavite = [found(0, 14.33, 120.94, &["Dasmariñas"], "Cavite")];
        assert!(in_city(&cavite, "Dasmarinas City").is_some());
    }

    #[test]
    fn quezon_city_is_not_quezon_province() {
        let province = [found(0, 13.96, 122.29, &["Calauag"], "Quezon")];
        assert_eq!(in_city(&province, "Quezon City"), None);
        let city = [found(0, 14.63, 121.03, &["Laging Handa", "Quezon City"], "Quezon City")];
        assert!(in_city(&city, "Quezon City").is_some());
        assert_eq!(in_city(&city, "Quezon"), None);
    }

    #[test]
    fn something_wider_than_a_city_checks_nothing() {
        for wide in ["Metro Manila", "NCR", "", " - ", "U.A.E."] {
            assert!(unchecked(wide), "{wide:?}");
        }
        assert!(!unchecked("Manila"));
    }

    #[test]
    fn a_town_with_another_name_counts_when_it_is_near() {
        let list = [
            found(0, 25.3, 55.4, &["Dubai"], "Dubai"),
            found(1, 24.31, 54.66, &["Bani Yas"], "Abu Dhabi"),
        ];
        let abu_dhabi = Coordinates { lat: 24.45, lng: 54.38 };
        assert_eq!(near(&list, &abu_dhabi).map(|f| f.index), Some(1));
        assert_eq!(near(&list[..1], &abu_dhabi), None);
    }
}
