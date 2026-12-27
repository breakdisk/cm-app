//! A business that supplies goods. Named `Vendor`, never `merchant` — see the
//! naming note in migration 0001.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vertical {
    Restaurant,
    Grocery,
    Pharmacy,
    Florist,
    Retail,
}

impl Vertical {
    pub fn as_str(&self) -> &'static str {
        match self {
            Vertical::Restaurant => "restaurant",
            Vertical::Grocery    => "grocery",
            Vertical::Pharmacy   => "pharmacy",
            Vertical::Florist    => "florist",
            Vertical::Retail     => "retail",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VendorStatus {
    Onboarding,
    Active,
    Paused,
    Offboarded,
}

impl VendorStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            VendorStatus::Onboarding => "onboarding",
            VendorStatus::Active     => "active",
            VendorStatus::Paused     => "paused",
            VendorStatus::Offboarded => "offboarded",
        }
    }

    pub fn is_orderable(self) -> bool {
        self == VendorStatus::Active
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vendor {
    pub id:                Uuid,
    pub tenant_id:         Uuid,
    /// The identity user who operates this store, once one is invited. `None`
    /// for a vendor the Partner onboarded but nobody has claimed.
    pub user_id:           Option<Uuid>,
    pub vertical:          Vertical,
    pub name:              String,
    pub address:           String,
    pub lat:               f64,
    pub lng:               f64,
    pub prep_time_minutes: i32,
    pub commission_bps:    i32,
    pub payout_account:    Option<String>,
    pub hours:             serde_json::Value,
    pub status:            VendorStatus,
    /// Why the application was turned down. Written only by
    /// `VendorRepository::reject`, never by `save`; read it through `rejection`.
    pub rejected_reason:   Option<String>,
    /// Public handle, e.g. `kanto-freestyle` -> `/s/kanto-freestyle`.
    /// `None` until the vendor claims one.
    pub slug:              Option<String>,
    /// A domain the vendor CNAMEs at us, e.g. `menu.kanto.ph`. Lowercase.
    pub custom_domain:     Option<String>,
    /// When the vendor proved they control `custom_domain` (TXT challenge).
    /// `None` means unverified: the domain is neither served nor given TLS.
    pub custom_domain_verified_at: Option<DateTime<Utc>>,
    /// The secret the vendor publishes in the challenge TXT record. Minted
    /// fresh whenever the domain changes; `None` iff no domain is set.
    pub custom_domain_token:   Option<String>,
    /// One line under the name; also the description on a social card.
    pub tagline:           Option<String>,
    /// **Opt-in.** False means the storefront 404s even with a slug set.
    /// Publishing a catalog and its prices to the open internet is a decision.
    pub public_enabled:    bool,
    /// **Opt-in**, switched by an operator. Written only by
    /// `VendorRepository::set_web_ordering`, never by `save`.
    pub web_ordering_enabled: bool,
    /// The company slug a web customer signs in under. Set with the switch.
    pub web_ordering_tenant_slug: Option<String>,
    /// E.164. What the store typed; **not** proof that anyone answers it, so
    /// alerts go through [`Vendor::verified_contact_phone`] and never read this.
    pub contact_phone:     Option<String>,
    /// When the number above was confirmed to reach this store. `None` means
    /// unverified, and an unverified number is never sent to.
    pub contact_phone_verified_at: Option<DateTime<Utc>>,
    /// How it was confirmed (`operator` today). Kept so a verification made
    /// through a weaker path stays distinguishable from a real one (ADR-0017).
    pub contact_phone_verification_method: Option<String>,
    pub created_at:        DateTime<Utc>,
    pub updated_at:        DateTime<Utc>,
}

impl Vendor {
    pub fn new(
        tenant_id: Uuid,
        vertical: Vertical,
        name: String,
        address: String,
        lat: f64,
        lng: f64,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            tenant_id,
            user_id: None,
            vertical,
            name,
            address,
            lat,
            lng,
            prep_time_minutes: 15,
            commission_bps: 1500,
            payout_account: None,
            hours: serde_json::json!({}),
            status: VendorStatus::Onboarding,
            rejected_reason: None,
            // A new vendor is not on the public internet. Claiming a handle and
            // switching the storefront on are both later, deliberate acts.
            slug: None,
            custom_domain: None,
            custom_domain_verified_at: None,
            custom_domain_token: None,
            tagline: None,
            public_enabled: false,
            web_ordering_enabled: false,
            web_ordering_tenant_slug: None,
            contact_phone: None,
            contact_phone_verified_at: None,
            contact_phone_verification_method: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Claim, change or clear the custom domain. A genuinely different domain
    /// resets verification and mints a fresh token; the same domain is a no-op
    /// (re-sending a form must not un-verify a working storefront); clearing
    /// drops both. `domain` must already be normalised by `check_custom_domain`.
    pub fn set_custom_domain(&mut self, domain: Option<String>) {
        if self.custom_domain == domain {
            return;
        }
        self.custom_domain_verified_at = None;
        self.custom_domain_token = domain.as_ref().map(|_| mint_domain_token());
        self.custom_domain = domain;
    }

    /// True only when a domain is set AND its ownership was proven.
    pub fn domain_verified(&self) -> bool {
        self.custom_domain.is_some() && self.custom_domain_verified_at.is_some()
    }

    /// The number alerts may be sent to: set AND verified, or nothing.
    pub fn verified_contact_phone(&self) -> Option<&str> {
        self.contact_phone_verified_at?;
        self.contact_phone.as_deref()
    }

    /// The TXT record name the vendor must create.
    pub fn domain_challenge_name(&self) -> Option<String> {
        self.custom_domain
            .as_ref()
            .map(|d| format!("{DOMAIN_CHALLENGE_LABEL}.{d}"))
    }

    /// `(0, 0)` is what a store nobody has placed on the map carries.
    pub fn has_location(&self) -> bool {
        self.lat != 0.0 || self.lng != 0.0
    }

    /// Whether the public storefront accepts orders for this store. Says nothing
    /// about whether it is open: see `is_orderable`.
    pub fn takes_web_orders(&self) -> bool {
        self.web_ordering_enabled
            && self.public_enabled
            && self.web_ordering_tenant_slug.as_deref().is_some_and(|s| !s.is_empty())
    }

    pub fn is_orderable(&self) -> bool {
        self.status.is_orderable()
    }

    /// The reason, while the store is still turned down.
    pub fn rejection(&self) -> Option<&str> {
        self.rejected_reason
            .as_deref()
            .filter(|_| self.status == VendorStatus::Offboarded)
    }

    pub fn activate(&mut self) { self.status = VendorStatus::Active; self.updated_at = Utc::now(); }
    pub fn pause(&mut self)    { self.status = VendorStatus::Paused; self.updated_at = Utc::now(); }

    /// Whether the store's own operator may move it to `to`.
    ///
    /// Only between `Active` and `Paused`. Leaving `Onboarding` is the review's
    /// outcome, and leaving `Offboarded` would undo the Partner's decision; an
    /// owner who could take either step could put itself in front of customers.
    /// `Onboarding -> Paused` is refused for the same reason, since `Paused` is
    /// one legitimate resume away from `Active`.
    pub fn owner_may_set(&self, to: VendorStatus) -> bool {
        use VendorStatus::{Active, Paused};
        matches!((self.status, to), (Active | Paused, Active | Paused))
    }

    /// The Partner's commission on a goods subtotal, in cents.
    ///
    /// Integer maths throughout, truncating. Truncation rounds in the vendor's
    /// favour, which is the correct direction for a fee the platform charges.
    pub fn commission_on(&self, subtotal_cents: i64) -> i64 {
        subtotal_cents * self.commission_bps as i64 / 10_000
    }

    /// What the vendor is credited for a goods subtotal, in cents.
    /// Always exactly `subtotal - commission`, so the two can never drift.
    pub fn payout_on(&self, subtotal_cents: i64) -> i64 {
        subtotal_cents - self.commission_on(subtotal_cents)
    }
}

/// Why a public handle was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleInvalid {
    SlugShape,
    DomainShape,
    /// The vendor tried to claim a domain the platform itself serves.
    DomainReserved(String),
}

impl std::fmt::Display for HandleInvalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandleInvalid::SlugShape => write!(
                f,
                "a link name must be 3-50 characters of lowercase letters, numbers and hyphens, \
                 starting and ending with a letter or number"
            ),
            HandleInvalid::DomainShape => {
                write!(f, "that does not look like a domain name")
            }
            HandleInvalid::DomainReserved(d) => {
                write!(f, "{d} is a platform domain and cannot be claimed")
            }
        }
    }
}

/// Label prefixed to a vendor's domain for the ownership TXT record.
pub const DOMAIN_CHALLENGE_LABEL: &str = "_omnideliv-challenge";

/// 244 bits of randomness (two v4 UUIDs, hyphens dropped): unguessable, so
/// finding it in a zone's DNS proves control of that zone.
fn mint_domain_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Hosts the platform serves itself.
///
/// **Load-bearing.** Custom domains are resolved from the `Host` header, so a
/// vendor who claimed `os.cargomarket.net` would have every request to the main
/// site -- login included -- rewritten to their storefront. A suffix match, so
/// no subdomain of ours can be claimed either.
const RESERVED_DOMAIN_SUFFIXES: [&str; 3] =
    ["cargomarket.net", "logisticos.io", "localhost"];

/// `"  Kanto Freestyle! "` -> `Err(SlugShape)`; the caller suggests, we verify.
///
/// Deliberately does NOT slugify for the caller. A slug is a permanent public
/// URL, so silently turning what someone typed into something else is how a
/// vendor ends up printing a link they never chose.
pub fn check_slug(raw: &str) -> Result<String, HandleInvalid> {
    let s = raw.trim().to_ascii_lowercase();
    let bytes = s.as_bytes();
    if s.len() < 3 || s.len() > 50 {
        return Err(HandleInvalid::SlugShape);
    }
    let ok_edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !ok_edge(bytes[0]) || !ok_edge(bytes[bytes.len() - 1]) {
        return Err(HandleInvalid::SlugShape);
    }
    if !bytes.iter().all(|b| ok_edge(*b) || *b == b'-') {
        return Err(HandleInvalid::SlugShape);
    }
    Ok(s)
}

/// Why a contact phone was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneInvalid;

impl std::fmt::Display for PhoneInvalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a phone number must be in international format with its country code, \
             e.g. +639171234567"
        )
    }
}

/// Normalise a phone to E.164, dropping the separators people type.
///
/// A number without a country code is refused, never completed: guessing one
/// would text a store's orders to whoever owns that number somewhere else. The
/// database enforces the same shape (migration 0033).
pub fn check_contact_phone(raw: &str) -> Result<String, PhoneInvalid> {
    let digits: String = raw
        .trim()
        .strip_prefix('+')
        .ok_or(PhoneInvalid)?
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
        .collect();

    let shaped = (8..=15).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !digits.starts_with('0');
    if shaped {
        Ok(format!("+{digits}"))
    } else {
        Err(PhoneInvalid)
    }
}

/// Normalise and vet a CNAME target.
pub fn check_custom_domain(raw: &str) -> Result<String, HandleInvalid> {
    let d = raw
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if d.len() < 4 || d.len() > 253 || !d.contains('.') {
        return Err(HandleInvalid::DomainShape);
    }
    if d.starts_with(['.', '-']) || d.ends_with(['.', '-']) || d.contains("..") {
        return Err(HandleInvalid::DomainShape);
    }
    if !d
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return Err(HandleInvalid::DomainShape);
    }
    if RESERVED_DOMAIN_SUFFIXES
        .iter()
        .any(|r| d == *r || d.ends_with(&format!(".{r}")))
    {
        return Err(HandleInvalid::DomainReserved(d));
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn vendor() -> Vendor {
        Vendor::new(Uuid::new_v4(), Vertical::Restaurant, "Kuya's Silog House".into(),
                    "123 Mabini St".into(), 14.5995, 120.9842)
    }

    #[test]
    fn a_new_vendor_starts_onboarding_and_is_not_orderable() {
        let v = vendor();
        assert_eq!(v.status, VendorStatus::Onboarding);
        assert!(!v.is_orderable());
    }

    /// The gate the onboarding flow relies on. An applied-but-unapproved store
    /// must not be searchable, proposable by an agent, or orderable — if
    /// `Onboarding` were orderable, "apply" would be "go live".
    #[test]
    fn an_applied_but_unapproved_store_cannot_be_ordered_from() {
        let v = vendor();
        assert_eq!(v.status, VendorStatus::Onboarding);
        assert!(!v.is_orderable(), "applying is not approval");
    }

    #[test]
    fn only_an_active_vendor_is_orderable() {
        let mut v = vendor();
        v.activate();
        assert!(v.is_orderable());
        v.pause();
        assert!(!v.is_orderable());
    }

    /// Commission is the Partner's revenue leg. Basis-point maths must round
    /// down so the platform never over-charges a vendor by a rounding cent.
    #[test]
    fn commission_rounds_down_in_the_vendors_favour() {
        let mut v = vendor();
        v.commission_bps = 1500; // 15%

        assert_eq!(v.commission_on(10_000), 1_500);
        // 999 * 0.15 = 149.85 → 149, not 150
        assert_eq!(v.commission_on(999), 149);
    }

    #[test]
    fn payout_is_the_subtotal_less_commission() {
        let mut v = vendor();
        v.commission_bps = 1500;
        assert_eq!(v.payout_on(10_000), 8_500);
        assert_eq!(v.commission_on(10_000) + v.payout_on(10_000), 10_000,
                   "commission and payout must always sum to the subtotal");
    }

    #[test]
    fn zero_commission_pays_out_the_whole_subtotal() {
        let mut v = vendor();
        v.commission_bps = 0;
        assert_eq!(v.payout_on(12_345), 12_345);
    }
}
