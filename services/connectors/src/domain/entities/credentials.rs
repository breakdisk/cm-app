use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Shopify,
    Woocommerce,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Shopify      => "shopify",
            Platform::Woocommerce  => "woocommerce",
        }
    }

    /// Inherent `from_str` rather than `FromStr`: it is infallible-by-default
    /// (unknown input maps to a variant rather than erroring), which is not
    /// the contract `FromStr` implies.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "shopify"     => Some(Platform::Shopify),
            "woocommerce" => Some(Platform::Woocommerce),
            _             => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConnectorCredentials {
    pub id:             Uuid,
    pub tenant_id:      Uuid,
    pub merchant_id:    Uuid,
    pub tenant_slug:    String,
    pub platform:       Platform,
    pub webhook_secret: String,
    pub config:         serde_json::Value,
    pub is_active:      bool,
    /// When the scheduled sweep last claimed this connection. `None` means it
    /// never has — which is not the same as "synced long ago", and is the state
    /// a merchant most needs to see: credentials accepted, nothing pulled yet.
    pub last_synced_at: Option<DateTime<Utc>>,
    /// How often the sweep is meant to claim it, so the console can say whether
    /// a gap is overdue rather than just old. `None` is a real state, not a
    /// missing value: the sweep skips rows where this is NULL, so the
    /// connection is manual-sync-only.
    pub sync_interval_mins: Option<i32>,
    pub created_at:     DateTime<Utc>,
}

/// Where a shop's parcels are picked up. Without it no order can be booked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickupAddress {
    pub line1:        String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line2:        Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barangay:     Option<String>,
    pub city:         String,
    pub province:     String,
    pub postal_code:  String,
    pub country_code: String,
}

impl PickupAddress {
    /// The first thing wrong with it, for the person who typed it.
    pub fn problem(&self) -> Option<&'static str> {
        let blank = |s: &str| s.trim().is_empty();
        if blank(&self.line1) {
            Some("Enter the street address.")
        } else if blank(&self.city) {
            Some("Enter the city.")
        } else if blank(&self.province) {
            Some("Enter the province or emirate.")
        } else if blank(&self.postal_code) {
            Some("Enter the postal code.")
        } else if self.country_code.len() != 2 || !self.country_code.bytes().all(|b| b.is_ascii_uppercase()) {
            Some("Enter the country as two capital letters, such as PH or AE.")
        } else {
            None
        }
    }
}

impl ConnectorCredentials {
    // ── Config accessors ────────────────────────────────────────────────────

    fn config_str(&self, key: &str) -> Option<&str> {
        self.config.get(key)?.as_str()
    }

    pub fn shopify_shop_domain(&self) -> Option<&str> {
        self.config_str("shop_domain")
    }

    pub fn shopify_admin_token(&self) -> Option<&str> {
        self.config_str("admin_api_token")
    }

    pub fn woo_store_url(&self) -> Option<&str> {
        self.config_str("store_url")
    }

    pub fn woo_consumer_key(&self) -> Option<&str> {
        self.config_str("consumer_key")
    }

    pub fn woo_consumer_secret(&self) -> Option<&str> {
        self.config_str("consumer_secret")
    }

    /// Which OmniDeliv store this shop's catalog syncs into.
    ///
    /// Config rather than derived, because there is no derivation available: a
    /// connector is keyed on (tenant, merchant, platform) and an OmniDeliv
    /// vendor is a storefront, and the two are separate objects a person has to
    /// associate. Absent means this merchant has a Shopify connection for
    /// orders but no storefront to sync a menu into, which is the normal state
    /// for a parcel merchant and not an error.
    pub fn omnideliv_vendor_id(&self) -> Option<uuid::Uuid> {
        self.config_str("omnideliv_vendor_id")
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
    }

    pub fn default_service_type(&self) -> &str {
        self.config_str("default_service_type").unwrap_or("standard")
    }

    pub fn default_weight_grams(&self) -> u32 {
        self.config
            .get("default_weight_grams")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .unwrap_or(500)
    }

    /// Shopify gateway names that should be treated as COD.
    /// Defaults to ["cash_on_delivery", "manual"] if not configured.
    pub fn shopify_cod_gateways(&self) -> Vec<&str> {
        match self.config.get("cod_gateways").and_then(|v| v.as_array()) {
            Some(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
            None      => vec!["cash_on_delivery", "manual"],
        }
    }

    /// WooCommerce payment_method slugs that should be treated as COD.
    /// Defaults to ["cod"] if not configured.
    pub fn woo_cod_payment_methods(&self) -> Vec<&str> {
        match self.config.get("cod_payment_methods").and_then(|v| v.as_array()) {
            Some(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
            None      => vec!["cod"],
        }
    }

    /// Derive the 3-char AWB tenant code from the stored tenant_slug.
    /// Mirrors the algorithm in order-intake's HTTP handler.
    pub fn derive_tenant_code(&self) -> String {
        self.tenant_slug
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() && *c != 'O' && *c != 'I')
            .take(3)
            .collect::<String>()
            .to_uppercase()
    }

    /// Which shop this connection is, written one way however it was typed.
    pub fn shop(&self) -> String {
        let address = match self.platform {
            Platform::Shopify => self.shopify_shop_domain(),
            Platform::Woocommerce => self.woo_store_url(),
        };
        let address = address.unwrap_or_default().trim().to_lowercase();
        let address = address.strip_prefix("https://").or(address.strip_prefix("http://")).unwrap_or(&address);
        address.trim_end_matches('/').to_owned()
    }

    /// Extract origin address config as an AddressInput-compatible map.
    pub fn origin_address(&self) -> Option<&serde_json::Value> {
        self.config.get("origin_address")
    }
}
