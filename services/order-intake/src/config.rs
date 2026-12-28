use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub kafka: KafkaConfig,
    #[serde(default)]
    pub geocoder: GeocoderConfig,
    #[serde(default)]
    pub mapbox: MapboxConfig,
    /// Cancellation fee policy. Every rate defaults to 0 bps, so a deployment
    /// without `CANCELLATION_POLICY__*` set charges nothing on cancel.
    #[serde(default)]
    pub cancellation_policy: crate::domain::value_objects::cancellation_policy::CancellationPolicy,
    /// Base URL of the payments service. Part of the optional "pay online
    /// at booking" capability, together with `quote_token_secret` and
    /// `app.public_base_url` — see the doc comment on `payment_config()`
    /// below for why these three are treated as one all-or-nothing unit
    /// rather than three independent switches. `#[serde(default)]` because,
    /// per serde's derive rules, a struct field of type `Option<T>` is
    /// already treated as `None` when its key is absent from the input —
    /// verified for this exact shape in payments'
    /// `config::config_tests::load_succeeds_with_network_international_
    /// entirely_unset` (`services/payments/src/config.rs`) — but kept here
    /// too so "absent ⇒ None" is visible at the field declaration.
    #[serde(default)]
    pub payments: Option<PaymentsConfig>,
    /// Mesh-internal base URL for the carrier service, e.g. `http://carrier:8010`,
    /// set via SERVICES__CARRIER_URL. Needed to price a consumer move off a
    /// carrier rate card. When unset, a move quote returns 503 rather than
    /// falling back to the parcel tariff - a sofa is not a parcel, and a wrong
    /// price is worse than an honest "not configured".
    #[serde(default)]
    pub services: ServicesConfig,
    /// Optional accessorial rate card (helper, assembly, haul-away, carbon
    /// offset). Each entry is independently optional: an unset accessorial is
    /// simply not offered, and a quote that requests it is a 422 rather than a
    /// silent zero. Unlike `payments` these are deliberately NOT bundled -- a
    /// market offering haul-away but not assembly is ordinary, whereas two of
    /// three payment fields is always a misconfiguration.
    #[serde(default)]
    pub accessorials: AccessorialsConfig,
    /// Whole-home moving rates, `HOME_MOVE__*` (e.g. `HOME_MOVE__TRIP_CENTS`).
    /// Absent, every rate is zero and home moves are refused.
    #[serde(default)]
    pub home_move: crate::domain::value_objects::home_move::HomeRates,
    /// HMAC-SHA256 signing secret for short-TTL quote tokens
    /// (`domain::value_objects::quote_token`). A top-level field, so it is
    /// read from the env var QUOTE_TOKEN_SECRET directly — no `__` prefix,
    /// since the `__` separator only applies between nested struct fields
    /// (e.g. `database.url` -> DATABASE__URL).
    ///
    /// Optional, together with `payments` and `app.public_base_url`: online
    /// card payment at booking is an additive capability on top of order
    /// intake's core job (create/track/cancel a shipment) — a deployment
    /// with no payment config must still boot and take cash bookings.
    #[serde(default)]
    pub quote_token_secret: Option<String>,
    /// `BOX_CARD_TENANTS`: comma-separated ids of the companies whose customers
    /// may pay a box order by card. Empty means none.
    #[serde(default)]
    pub box_card_tenants: Option<String>,
    /// Delivery-deadline settings, `SLA__*`.
    #[serde(default)]
    pub sla: SlaConfig,
}

/// `SLA__UTC_OFFSET_HOURS` (default 8) is the fixed offset whose midnight ends an
/// SLA day; `SLA__SWEEP_SECS` (default 300) is the breach sweep interval.
#[derive(Debug, Deserialize, Clone)]
pub struct SlaConfig {
    #[serde(default = "default_sla_offset_hours")]
    pub utc_offset_hours: i32,
    #[serde(default = "default_sla_sweep_secs")]
    pub sweep_secs: u64,
}

fn default_sla_offset_hours() -> i32 { 8 }
fn default_sla_sweep_secs() -> u64 { 300 }

impl Default for SlaConfig {
    fn default() -> Self {
        Self { utc_offset_hours: default_sla_offset_hours(), sweep_secs: default_sla_sweep_secs() }
    }
}

impl SlaConfig {
    /// The configured offset; an out-of-range value falls back to +08:00.
    pub fn offset(&self) -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(self.utc_offset_hours.saturating_mul(3600))
            .or_else(|| chrono::FixedOffset::east_opt(8 * 3600))
            .unwrap_or_else(|| chrono::Offset::fix(&chrono::Utc))
    }
}

/// The three fields required for the "pay online at booking" capability,
/// bundled so a caller can never observe two of the three configured and
/// the third missing. Returned by `Config::payment_config()`.
#[derive(Debug)]
pub struct PaymentConfig {
    pub payments_url: String,
    pub quote_token_secret: String,
    pub public_base_url: String,
}

impl Config {
    /// The ids in `BOX_CARD_TENANTS`. One that is not an id is logged and left out.
    pub fn box_card_tenant_ids(&self) -> std::collections::HashSet<uuid::Uuid> {
        parse_tenant_ids(self.box_card_tenants.as_deref().unwrap_or_default())
    }

    /// All three of `payments.url`, `quote_token_secret`, and
    /// `app.public_base_url` present ⇒ online payment is enabled; any one
    /// missing ⇒ disabled. Deliberately not "whichever are set, use those" —
    /// a deployment that set `quote_token_secret` but forgot
    /// `app.public_base_url` must not silently mint a quote it can never
    /// turn into a valid checkout return link. Returns the missing env var
    /// names (for the startup WARN) when disabled.
    pub fn payment_config(&self) -> Result<PaymentConfig, Vec<&'static str>> {
        let mut missing = Vec::new();
        if self.payments.is_none() {
            missing.push("PAYMENTS__URL");
        }
        if self.quote_token_secret.is_none() {
            missing.push("QUOTE_TOKEN_SECRET");
        }
        if self.app.public_base_url.is_none() {
            missing.push("APP__PUBLIC_BASE_URL");
        }
        match (&self.payments, &self.quote_token_secret, &self.app.public_base_url) {
            (Some(payments), Some(secret), Some(base_url)) => Ok(PaymentConfig {
                payments_url: payments.url.clone(),
                quote_token_secret: secret.clone(),
                public_base_url: base_url.clone(),
            }),
            _ => Err(missing),
        }
    }
}

fn parse_tenant_ids(list: &str) -> std::collections::HashSet<uuid::Uuid> {
    list.split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .filter_map(|id| {
            uuid::Uuid::parse_str(id)
                .map_err(|_| tracing::warn!(entry = %id, "BOX_CARD_TENANTS: not a tenant id, skipped"))
                .ok()
        })
        .collect()
}

#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub env: String,
    /// Comma-separated list of allowed CORS origins.
    /// e.g. APP__CORS_ORIGINS=https://os.cargomarket.net,https://admin.cargomarket.net
    #[serde(default)]
    pub cors_origins: Option<String>,
    /// Base URL a merchant/customer is redirected back to after completing
    /// (or abandoning) a hosted checkout for a payment-gated shipment —
    /// passed to the payments service as the gateway `return_url`.
    /// e.g. APP__PUBLIC_BASE_URL=https://os.cargomarket.net
    ///
    /// Optional, together with `payments` and `quote_token_secret` on
    /// `Config` — see `Config::payment_config()`. An unset base URL alone
    /// must not crash-loop order-intake; it disables online payment only.
    #[serde(default)]
    pub public_base_url: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
}

#[derive(Debug, Deserialize, Clone)]
pub struct RedisConfig {
    pub url: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct KafkaConfig {
    pub brokers: String,
    pub group_id: String,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct ServicesConfig {
    /// Mesh-internal carrier base URL. `SERVICES__CARRIER_URL`.
    #[serde(default)]
    pub carrier_url: Option<String>,
    /// Mesh-internal promotions base URL. `SERVICES__PROMOTIONS_URL`. Unset,
    /// quotes carry no discount and one that asked for a code says so.
    #[serde(default)]
    pub promotions_url: Option<String>,
    /// Mesh-internal driver-ops. `SERVICES__DRIVER_OPS_URL`. The home-move
    /// calendar asks it how many teams each date has; unset, windows are
    /// offered without a capacity check (and say so).
    #[serde(default)]
    pub driver_ops_url: Option<String>,
    /// Mesh-internal dispatch. `SERVICES__DISPATCH_URL`. The lead who
    /// reserved a home move, for the customer's "Team {lead}" line.
    #[serde(default)]
    pub dispatch_url: Option<String>,
    /// Mesh-internal pod. `SERVICES__POD_URL`. The media store behind a
    /// home move's survey photos; unset, photos list without pictures.
    #[serde(default)]
    pub pod_url: Option<String>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct AccessorialsConfig {
    #[serde(default)] pub helper:        Option<AccessorialRate>,
    #[serde(default)] pub assembly:      Option<AccessorialRate>,
    #[serde(default)] pub haulaway:      Option<AccessorialRate>,
    #[serde(default)] pub carbon_offset: Option<AccessorialRate>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AccessorialRate {
    /// What the customer is billed, in minor units of the tenant's own currency.
    /// Never converted. A promotion discounts this column and only this column.
    /// Env: `ACCESSORIALS__<CODE>__BILLED_CENTS`.
    pub billed_cents: i64,
    /// What settlement pays the mover for performing it. Promotions never read
    /// or change this: a consumer discount comes out of platform margin, never
    /// out of the driver's fee. Env: `ACCESSORIALS__<CODE>__PAID_CENTS`.
    pub paid_cents: i64,
    /// `PHP`, `AED`. Must match the tenant's JWT currency claim or the quote is
    /// refused, so a misconfigured market cannot underbill.
    pub currency: String,
    /// `booking` (once) or `stair_flight` (multiplied by the stated count).
    #[serde(default)] pub basis: AccessorialBasis,
    /// Cap on a multiplied basis. `helper` without one lets a caller state 400
    /// flights.
    #[serde(default)] pub max_units: Option<u16>,
}

#[derive(Debug, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AccessorialBasis {
    #[default] Booking,
    StairFlight,
}

impl AccessorialsConfig {
    pub fn lookup(&self, code: &str) -> Option<&AccessorialRate> {
        match code {
            "helper"        => self.helper.as_ref(),
            "assembly"      => self.assembly.as_ref(),
            "haulaway"      => self.haulaway.as_ref(),
            "carbon_offset" => self.carbon_offset.as_ref(),
            // `threshold` is deliberately absent: it is a promise about where the
            // driver puts the item, not a charge, so it has no config entry and
            // a request for it is a misuse of the endpoint.
            _ => None,
        }
    }

    /// Every configured accessorial, for `GET /v1/accessorials`.
    pub fn offered(&self) -> Vec<(&'static str, &AccessorialRate)> {
        [
            ("helper",        self.helper.as_ref()),
            ("assembly",      self.assembly.as_ref()),
            ("haulaway",      self.haulaway.as_ref()),
            ("carbon_offset", self.carbon_offset.as_ref()),
        ]
        .into_iter()
        .filter_map(|(code, rate)| rate.map(|r| (code, r)))
        .collect()
    }

    /// Refuse a card that pays the mover more than the customer is billed, or
    /// carries a negative amount. Either loses money on every job. Called at
    /// startup so a bad card stops the deploy instead of every quote.
    pub fn validate(&self) -> Result<(), String> {
        let bad: Vec<&str> = self
            .offered()
            .into_iter()
            .filter(|(_, r)| r.billed_cents < 0 || r.paid_cents < 0 || r.paid_cents > r.billed_cents)
            .map(|(code, _)| code)
            .collect();
        if bad.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "accessorial rate card pays more than it bills, or is negative, for: {}",
                bad.join(", ")
            ))
        }
    }
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct GeocoderConfig {
    /// Public Mapbox token (pk.*) with Geocoding scope. Set via
    /// GEOCODER__MAPBOX_ACCESS_TOKEN. When empty, the service falls back to
    /// PassthroughNormalizer and shipments are created with coordinates: None.
    #[serde(default)]
    pub mapbox_access_token: Option<String>,
}

/// Mapbox geocoding options: `MAPBOX__PERMANENT_GEOCODING` (default false).
///
/// `permanent=true` is Mapbox's separately-priced mode that licenses storing
/// results. Until that is decided a forward geocode is sent without it, and
/// only the quality and source are stored, never the provider's place id or
/// confidence.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct MapboxConfig {
    #[serde(default)]
    pub permanent_geocoding: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct PaymentsConfig {
    /// Base URL of the payments service, e.g. http://payments:8012
    pub url: String,
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        config::Config::builder()
            .add_source(config::Environment::default().separator("__"))
            .build()?
            .try_deserialize()
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    /// The load-bearing regression test for this change: a fresh
    /// order-intake deployment with `PAYMENTS__URL`, `QUOTE_TOKEN_SECRET`,
    /// and `APP__PUBLIC_BASE_URL` all unset must still boot — this
    /// reproduces the exact crash-loop being fixed (`Config::load()`
    /// erroring out of `bootstrap::run()` before `axum::serve` ever binds,
    /// taking shipment creation/tracking/cancellation down with it, none of
    /// which have anything to do with online card payment).
    ///
    /// One `#[test]` fn, not several: every assertion here mutates
    /// process-wide env, and separate `#[test]` fns would race each other
    /// under `cargo test`'s default parallelism — same reasoning as
    /// `services/identity/.../auth_service.rs::dev_otp_gate_tests` and
    /// payments' identical `config_tests` module
    /// (`services/payments/src/config.rs`).
    #[test]
    fn load_succeeds_with_the_payment_capability_entirely_unset() {
        // SAFETY: single-threaded within this test; nothing else in this
        // crate's test binary reads or writes these env vars.
        unsafe {
            std::env::set_var("APP__HOST", "0.0.0.0");
            std::env::set_var("APP__PORT", "8004");
            std::env::set_var("APP__ENV", "test");
            std::env::set_var("DATABASE__URL", "postgres://user:pass@localhost:5432/db");
            std::env::set_var("DATABASE__MAX_CONNECTIONS", "5");
            std::env::set_var("REDIS__URL", "redis://localhost:6379");
            std::env::set_var("KAFKA__BROKERS", "localhost:9092");
            std::env::set_var("KAFKA__GROUP_ID", "order-intake-test");
            std::env::remove_var("PAYMENTS__URL");
            std::env::remove_var("QUOTE_TOKEN_SECRET");
            std::env::remove_var("APP__PUBLIC_BASE_URL");
            std::env::remove_var("APP__CORS_ORIGINS");
            std::env::remove_var("GEOCODER__MAPBOX_ACCESS_TOKEN");
            std::env::remove_var("MAPBOX__PERMANENT_GEOCODING");
        }

        let result = Config::load();

        // Clean up before asserting, so a failed assertion never leaves
        // process-wide env mutated for whatever test runs next.
        unsafe {
            std::env::remove_var("APP__HOST");
            std::env::remove_var("APP__PORT");
            std::env::remove_var("APP__ENV");
            std::env::remove_var("DATABASE__URL");
            std::env::remove_var("DATABASE__MAX_CONNECTIONS");
            std::env::remove_var("REDIS__URL");
            std::env::remove_var("KAFKA__BROKERS");
            std::env::remove_var("KAFKA__GROUP_ID");
        }

        let cfg = result.expect(
            "Config::load() must succeed with PAYMENTS__URL, QUOTE_TOKEN_SECRET, and \
             APP__PUBLIC_BASE_URL all unset — before this change this errored with \
             \"missing field\" and crash-looped the whole service",
        );
        assert!(cfg.payments.is_none());
        assert!(cfg.quote_token_secret.is_none());
        assert!(cfg.app.public_base_url.is_none());
        assert!(!cfg.mapbox.permanent_geocoding, "permanent geocoding is off unless asked for");

        let missing = cfg.payment_config().expect_err(
            "payment_config() must report the capability disabled, not fabricate a config",
        );
        assert_eq!(
            missing,
            vec!["PAYMENTS__URL", "QUOTE_TOKEN_SECRET", "APP__PUBLIC_BASE_URL"],
            "all three must be named as missing so the startup WARN is accurate",
        );
    }

    /// The "no inconsistent half-enabled state" guarantee `payment_config()`
    /// exists for: two of the three set is still disabled, not a broken
    /// partial capability.
    #[test]
    fn payment_config_is_disabled_when_only_some_of_the_three_fields_are_set() {
        let cfg = Config {
            services: ServicesConfig::default(),
            accessorials: AccessorialsConfig::default(),
            home_move: Default::default(),
            cancellation_policy: Default::default(),
            app: AppConfig {
                host: "0.0.0.0".into(),
                port: 8004,
                env: "test".into(),
                cors_origins: None,
                public_base_url: Some("https://portal.test.local".into()),
            },
            database: DatabaseConfig { url: "postgres://x".into(), max_connections: 5 },
            redis: RedisConfig { url: "redis://x".into() },
            kafka: KafkaConfig { brokers: "x".into(), group_id: "x".into() },
            geocoder: GeocoderConfig::default(),
            mapbox: MapboxConfig::default(),
            payments: Some(PaymentsConfig { url: "http://payments:8012".into() }),
            // quote_token_secret deliberately missing — two of three set.
            quote_token_secret: None,
            box_card_tenants: None,
            sla: Default::default(),
        };

        let missing = cfg.payment_config().expect_err("two of three set must still be disabled");
        assert_eq!(missing, vec!["QUOTE_TOKEN_SECRET"]);
    }

    #[test]
    fn box_card_tenants_are_read_from_a_list_and_bad_entries_left_out() {
        let (a, b) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        assert_eq!(parse_tenant_ids(&format!(" {a}, nonsense,,{b} ")), [a, b].into());
        assert!(parse_tenant_ids("").is_empty());
    }

    /// The enabled case: all three present yields a usable `PaymentConfig`.
    #[test]
    fn payment_config_is_enabled_when_all_three_fields_are_set() {
        let cfg = Config {
            services: ServicesConfig::default(),
            accessorials: AccessorialsConfig::default(),
            home_move: Default::default(),
            cancellation_policy: Default::default(),
            app: AppConfig {
                host: "0.0.0.0".into(),
                port: 8004,
                env: "test".into(),
                cors_origins: None,
                public_base_url: Some("https://portal.test.local".into()),
            },
            database: DatabaseConfig { url: "postgres://x".into(), max_connections: 5 },
            redis: RedisConfig { url: "redis://x".into() },
            kafka: KafkaConfig { brokers: "x".into(), group_id: "x".into() },
            geocoder: GeocoderConfig::default(),
            mapbox: MapboxConfig::default(),
            payments: Some(PaymentsConfig { url: "http://payments:8012".into() }),
            quote_token_secret: Some("shh".into()),
            box_card_tenants: None,
            sla: Default::default(),
        };

        let enabled = cfg.payment_config().expect("all three set must enable the capability");
        assert_eq!(enabled.payments_url, "http://payments:8012");
        assert_eq!(enabled.quote_token_secret, "shh");
        assert_eq!(enabled.public_base_url, "https://portal.test.local");
    }
}
