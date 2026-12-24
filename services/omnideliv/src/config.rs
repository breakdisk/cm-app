use serde::Deserialize;

use crate::domain::entities::Tariff;

#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub env:  String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    pub url:             String,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
}

fn default_max_connections() -> u32 { 10 }

#[derive(Debug, Clone, Deserialize)]
pub struct KafkaConfig {
    pub brokers: String,
}

/// Object storage for product photos.
///
/// Every field defaults to empty so an environment that has not configured
/// storage still boots — `PhotoStorage::new` refuses, the upload route reports
/// itself unconfigured, and catalogs keep serving. Photos are an addition to
/// OmniDeliv, not a precondition for it.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct StorageConfig {
    /// e.g. `http://minio:9000`. Empty disables photo storage.
    #[serde(default)]
    pub endpoint:   String,
    #[serde(default)]
    pub bucket:     String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub region:     Option<String>,
    /// MinIO needs path-style; virtual-hosted addressing resolves
    /// `bucket.minio:9000`, which has no DNS entry.
    #[serde(default = "default_true")]
    pub force_path_style: bool,
}

fn default_true() -> bool { true }

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub app:      AppConfig,
    pub database: DatabaseConfig,
    pub kafka:    KafkaConfig,
    /// Absent env vars must still deserialize — see StorageConfig.
    #[serde(default)]
    pub storage:  StorageConfig,

    /// How old a vendor-declared availability flag may be before the catalog
    /// stops treating it as trustworthy. Drives defensive substitution — see
    /// `Availability::confidence`.
    #[serde(default = "default_stock_freshness_mins")]
    pub stock_freshness_mins: i64,

    /// How long a scanned table session stays valid.
    ///
    /// Minutes, not hours. The credential that mints it is printed on vinyl in
    /// a public room, so the blast radius of a photographed code is bounded
    /// mostly by how quickly what it mints stops working. Long enough for a
    /// meal, short enough that a code photographed at lunch is useless by
    /// dinner.
    #[serde(default = "default_table_session_mins")]
    pub table_session_mins: i64,

    /// How many sessions one table may START within
    /// `table_session_cap_window_mins`.
    ///
    /// A four-top does not need fifty. Without a cap, one photographed code is
    /// an unbounded session factory. Above one so a table of friends can each
    /// order from their own phone, which is the normal case this exists for.
    #[serde(default = "default_table_session_cap")]
    pub table_session_cap: i64,

    /// The window the cap counts over. It used to count live sessions, which
    /// last `table_session_mins`; nothing else ended one, so a busy table
    /// filled up and refused every scan until the oldest expired.
    #[serde(default = "default_table_session_cap_window_mins")]
    pub table_session_cap_window_mins: i64,

    /// Base URL the printed QR code points at, e.g. `https://eat.example.com`.
    /// The code encodes `{base}/t/{token}`.
    #[serde(default = "default_table_scan_base_url")]
    pub table_scan_base_url: String,

    /// field-ops, the platform tier that owns couriers. Checkout offers every
    /// placed order to it.
    #[serde(default = "default_field_ops_url")]
    pub field_ops_url: String,

    /// `services/payments`, for `PaymentMethod::Online`'s authorize-then-
    /// capture-or-void checkout. Unlike `field_ops_url`, a deployment with
    /// this misconfigured still boots and still takes COD orders — only
    /// `Online` checkout fails, and it fails loudly per-request rather than
    /// at startup.
    #[serde(default = "default_payments_url")]
    pub payments_url: String,

    /// Whether to offer paying online at all.
    ///
    /// **Off by default, and deliberately.** `Online` checkout reaches a real
    /// payment gateway, and a deployment whose gateway credentials are absent
    /// or placeholder produces a "Pay now" button that fails every single time
    /// — which is worse than no button, because the customer has no way to know
    /// the difference between "this is broken" and "I did something wrong".
    ///
    /// A sandbox run against Network International on 2026-09-04 returned
    /// `401 invalid_token` with the outlet reference literally set to
    /// `sandbox-outlet-ref`: the credentials on that deployment were
    /// placeholders. Turn this on once a real gateway answers.
    #[serde(default)]
    pub online_payment_enabled: bool,

    /// Whether a foodcourt table where only some stalls accepted may be
    /// charged for just those stalls: a capture below the authorization.
    ///
    /// **Off by default.** Network International's handling of a capture
    /// below the authorized amount, and of the remainder, has never been
    /// verified on this platform (`scripts/ni-sandbox-verify.py`,
    /// `NI_VERIFY_CAPTURE`). While it is off such a table's hold is left
    /// untouched and logged for ops. A standalone restaurant, which only ever
    /// captures in full or voids, is unaffected either way.
    #[serde(default)]
    pub dine_in_partial_capture_enabled: bool,

    /// The currency every `Online` authorization is opened in. One value for
    /// the whole service: OmniDeliv has no multi-currency concept anywhere
    /// else in this crate (baskets, prices and fees are all bare cents with
    /// no currency tag), so this is the one place that needs one.
    #[serde(default = "default_payment_currency")]
    pub payment_currency: String,

    /// Base URL the customer's browser/WebView is redirected to after
    /// completing (or abandoning) the hosted checkout page. The default is a
    /// placeholder — every real deployment must override this with its own
    /// public-facing URL.
    #[serde(default = "default_payment_return_url_base")]
    pub payment_return_url_base: String,

    /// How long an `Online` order may sit `Authorized` with no courier before
    /// its hold is voided and the order cancelled. NI's own docs describe an
    /// authorization void as same-day only, so this must stay well inside a
    /// day. 30 minutes mirrors `services/payments`' own hosted-checkout
    /// session TTL (`payment_intent_service::INTENT_TTL`) — long enough that
    /// a courier search genuinely has time to work, short enough to leave
    /// many hours of margin before NI's own same-day cutoff.
    #[serde(default = "default_online_no_courier_timeout_mins")]
    pub online_no_courier_timeout_mins: i64,

    /// What a courier is paid when they claimed a job and the delivery then
    /// failed, as basis points of the trip pay (R5). Sent on every field-ops
    /// offer as `attempt_fee_cents = courier_trip_cents * bps / 10_000`.
    ///
    /// **Default 5000 (50%) is a business number that needs sign-off**, not an
    /// engineering one.
    #[serde(default = "default_failed_attempt_fee_bps")]
    pub failed_attempt_fee_bps: i64,

    /// How much of a captured payment a failed delivery refunds (R4). `full` is
    /// the only value accepted: a reason-dependent partial policy is a business
    /// decision nobody has made, and boot refuses any other value rather than
    /// guess at it on real money.
    #[serde(default = "default_failed_delivery_refund_policy")]
    pub failed_delivery_refund_policy: String,

    /// The customer's whole wait on Screen B before the mesh gives up, shared
    /// across specialists. Tunable without a rebuild because the right value
    /// depends on the model and the load, and the first live run showed the
    /// compiled-in default was an order of magnitude too small.
    #[serde(default = "default_mesh_deadline_secs")]
    pub mesh_deadline_secs: u64,

    /// What the customer pays for delivery, and per extra store. Read by both
    /// the storefront answer and checkout, so the two cannot differ.
    #[serde(default = "default_delivery_fee_cents")]
    pub delivery_fee_cents: i64,
    #[serde(default = "default_delivery_fee_extra_stop_cents")]
    pub delivery_fee_extra_stop_cents: i64,

    /// What the courier earns for the trip, and per extra store.
    #[serde(default = "default_courier_trip_cents")]
    pub courier_trip_cents: i64,
    #[serde(default = "default_courier_trip_extra_stop_cents")]
    pub courier_trip_extra_stop_cents: i64,

    /// How far from a store a delivery may go, straight line.
    #[serde(default = "default_max_delivery_km")]
    pub max_delivery_km: f64,

    pub claude_api_key: String,
    #[serde(default = "default_claude_model")]
    pub claude_model: String,
    /// 8192 rather than ai-layer's 4096: mesh specialists emit structured
    /// proposals with several lines plus reasoning, and a tighter cap risks
    /// truncating a proposal mid-array — which the runner reads as unparseable
    /// and degrades, turning a token limit into a missing vertical.
    #[serde(default = "default_claude_max_tokens")]
    pub claude_max_tokens: u32,
}

fn default_delivery_fee_cents() -> i64 { Tariff::default().fee_cents }
fn default_delivery_fee_extra_stop_cents() -> i64 { Tariff::default().fee_extra_stop_cents }
fn default_courier_trip_cents() -> i64 { Tariff::default().courier_cents }
fn default_courier_trip_extra_stop_cents() -> i64 { Tariff::default().courier_extra_stop_cents }
fn default_max_delivery_km() -> f64 { DEFAULT_MAX_DELIVERY_KM }

pub const DEFAULT_MAX_DELIVERY_KM: f64 = 10.0;

fn default_field_ops_url() -> String { "http://field-ops:8090".to_string() }
fn default_payments_url() -> String { "http://payments:8012".to_string() }
fn default_payment_currency() -> String { "AED".to_string() }
fn default_payment_return_url_base() -> String {
    "https://app.omnideliv.example/payment/return".to_string()
}
fn default_online_no_courier_timeout_mins() -> i64 { 30 }
fn default_failed_attempt_fee_bps() -> i64 { 5_000 }
fn default_failed_delivery_refund_policy() -> String { "full".to_string() }

fn default_mesh_deadline_secs() -> u64 { 45 }
fn default_claude_model() -> String { "claude-opus-4-6".to_string() }
fn default_claude_max_tokens() -> u32 { 8192 }

fn default_stock_freshness_mins() -> i64 { 30 }

fn default_table_session_mins() -> i64 { 120 }
fn default_table_session_cap() -> i64 { 8 }
fn default_table_session_cap_window_mins() -> i64 { 30 }
/// The landing app's dev origin, because that app serves `/t/:token`.
///
/// Deliberately a localhost default. The previous one --
/// `https://order.cargomarket.net` -- was a host that **does not resolve at
/// all**, which is the worst shape a default can take: it looks configured, so
/// nobody sets the variable, and every printed QR encodes a URL a phone cannot
/// even reach. A localhost default is correct in dev and obviously wrong the
/// moment it appears on a sticker, which is the failure you want.
///
/// Production sets `TABLE_SCAN_BASE_URL` in `docker-compose.yml`.
fn default_table_scan_base_url() -> String { "http://localhost:3004".to_string() }

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        let c = config::Config::builder()
            .set_default("app.env", "development")?
            .set_default("app.port", 8091)?
            .add_source(config::Environment::default().separator("__"))
            .build()?;
        let cfg: Self = c.try_deserialize()?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn tariff(&self) -> Tariff {
        Tariff {
            fee_cents:                self.delivery_fee_cents,
            fee_extra_stop_cents:     self.delivery_fee_extra_stop_cents,
            courier_cents:            self.courier_trip_cents,
            courier_extra_stop_cents: self.courier_trip_extra_stop_cents,
        }
    }

    /// Refuses values that would misbehave with money rather than discovering
    /// it on the first failed delivery.
    pub fn validate(&self) -> anyhow::Result<()> {
        if !(0..=10_000).contains(&self.failed_attempt_fee_bps) {
            anyhow::bail!(
                "FAILED_ATTEMPT_FEE_BPS must be between 0 and 10000, got {}",
                self.failed_attempt_fee_bps
            );
        }
        crate::application::services::order_refunds::RefundPolicy::parse(
            &self.failed_delivery_refund_policy,
        )?;
        for (name, cents) in [
            ("DELIVERY_FEE_CENTS", self.delivery_fee_cents),
            ("DELIVERY_FEE_EXTRA_STOP_CENTS", self.delivery_fee_extra_stop_cents),
            ("COURIER_TRIP_CENTS", self.courier_trip_cents),
            ("COURIER_TRIP_EXTRA_STOP_CENTS", self.courier_trip_extra_stop_cents),
        ] {
            if cents < 0 {
                anyhow::bail!("{name} cannot be negative, got {cents}");
            }
        }
        if !self.max_delivery_km.is_finite() || self.max_delivery_km <= 0.0 {
            anyhow::bail!("MAX_DELIVERY_KM must be above 0, got {}", self.max_delivery_km);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(bps: i64, policy: &str) -> Config {
        serde_json::from_value(serde_json::json!({
            "app": { "env": "test", "port": 1 },
            "database": { "url": "postgres://x" },
            "kafka": { "brokers": "x" },
            "claude_api_key": "k",
            "failed_attempt_fee_bps": bps,
            "failed_delivery_refund_policy": policy,
        })).expect("config deserializes")
    }

    #[test]
    fn the_defaults_are_half_the_trip_and_a_full_refund() {
        let c: Config = serde_json::from_value(serde_json::json!({
            "app": { "env": "test", "port": 1 },
            "database": { "url": "postgres://x" },
            "kafka": { "brokers": "x" },
            "claude_api_key": "k",
        })).unwrap();
        assert_eq!(c.failed_attempt_fee_bps, 5_000);
        assert_eq!(c.failed_delivery_refund_policy, "full");
        c.validate().unwrap();
    }

    #[test]
    fn the_tariff_defaults_and_refuses_nonsense() {
        let c = cfg(5_000, "full");
        assert_eq!(c.tariff(), Tariff::default());
        assert_eq!(c.max_delivery_km, 10.0);

        let mut negative = c.clone();
        negative.courier_trip_extra_stop_cents = -1;
        assert!(negative.validate().is_err());

        for km in [0.0, -1.0, f64::NAN] {
            let mut bad = c.clone();
            bad.max_delivery_km = km;
            assert!(bad.validate().is_err(), "{km} is not a limit");
        }
    }

    #[test]
    fn only_a_full_refund_policy_boots() {
        cfg(5_000, "full").validate().unwrap();
        assert!(cfg(5_000, "partial").validate().is_err());
    }

    #[test]
    fn the_fee_rate_must_be_a_real_share() {
        cfg(0, "full").validate().unwrap();
        cfg(10_000, "full").validate().unwrap();
        assert!(cfg(-1, "full").validate().is_err());
        assert!(cfg(10_001, "full").validate().is_err());
    }
}
