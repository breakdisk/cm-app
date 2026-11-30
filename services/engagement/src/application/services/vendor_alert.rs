//! Who to text when a store gets an order, and whether to (ADR-0017 tier 2).
//!
//! The console queue is the record; a text is a hint that something is on it.
//! So everything here answers "no" rather than guess: an order is never lost by
//! a text that was not sent, and a text to the wrong phone cannot be recalled.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Keeps the whole message inside one 160-character SMS segment.
const MAX_NAME_CHARS: usize = 40;

/// `omnideliv.vendor.leg.received`, as far as a text needs it.
///
/// The contact fields were added after the topic was already being published,
/// so they default: a message from before them, or from a publisher that could
/// not read the vendor, must parse and come out as "nobody to text". Options
/// rather than bare defaults because an explicit `null` has to parse too.
#[derive(Debug, Deserialize)]
struct LegReceived {
    vendor_id: Uuid,
    order_id:  Uuid,
    leg_id:    Uuid,
    #[serde(default)]
    status:    Option<String>,
    #[serde(default)]
    vendor_name: Option<String>,
    #[serde(default)]
    contact_phone: Option<String>,
    #[serde(default)]
    contact_phone_verified: Option<bool>,
}

/// Why a store is not being texted.
#[derive(Debug, PartialEq, Eq)]
pub enum NotTexted {
    Malformed(String),
    /// Already answered by the time this message arrived.
    NotWaiting(String),
    /// No phone, or one nobody has verified. The expected answer for most
    /// stores: they are on the console tier.
    NoVerifiedPhone,
}

impl std::fmt::Display for NotTexted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotTexted::Malformed(e)    => write!(f, "malformed event: {e}"),
            NotTexted::NotWaiting(s)   => write!(f, "leg is already {s}"),
            NotTexted::NoVerifiedPhone => write!(f, "no verified contact phone"),
        }
    }
}

/// A text that should go out.
#[derive(Debug, PartialEq, Eq)]
pub struct VendorAlert {
    pub vendor_id: Uuid,
    pub leg_id:    Uuid,
    pub phone:     String,
    vendor_name:   String,
    order_id:      Uuid,
}

impl VendorAlert {
    pub fn from_payload(data: &serde_json::Value) -> Result<Self, NotTexted> {
        let leg = LegReceived::deserialize(data)
            .map_err(|e| NotTexted::Malformed(e.to_string()))?;

        // A missing status is a message that did not carry one, not an answered
        // leg.
        if let Some(status) = leg.status.filter(|s| s != "pending") {
            return Err(NotTexted::NotWaiting(status));
        }

        // Verified AND well-formed. The publisher already withholds an
        // unverified number; this is the gate on the side that sends.
        let phone = leg
            .contact_phone
            .filter(|p| leg.contact_phone_verified == Some(true) && is_e164(p))
            .ok_or(NotTexted::NoVerifiedPhone)?;

        let vendor_name: String = leg
            .vendor_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("your store")
            .chars()
            .take(MAX_NAME_CHARS)
            .collect();

        Ok(Self { vendor_id: leg.vendor_id, leg_id: leg.leg_id, phone, vendor_name, order_id: leg.order_id })
    }

    pub fn vars(&self) -> serde_json::Value {
        serde_json::json!({
            "vendor_name": self.vendor_name,
            // The same eight characters the console queue shows.
            "order_ref":   &self.order_id.to_string()[..8],
        })
    }
}

fn is_e164(phone: &str) -> bool {
    phone.strip_prefix('+').is_some_and(|d| {
        (8..=15).contains(&d.len())
            && d.bytes().all(|b| b.is_ascii_digit())
            && !d.starts_with('0')
    })
}

/// The id the one successful text about a leg is filed under, per channel.
///
/// Derived, so every republish of the same leg arrives at the same id and finds
/// the earlier row. A hash rather than `Uuid::new_v5`, whose cargo feature would
/// change the lockfile and rebuild every service image.
pub fn alert_id(leg_id: Uuid, channel: &str) -> Uuid {
    let digest = Sha256::new()
        .chain_update(b"omnideliv.vendor_alert:")
        .chain_update(leg_id.as_bytes())
        .chain_update(b":")
        .chain_update(channel.as_bytes())
        .finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leg_always_gets_the_same_id_and_never_shares_it() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());

        assert_eq!(alert_id(a, "sms"), alert_id(a, "sms"));
        assert_ne!(alert_id(a, "sms"), alert_id(a, "whatsapp"));
        assert_ne!(alert_id(a, "sms"), alert_id(b, "sms"));
    }

    #[test]
    fn a_refusal_says_which_kind_it_is() {
        let full = serde_json::json!({
            "vendor_id": Uuid::new_v4(), "order_id": Uuid::new_v4(), "leg_id": Uuid::new_v4(),
            "status": "pending", "contact_phone": "+639171234567", "contact_phone_verified": true,
        });
        assert!(VendorAlert::from_payload(&full).is_ok());

        let mut unverified = full.clone();
        unverified["contact_phone_verified"] = serde_json::json!(false);
        assert_eq!(VendorAlert::from_payload(&unverified), Err(NotTexted::NoVerifiedPhone));

        let mut answered = full.clone();
        answered["status"] = serde_json::json!("accepted");
        assert_eq!(
            VendorAlert::from_payload(&answered),
            Err(NotTexted::NotWaiting("accepted".into())),
        );

        assert!(matches!(
            VendorAlert::from_payload(&serde_json::json!({})),
            Err(NotTexted::Malformed(_)),
        ));
    }

    #[test]
    fn a_name_is_cut_on_a_character_boundary() {
        // Not a byte slice: the stores here have names in more than ASCII.
        let e = serde_json::json!({
            "vendor_id": Uuid::new_v4(), "order_id": Uuid::new_v4(), "leg_id": Uuid::new_v4(),
            "contact_phone": "+639171234567", "contact_phone_verified": true,
            "vendor_name": "ñ".repeat(100),
        });
        let alert = VendorAlert::from_payload(&e).unwrap();
        assert_eq!(alert.vars()["vendor_name"].as_str().unwrap().chars().count(), MAX_NAME_CHARS);
    }
}
