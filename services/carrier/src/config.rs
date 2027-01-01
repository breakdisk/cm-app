use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app:      AppConfig,
    pub database: DatabaseConfig,
    pub redis:    RedisConfig,
    pub kafka:    KafkaConfig,
    /// Per-carrier API credentials. Each sub-section is optional;
    /// if absent, that carrier's adapter is not registered at startup.
    #[serde(default)]
    pub carriers: CarriersConfig,
    /// S3-compatible object storage for carrier labels (Cloudflare R2 / MinIO / AWS S3).
    #[serde(default)]
    pub s3: StorageConfig,
    /// URLs of sibling services consumed by background workers.
    #[serde(default)]
    pub services: ServicesConfig,
    /// Marketplace booking behaviour. Env vars: MARKETPLACE__DISPUTE_WINDOW_HOURS
    #[serde(default)]
    pub marketplace: MarketplaceConfig,
    /// Env var: PARTNER_SERVICES__ENFORCE
    #[serde(default)]
    pub partner_services: PartnerServicesConfig,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct PartnerServicesConfig {
    /// Whether new work is given only to partners whose service is open.
    #[serde(default)]
    pub enforce: bool,
}

/// How long after delivery a merchant may dispute a marketplace booking.
pub const DEFAULT_DISPUTE_WINDOW_HOURS: i64 = 48;
/// `chrono::Duration::hours` panics on overflow, so the window is bounded: a
/// month is already longer than any sane dispute policy.
pub const MAX_DISPUTE_WINDOW_HOURS: i64 = 720;

/// The window to use for a configured value: `raw` when it is within
/// `1..=MAX_DISPUTE_WINDOW_HOURS`, otherwise the default (with a warning --
/// a bad value must not take the service down).
pub fn sanitize_dispute_window_hours(raw: i64) -> i64 {
    if (1..=MAX_DISPUTE_WINDOW_HOURS).contains(&raw) {
        raw
    } else {
        tracing::warn!(
            configured = raw,
            using = DEFAULT_DISPUTE_WINDOW_HOURS,
            "MARKETPLACE__DISPUTE_WINDOW_HOURS must be within 1..={MAX_DISPUTE_WINDOW_HOURS}; using the default",
        );
        DEFAULT_DISPUTE_WINDOW_HOURS
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct MarketplaceConfig {
    /// Always within `1..=MAX_DISPUTE_WINDOW_HOURS` once loaded: an out-of-range
    /// or unparseable value falls back to the default.
    #[serde(default = "default_dispute_window_hours", deserialize_with = "lenient_dispute_window_hours")]
    pub dispute_window_hours: i64,
}

impl Default for MarketplaceConfig {
    fn default() -> Self { Self { dispute_window_hours: DEFAULT_DISPUTE_WINDOW_HOURS } }
}

fn default_dispute_window_hours() -> i64 { DEFAULT_DISPUTE_WINDOW_HOURS }

/// Env values arrive as text; accept a number or numeric text, and treat
/// anything else as out of range rather than failing config load.
fn lenient_dispute_window_hours<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw { Int(i64), Text(String) }
    Ok(match Raw::deserialize(d)? {
        Raw::Int(n)  => sanitize_dispute_window_hours(n),
        Raw::Text(t) => match t.trim().parse::<i64>() {
            Ok(n)  => sanitize_dispute_window_hours(n),
            Err(_) => sanitize_dispute_window_hours(i64::MIN),
        },
    })
}

/// S3 / Cloudflare R2 / MinIO storage for carrier label files.
/// Env vars: S3__ACCESS_KEY_ID, S3__SECRET_ACCESS_KEY
#[derive(Debug, Deserialize, Clone, Default)]
pub struct StorageConfig {
    pub access_key_id:     Option<String>,
    pub secret_access_key: Option<String>,
}

/// HTTP URLs for sibling services — used by the allocation booking worker.
/// Env vars: SERVICES__ORDER_INTAKE_URL
#[derive(Debug, Deserialize, Clone, Default)]
pub struct ServicesConfig {
    #[serde(default = "default_order_intake_url")]
    pub order_intake_url: String,

    /// `services/identity`, for linking partner users. Env: SERVICES__IDENTITY_URL.
    #[serde(default = "default_identity_url")]
    pub identity_url: String,

    /// `services/driver-ops`, for linking store riders. Env: SERVICES__DRIVER_OPS_URL.
    #[serde(default = "default_driver_ops_url")]
    pub driver_ops_url: String,

    /// `services/compliance`, which keeps partners' documents.
    /// Env: SERVICES__COMPLIANCE_URL.
    #[serde(default = "default_compliance_url")]
    pub compliance_url: String,

    /// `services/payments`, for marketplace booking holds.
    ///
    /// Empty disables the `online` payment method entirely: booking still works
    /// on `invoice`, and an `online` request is refused with a business-rule
    /// error. Payment is an optional capability here on purpose -- a deployment
    /// with no gateway configured must degrade, not crash-loop.
    #[serde(default)]
    pub payments_url: String,

    /// `services/dispatch`, for holding a booked shipment. Empty = not
    /// configured, and marketplace booking then fails closed (503).
    #[serde(default)]
    pub dispatch_url: String,

    /// The currency every booking hold is opened in.
    #[serde(default = "default_booking_currency")]
    pub booking_currency: String,

    /// Where the merchant's browser is sent after the hosted card page.
    /// The default is a placeholder; every real deployment overrides it.
    #[serde(default = "default_booking_return_url")]
    pub booking_payment_return_url: String,
}

fn default_identity_url() -> String { "http://localhost:8001".into() }
fn default_driver_ops_url() -> String { "http://localhost:8006".into() }
fn default_compliance_url() -> String { "http://localhost:8017".into() }
fn default_order_intake_url() -> String { "http://localhost:8004".into() }
fn default_booking_currency() -> String { "AED".into() }
fn default_booking_return_url() -> String {
    "https://app.cargomarket.net/marketplace/payment/return".into()
}

/// Top-level carrier credentials container.
/// Each carrier section maps to env vars:
///   CARRIERS__DHL__API_KEY, CARRIERS__FEDEX__CLIENT_ID, etc.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct CarriersConfig {
    pub dhl:    Option<DhlConfig>,
    pub fedex:  Option<FedexConfig>,
    pub ups:    Option<UpsConfig>,
    pub tnt:    Option<TntConfig>,
    pub dpd:    Option<DpdConfig>,
    pub aramex: Option<AramexConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct DhlConfig {
    pub base_url:       String,
    pub account_number: String,
    pub api_key:        String,
    pub api_secret:     String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct FedexConfig {
    pub base_url:       String,
    pub client_id:      String,
    pub client_secret:  String,
    pub account_number: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct UpsConfig {
    pub base_url:       String,
    pub client_id:      String,
    pub client_secret:  String,
    pub account_number: String,
}

/// TNT uses the FedEx OAuth2 infrastructure — configure with a FedEx account
/// that has TNT international lanes activated.
#[derive(Debug, Deserialize, Clone)]
pub struct TntConfig {
    pub base_url:       String,
    pub client_id:      String,
    pub client_secret:  String,
    pub account_number: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct DpdConfig {
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub account:  String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AramexConfig {
    pub base_url:             String,
    pub username:             String,
    pub password:             String,
    pub version:              String,
    pub entity:               String,
    pub account_number:       String,
    pub account_pin:          String,
    pub account_country_code: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    /// Optional secondary port for the gRPC server (APP__GRPC_PORT).
    /// If unset, the gRPC server is not started.
    pub grpc_port: Option<u16>,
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
        config::Config::builder()
            .add_source(config::Environment::default().separator("__"))
            .build()?
            .try_deserialize()
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforcing_partner_services_is_off_unless_the_text_says_so() {
        let load = |v: Option<&str>| -> bool {
            let mut b = config::Config::builder();
            if let Some(v) = v {
                b = b.set_override("partner_services.enforce", v).expect("override");
            }
            #[derive(Deserialize)]
            struct Only { #[serde(default)] partner_services: PartnerServicesConfig }
            b.build().expect("config").try_deserialize::<Only>().expect("load").partner_services.enforce
        };
        assert!(!load(None));
        assert!(!load(Some("false")));
        assert!(load(Some("true")));
    }

    #[test]
    fn dispute_window_in_range_is_kept() {
        for h in [1, 48, 72, MAX_DISPUTE_WINDOW_HOURS] {
            assert_eq!(sanitize_dispute_window_hours(h), h);
        }
    }

    #[test]
    fn dispute_window_out_of_range_falls_back_to_the_default() {
        for h in [i64::MIN, -1, 0, MAX_DISPUTE_WINDOW_HOURS + 1, i64::MAX] {
            assert_eq!(sanitize_dispute_window_hours(h), DEFAULT_DISPUTE_WINDOW_HOURS, "{h}");
        }
    }

    #[test]
    fn dispute_window_is_clamped_at_config_load_from_text_and_numbers() {
        let load = |v: serde_json::Value| -> MarketplaceConfig {
            serde_json::from_value(serde_json::json!({ "dispute_window_hours": v })).unwrap()
        };
        assert_eq!(load(serde_json::json!("72")).dispute_window_hours, 72);
        assert_eq!(load(serde_json::json!(24)).dispute_window_hours, 24);
        assert_eq!(load(serde_json::json!("999999999999")).dispute_window_hours, 48);
        assert_eq!(load(serde_json::json!("0")).dispute_window_hours, 48);
        assert_eq!(load(serde_json::json!("soon")).dispute_window_hours, 48);
        let missing: MarketplaceConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(missing.dispute_window_hours, 48);
    }
}
