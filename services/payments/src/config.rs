use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub kafka: KafkaConfig,
    pub order_intake: OrderIntakeConfig,
    #[serde(default)]
    pub identity: IdentityConfig,
    #[serde(default)]
    pub subscription: SubscriptionConfig,
    /// Env prefix `PAYMENTS__` (e.g. `PAYMENTS__OVERDUE_SWEEP_SECS`).
    #[serde(default)]
    pub payments: PaymentsConfig,
    /// Network International (online card payment gateway) config. Optional:
    /// card payment is an additive capability layered on top of the core
    /// payments service (invoicing, COD, wallets, driver ledger, billing) —
    /// a deployment with no NI credentials set must still boot and serve
    /// everything else, not crash-loop on missing card-payment secrets.
    ///
    /// `#[serde(default)]` here turns out to be belt-and-suspenders, not
    /// load-bearing — verified empirically in
    /// `config_tests::load_succeeds_with_network_international_entirely_unset`
    /// below by temporarily deleting the attribute and re-running the test:
    /// it still passed. serde's derived `Deserialize` already special-cases
    /// `Option<T>` struct fields to default to `None` when the corresponding
    /// key is absent from the input, with no `#[serde(default)]` required —
    /// this is documented serde behavior, not something specific to the
    /// `config` crate's `Environment` source. `#[serde(default)]` is kept
    /// anyway so the "absent ⇒ None" contract is visible at the field
    /// declaration rather than relying on a reader already knowing that
    /// serde rule.
    ///
    /// A *partially* set NI config (e.g. `BASE_URL` set but `API_KEY` not)
    /// is a different case: `config`'s `Environment` source only omits the
    /// `network_international` key entirely when *zero* `NETWORK_INTERNATIONAL__*`
    /// vars are set. With even one set, the key is present as a partial map,
    /// and deserializing `NetworkInternationalConfig` from it fails on the
    /// still-missing required fields — same hard failure as before this
    /// change. That is intentional: a typo'd partial credential set should
    /// fail loud at boot, not silently disable the feature.
    #[serde(default)]
    pub network_international: Option<NetworkInternationalConfig>,
}

/// Identity, for granting a tenant the tier a subscription payment bought.
///
/// Env: `IDENTITY__URL`, `IDENTITY__INTERNAL_SECRET`. Both empty disables the
/// tier grant entirely -- subscriptions can still be sold and recorded, and
/// `subscriptions.tier_synced_at` stays NULL so the retry sweep keeps the
/// unpaid-for entitlement visible rather than losing it.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct IdentityConfig {
    #[serde(default)]
    pub url: String,
    /// The same shared secret identity already uses for
    /// `/v1/internal/auth/exchange-firebase`. Not a JWT: the tenant-facing tier
    /// route needs `tenants:manage`, which no role holds, and minting a token
    /// that cleared it would recreate the free self-upgrade this design avoids.
    #[serde(default)]
    pub internal_secret: String,
}

/// Payments-service tuning. Env: `PAYMENTS__OVERDUE_SWEEP_SECS`.
#[derive(Debug, Deserialize, Clone)]
pub struct PaymentsConfig {
    /// How often the overdue sweep runs. Default 3600 (hourly) — overdue is
    /// counted in whole days, so finer than this only re-reads the same rows.
    #[serde(default = "default_overdue_sweep_secs")]
    pub overdue_sweep_secs: u64,
}

impl Default for PaymentsConfig {
    fn default() -> Self {
        Self { overdue_sweep_secs: default_overdue_sweep_secs() }
    }
}

fn default_overdue_sweep_secs() -> u64 {
    3600
}

/// Where a merchant's browser lands after paying for a plan.
#[derive(Debug, Deserialize, Clone)]
pub struct SubscriptionConfig {
    #[serde(default = "default_subscription_return_url")]
    pub return_url_base: String,
}

impl Default for SubscriptionConfig {
    fn default() -> Self {
        Self { return_url_base: default_subscription_return_url() }
    }
}

fn default_subscription_return_url() -> String {
    "https://os.cargomarket.net/settings/billing/return".into()
}

#[derive(Debug, Deserialize, Clone)]
pub struct OrderIntakeConfig {
    /// Base URL of the order-intake service, e.g. http://order-intake:8004
    pub url: String,
}

/// The header name in NI's webhook guide.
const DEFAULT_WEBHOOK_HEADER: &str = "X-Webhook-Secret";

/// `Debug` is written by hand so no credential can reach a log.
impl std::fmt::Debug for NetworkInternationalConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkInternationalConfig")
            .field("base_url", &self.base_url)
            .field("outlet_ref", &self.outlet_ref)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, Clone)]
pub struct NetworkInternationalConfig {
    /// Base URL of NI's API — sandbox or production, set per environment.
    pub base_url: String,
    pub api_key: String,
    /// Secret header value, used when `webhook_header_value` is unset.
    #[serde(default)]
    pub webhook_secret: Option<String>,
    /// NI outlet reference this tenant's charges post against.
    pub outlet_ref: String,
    /// The header NI attaches to every webhook call, as entered in its portal
    /// ("Header Key" / "Header Value"). See `webhook_header`.
    #[serde(default)]
    pub webhook_header_key: Option<String>,
    #[serde(default)]
    pub webhook_header_value: Option<String>,
    /// Optional AES-256-CBC key NI encrypts the webhook body with, when the
    /// merchant has set an "Encryption Key" in NI's portal (a setting
    /// independent of, and orthogonal to, the header/HMAC verification mode
    /// above — verification proves the caller is NI, encryption is a
    /// separate confidentiality layer on the body those checks cover).
    /// Per NI's webhook-encryption-decryption-guide: exactly 32 ASCII
    /// characters (AES-256), the ciphertext is base64 with a 16-byte IV
    /// prepended, PKCS5/PKCS7 padded. `Config::load` refuses to boot if this
    /// is set but not exactly 32 characters — see the length check there.
    #[serde(default)]
    pub webhook_encryption_key: Option<String>,
}

impl NetworkInternationalConfig {
    /// Whether there is a secret to compare the webhook header against.
    /// `Config::load` refuses to boot without one, rather than accept whatever
    /// anyone posts to the public webhook route.
    pub fn has_webhook_verification_mode(&self) -> bool {
        self.webhook_header().is_some()
    }

    /// The header NI's portal is set to send, as `(name, value)`. The name
    /// defaults to the one in NI's guide; the value falls back to
    /// `webhook_secret`. Empty strings count as unset, because compose's
    /// `${VAR:-}` passes them.
    pub fn webhook_header(&self) -> Option<(&str, &str)> {
        let set = |v: &'_ Option<String>| -> bool { v.as_deref().is_some_and(|s| !s.is_empty()) };
        let value = if set(&self.webhook_header_value) {
            self.webhook_header_value.as_deref()
        } else {
            self.webhook_secret.as_deref().filter(|s| !s.is_empty())
        }?;
        let name = self
            .webhook_header_key
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_WEBHOOK_HEADER);
        Some((name, value))
    }

    /// The webhook body encryption key, if meaningfully set (present and
    /// non-empty) — same empty-string-means-absent convention as
    /// `webhook_header` above, for the same
    /// docker-compose `${VAR:-}` reason. `verify_webhook` uses this instead
    /// of the raw field.
    pub fn webhook_encryption_key(&self) -> Option<&str> {
        self.webhook_encryption_key.as_deref().filter(|s| !s.is_empty())
    }
}

/// Host fragment of NI's sandbox gateway (`api-gateway.sandbox.ngenius-payments.com`;
/// see `docker-compose.yml` and `scripts/ni-sandbox-verify.py`).
const NI_SANDBOX_HOST_MARKER: &str = "sandbox.ngenius-payments.com";

/// Literal stand-ins that must never reach a production boot (compared
/// case-insensitively, after trimming). Anything starting with `sandbox-` is
/// rejected separately — that is the docker-compose default prefix.
const NI_PLACEHOLDERS: &[&str] = &[
    "changeme", "change-me", "change_me", "replace-me", "replace_me", "placeholder",
    "your-api-key", "your_api_key", "dummy", "test", "todo", "xxx", "secret",
];

fn is_placeholder(value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    v.is_empty() || v.starts_with("sandbox-") || NI_PLACEHOLDERS.contains(&v.as_str())
}

impl Config {
    /// One loud warning naming placeholder NI keys (never values). Call after
    /// tracing is initialised. No-op when NI is unset or all values are real.
    pub fn warn_on_ni_placeholders(&self) {
        if let Some(ni) = &self.network_international {
            let keys = ni.placeholder_keys();
            if !keys.is_empty() {
                tracing::warn!(
                    keys = %keys.join(", "),
                    env = %self.app.env,
                    "Network International is running with placeholder/empty credentials; \
                     card payments will not work against the live gateway. This would refuse \
                     to boot in production."
                );
            }
        }
    }
}

impl AppConfig {
    /// True for `APP__ENV` of `production` / `prod` (case-insensitive).
    pub fn is_production(&self) -> bool {
        matches!(self.env.trim().to_ascii_lowercase().as_str(), "production" | "prod")
    }
}

impl NetworkInternationalConfig {
    /// Names (never values) of NI settings that are empty or placeholders.
    /// Webhook secrets are only checked when set: the "neither verification
    /// mode" case is a separate boot error in `Config::load`.
    pub fn placeholder_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if is_placeholder(&self.api_key) {
            keys.push("NETWORK_INTERNATIONAL__API_KEY");
        }
        if is_placeholder(&self.outlet_ref) {
            keys.push("NETWORK_INTERNATIONAL__OUTLET_REF");
        }
        if let Some(s) = self.webhook_secret.as_deref().filter(|s| !s.is_empty()) {
            if is_placeholder(s) {
                keys.push("NETWORK_INTERNATIONAL__WEBHOOK_SECRET");
            }
        }
        if let Some(v) = self.webhook_header_value.as_deref().filter(|v| !v.is_empty()) {
            if is_placeholder(v) {
                keys.push("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE");
            }
        }
        keys
    }

    /// Whether `base_url` points at NI's sandbox gateway.
    pub fn base_url_is_sandbox(&self) -> bool {
        self.base_url.to_ascii_lowercase().contains(NI_SANDBOX_HOST_MARKER)
    }

    /// Startup guard. Errors name the offending keys, never their values.
    /// Placeholders are refused in production and, in any environment, against
    /// the live gateway; the sandbox is refused in production. Otherwise the
    /// placeholder keys are returned for the caller to warn on.
    pub fn check_credentials(&self, production: bool) -> anyhow::Result<Vec<&'static str>> {
        let keys = self.placeholder_keys();
        if !keys.is_empty() && (production || !self.base_url_is_sandbox()) {
            anyhow::bail!(
                "Network International credentials are empty or placeholders in a production \
                 environment or against the live gateway: {} — set real values from NI's \
                 portal (via Vault). Refusing to start.",
                keys.join(", ")
            );
        }
        if production && self.base_url_is_sandbox() {
            anyhow::bail!(
                "NETWORK_INTERNATIONAL__BASE_URL points at NI's sandbox gateway in a \
                 production environment. Refusing to start."
            );
        }
        Ok(keys)
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub env: String,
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

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        let mut cfg: Config = config::Config::builder()
            .add_source(config::Environment::default().separator("__"))
            .build()?
            .try_deserialize()?;

        // Compose always passes a base URL, with empty credentials when none
        // are set: that is "not configured", not a broken configuration.
        if cfg.network_international.as_ref().is_some_and(|ni| {
            ni.api_key.trim().is_empty() && ni.outlet_ref.trim().is_empty()
        }) {
            cfg.network_international = None;
        }

        // Enforced here, not at `NetworkInternationalGateway::new` /
        // `NetworkInternationalGateway::verify_webhook`, for the same reason
        // the partial-credential-set case above already hard-fails in this
        // function: this is the earliest choke point (before the DB pool,
        // Kafka producer, or `axum::serve` even start), it's the one place
        // that already owns "is NI configured enough to be safe" validation,
        // and it keeps the check reachable by a plain config-level unit test
        // instead of requiring bootstrap wiring or a live HTTP call to
        // exercise.
        if let Some(ni) = &cfg.network_international {
            if !ni.has_webhook_verification_mode() {
                anyhow::bail!(
                    "Network International is configured (NETWORK_INTERNATIONAL__BASE_URL / \
                     API_KEY / OUTLET_REF are set) but no webhook verification mode is: set \
                     NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE (or WEBHOOK_SECRET) to the \
                     header value entered in NI's portal. Refusing to start."
                );
            }

            // Same "fail loud at boot" policy as the verification-mode check
            // above, for the same reason: a wrong-length encryption key
            // would silently fail to decrypt *every* real webhook at
            // runtime (caught late, per-request, as a decrypt error) rather
            // than refusing to boot once, up front. NI's
            // webhook-encryption-decryption-guide specifies AES-256-CBC,
            // which requires an exactly-32-ASCII-character key.
            // Refuse to boot on placeholders where they matter. Elsewhere
            // they are warned by `warn_on_ni_placeholders`, called from bootstrap
            // once tracing is initialised (a warn here would be dropped).
            ni.check_credentials(cfg.app.is_production())?;

            if let Some(key) = ni.webhook_encryption_key() {
                if key.len() != 32 {
                    anyhow::bail!(
                        "NETWORK_INTERNATIONAL__WEBHOOK_ENCRYPTION_KEY is set but is {} \
                         characters long, not the 32 AES-256 requires. A wrong-length key \
                         would fail to decrypt every real webhook at runtime — refusing to \
                         start instead.",
                        key.len()
                    );
                }
            }
        }

        Ok(cfg)
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    /// The load-bearing regression test for both the original crash-loop fix
    /// and the header/HMAC dual-mode change, combined into **one** `#[test]`
    /// fn: every assertion here mutates process-wide env, and separate
    /// `#[test]` fns touching these same `NETWORK_INTERNATIONAL__*` /
    /// `APP__*` / etc. vars would race each other under `cargo test`'s
    /// default parallelism — same reasoning as
    /// `services/identity/.../auth_service.rs::dev_otp_gate_tests`. (This
    /// was learned the hard way: an earlier version of this change split
    /// case 1 below into its own `#[test]` fn, which non-deterministically
    /// failed both that test and the original entirely-unset test above by
    /// racing on the shared env vars.)
    ///
    /// Cases, in order:
    /// 1. No `NETWORK_INTERNATIONAL__*` vars set at all -> boots, `None`.
    ///    Reproduces the exact crash-loop being fixed (`Config::load()`
    ///    erroring out of `bootstrap::run()` before `axum::serve` ever
    ///    binds, taking invoicing/COD/wallets down with it).
    /// 2. `BASE_URL`/`API_KEY`/`OUTLET_REF` set, neither webhook
    ///    verification mode set -> must refuse to boot rather than silently
    ///    accept unverified webhooks.
    /// 3. + `WEBHOOK_SECRET` only -> boots (HMAC mode sufficient alone).
    /// 4. `WEBHOOK_SECRET` removed, header key+value set instead -> boots
    ///    (header mode sufficient alone).
    /// 5. Header value removed, only the key remains -> refuses to boot
    ///    again (half a pair is still neither mode).
    #[test]
    fn network_international_config_gates_boot_on_a_webhook_verification_mode() {
        // SAFETY: single-threaded within this test; nothing else in this
        // crate's test binary reads or writes these env vars (checked: no
        // other `#[cfg(test)]` module touches `env::set_var`/`remove_var`).
        unsafe {
            std::env::set_var("APP__HOST", "0.0.0.0");
            std::env::set_var("APP__PORT", "8012");
            std::env::set_var("APP__ENV", "test");
            std::env::set_var("DATABASE__URL", "postgres://user:pass@localhost:5432/db");
            std::env::set_var("DATABASE__MAX_CONNECTIONS", "5");
            std::env::set_var("REDIS__URL", "redis://localhost:6379");
            std::env::set_var("KAFKA__BROKERS", "localhost:9092");
            std::env::set_var("KAFKA__GROUP_ID", "payments-test");
            std::env::set_var("ORDER_INTAKE__URL", "http://localhost:8004");
            std::env::remove_var("NETWORK_INTERNATIONAL__BASE_URL");
            std::env::remove_var("NETWORK_INTERNATIONAL__API_KEY");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_SECRET");
            std::env::remove_var("NETWORK_INTERNATIONAL__OUTLET_REF");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_KEY");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE");
        }

        // Case 1: NI entirely unset.
        let entirely_unset = Config::load();

        // What compose passes when nothing is set: a default URL, empty values.
        unsafe {
            for name in [
                "API_KEY", "OUTLET_REF", "WEBHOOK_SECRET", "WEBHOOK_HEADER_KEY",
                "WEBHOOK_HEADER_VALUE", "WEBHOOK_ENCRYPTION_KEY",
            ] {
                std::env::set_var(format!("NETWORK_INTERNATIONAL__{name}"), "");
            }
            std::env::set_var(
                "NETWORK_INTERNATIONAL__BASE_URL",
                "https://api-gateway.sandbox.ngenius-payments.com",
            );
        }
        let empty_pair = Config::load();

        // Case 2: NI's non-verification fields set, neither verification
        // mode configured -> must refuse to boot.
        unsafe {
            std::env::set_var("NETWORK_INTERNATIONAL__BASE_URL", "https://example.invalid");
            std::env::set_var("NETWORK_INTERNATIONAL__API_KEY", "key");
            std::env::set_var("NETWORK_INTERNATIONAL__OUTLET_REF", "outlet-1");
        }
        let neither_mode = Config::load();

        // Case 3: HMAC mode only.
        unsafe {
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_SECRET", "shh");
        }
        let hmac_only = Config::load();

        // Case 4: header pair only (HMAC secret removed).
        unsafe {
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_SECRET");
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_KEY", "X-Merchant-Secret");
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE", "shh");
        }
        let header_only = Config::load();

        // Case 5: only half the header pair set -> still neither mode.
        unsafe {
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE");
        }
        let half_header_pair = Config::load();

        // Case 6: header pair restored to a valid verification mode, plus a
        // 31-character encryption key -> must refuse to boot on the key
        // length specifically, not the (now valid again) verification mode.
        unsafe {
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE", "shh");
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_ENCRYPTION_KEY", "a".repeat(31));
        }
        let bad_encryption_key_length = Config::load();

        // Case 7: same, but the encryption key is exactly 32 characters -> boots.
        unsafe {
            std::env::set_var("NETWORK_INTERNATIONAL__WEBHOOK_ENCRYPTION_KEY", "a".repeat(32));
        }
        let good_encryption_key_length = Config::load();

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
            std::env::remove_var("ORDER_INTAKE__URL");
            std::env::remove_var("NETWORK_INTERNATIONAL__BASE_URL");
            std::env::remove_var("NETWORK_INTERNATIONAL__API_KEY");
            std::env::remove_var("NETWORK_INTERNATIONAL__OUTLET_REF");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_KEY");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_HEADER_VALUE");
            std::env::remove_var("NETWORK_INTERNATIONAL__WEBHOOK_ENCRYPTION_KEY");
        }

        let cfg = entirely_unset.expect(
            "Config::load() must succeed with every NETWORK_INTERNATIONAL__* var \
             unset — before this change this errored with \"missing field \
             `network_international`\" and crash-looped the whole service",
        );
        assert!(
            cfg.network_international.is_none(),
            "absent NI env vars must deserialize to None, not error and not \
             fabricate a config with empty-string fields"
        );

        let empty = empty_pair.expect("an empty credential pair must not stop the service");
        assert!(empty.network_international.is_none(), "empty API_KEY and OUTLET_REF mean not configured");

        let err = neither_mode.expect_err(
            "Config::load() must refuse to boot when NI is configured with no webhook \
             verification mode at all -- accepting unverified webhooks is worse than \
             the crash-loop case 1 above already guards against",
        );
        assert!(
            err.to_string().contains("webhook verification mode"),
            "error should name the actual problem, got: {err}"
        );

        let cfg = hmac_only.expect("HMAC secret alone must be a sufficient verification mode");
        assert!(cfg.network_international.unwrap().has_webhook_verification_mode());

        let cfg = header_only.expect("header pair alone must be a sufficient verification mode");
        assert!(cfg.network_international.unwrap().has_webhook_verification_mode());

        let err = half_header_pair.expect_err(
            "a header key with no matching value must not count as a configured mode",
        );
        assert!(err.to_string().contains("webhook verification mode"));

        let err = bad_encryption_key_length.expect_err(
            "a 31-character encryption key must refuse to boot -- a wrong-length key \
             would otherwise fail to decrypt every real webhook at runtime instead of \
             failing once, loudly, at startup",
        );
        assert!(
            err.to_string().contains("32"),
            "error should name the actual problem (wrong key length), got: {err}"
        );

        let cfg = good_encryption_key_length
            .expect("a 32-character encryption key must be accepted at boot");
        assert_eq!(
            cfg.network_international.unwrap().webhook_encryption_key().map(str::len),
            Some(32),
        );
    }

    #[test]
    fn overdue_sweep_secs_defaults_to_hourly() {
        assert_eq!(PaymentsConfig::default().overdue_sweep_secs, 3600);
        let parsed: PaymentsConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.overdue_sweep_secs, 3600);
        let parsed: PaymentsConfig = serde_json::from_str(r#"{"overdue_sweep_secs":60}"#).unwrap();
        assert_eq!(parsed.overdue_sweep_secs, 60);
    }
}

#[cfg(test)]
mod ni_guard_tests {
    use super::*;

    fn ni(api_key: &str, outlet: &str, secret: Option<&str>, base: &str) -> NetworkInternationalConfig {
        NetworkInternationalConfig {
            base_url: base.into(),
            api_key: api_key.into(),
            webhook_secret: secret.map(Into::into),
            outlet_ref: outlet.into(),
            webhook_header_key: None,
            webhook_header_value: None,
            webhook_encryption_key: None,
        }
    }

    const LIVE: &str = "https://api-gateway.ngenius-payments.com";
    const SANDBOX: &str = "https://api-gateway.sandbox.ngenius-payments.com";

    fn app(env: &str) -> AppConfig {
        AppConfig { host: "h".into(), port: 1, env: env.into() }
    }

    #[test]
    fn production_detection() {
        assert!(app("production").is_production());
        assert!(app("PROD").is_production());
        assert!(!app("staging").is_production());
        assert!(!app("test").is_production());
    }

    #[test]
    fn real_values_pass_in_production() {
        let c = ni("k-9f3a", "outlet-uuid", Some("whsec-1"), LIVE);
        assert!(c.check_credentials(true).unwrap().is_empty());
    }

    #[test]
    fn sandbox_prefixed_api_key_refused_in_production_naming_key_not_value() {
        let c = ni("sandbox-key", "outlet-uuid", Some("whsec-1"), LIVE);
        let msg = c.check_credentials(true).unwrap_err().to_string();
        assert!(msg.contains("NETWORK_INTERNATIONAL__API_KEY"));
        assert!(!msg.contains("sandbox-key"));
    }

    #[test]
    fn empty_and_placeholder_values_refused_in_production() {
        let c = ni("", "outlet-uuid", Some("whsec-1"), LIVE);
        assert!(c.check_credentials(true).unwrap_err().to_string().contains("API_KEY"));
        let c = ni("k", "ChangeMe", Some("whsec-1"), LIVE);
        assert!(c.check_credentials(true).unwrap_err().to_string().contains("OUTLET_REF"));
    }

    #[test]
    fn sandbox_webhook_secret_refused_in_production() {
        let c = ni("k", "o", Some("sandbox-webhook-secret"), LIVE);
        let msg = c.check_credentials(true).unwrap_err().to_string();
        assert!(msg.contains("WEBHOOK_SECRET"));
        assert!(!msg.contains("sandbox-webhook-secret"));
    }

    #[test]
    fn sandbox_header_value_refused_in_production() {
        let mut c = ni("k", "o", None, LIVE);
        c.webhook_header_key = Some("X-Hook".into());
        c.webhook_header_value = Some("sandbox-hdr".into());
        assert!(c.check_credentials(true).unwrap_err().to_string().contains("WEBHOOK_HEADER_VALUE"));
    }

    #[test]
    fn sandbox_base_url_refused_in_production() {
        let c = ni("k", "o", Some("w"), SANDBOX);
        assert!(c.check_credentials(true).unwrap_err().to_string().contains("BASE_URL"));
    }

    #[test]
    fn placeholders_against_the_live_gateway_are_refused_in_every_environment() {
        for c in [
            ni("sandbox-key", "outlet-uuid", Some("whsec-1"), LIVE),
            ni("k", "", Some("whsec-1"), LIVE),
            ni("k", "o", Some("changeme"), LIVE),
        ] {
            assert!(c.check_credentials(false).is_err());
        }
        assert!(ni("k-9f3a", "outlet-uuid", Some("whsec-1"), LIVE).check_credentials(false).is_ok());
    }

    #[test]
    fn a_header_value_alone_is_checked_for_placeholders() {
        let mut c = ni("k", "o", None, LIVE);
        c.webhook_header_value = Some("sandbox-hdr".into());
        assert!(c.has_webhook_verification_mode());
        assert!(c.check_credentials(true).unwrap_err().to_string().contains("WEBHOOK_HEADER_VALUE"));
    }

    #[test]
    fn non_production_returns_placeholders_for_warning_and_never_errors() {
        let c = ni("sandbox-key", "sandbox-outlet-ref", Some("sandbox-webhook-secret"), SANDBOX);
        let keys = c.check_credentials(false).unwrap();
        assert_eq!(
            keys,
            vec![
                "NETWORK_INTERNATIONAL__API_KEY",
                "NETWORK_INTERNATIONAL__OUTLET_REF",
                "NETWORK_INTERNATIONAL__WEBHOOK_SECRET"
            ]
        );
    }
}
