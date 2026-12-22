use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub auth: AuthConfig,
    pub redis: RedisConfig,
    pub services: ServicesConfig,
    /// Per-product routing (ADR-0009). Entirely optional: absent, the built-in
    /// LogisticOS routing table is used and behaviour is unchanged.
    #[serde(default)]
    pub gateway: GatewayConfig,
    #[serde(default)]
    pub rate_limit: RateLimitSettings,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct RateLimitSettings {
    /// `RATE_LIMIT__TRUSTED_SERVER_IPS`: comma-separated addresses of our own
    /// server-side callers, which are allowed a higher public limit.
    #[serde(default)]
    pub trusted_server_ips: Option<String>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct GatewayConfig {
    /// Path to a TOML routes file (`GATEWAY__ROUTES_FILE`), e.g.
    /// `infra/gateways/omnideliv.routes.toml`. Empty string is treated as unset.
    #[serde(default)]
    pub routes_file: Option<String>,
}

impl GatewayConfig {
    /// Load the routing table: the routes file when configured (any problem is a
    /// boot error), otherwise the built-in LogisticOS table.
    pub fn load_routes(&self) -> Result<crate::proxy::RouteTable, crate::proxy::RoutesError> {
        match self.routes_file.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(path) => crate::proxy::RouteTable::from_file(path),
            None => Ok(crate::proxy::RouteTable::logistics_default()),
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub env: String,
    /// Comma-separated list of allowed CORS origins.
    /// Use `*` to allow all origins (dev/staging only).
    /// Production example: `https://os.cargomarket.net,https://admin.cargomarket.net`
    #[serde(default = "default_cors_origins")]
    pub cors_allowed_origins: String,
}

fn default_cors_origins() -> String {
    "*".to_owned()
}

#[derive(Debug, Deserialize, Clone)]
pub struct AuthConfig {
    pub jwt_secret: String,
    pub jwt_expiry_seconds: i64,
    pub refresh_token_expiry_seconds: i64,
}

/// Downstream service URLs — injected via environment.
/// In K8s these are Kubernetes service DNS names.
#[derive(Debug, Deserialize, Clone)]
pub struct ServicesConfig {
    pub identity_url:             String,  // http://identity:8001
    pub cdp_url:                  String,
    pub engagement_url:           String,
    pub order_intake_url:         String,
    pub dispatch_url:             String,
    pub driver_ops_url:           String,
    pub delivery_experience_url:  String,
    pub fleet_url:                String,
    pub hub_ops_url:              String,
    pub carrier_url:              String,
    pub pod_url:                  String,
    pub payments_url:             String,
    pub analytics_url:            String,
    pub marketing_url:            String,
    pub business_logic_url:       String,
    pub ai_layer_url:             String,
    /// Optional services — gateway returns 503 for these paths when unset rather than crashing at startup.
    #[serde(default)]
    pub compliance_url:           Option<String>,
    #[serde(default)]
    pub webhooks_url:             Option<String>,
    #[serde(default)]
    pub connectors_url:           Option<String>,  // http://connectors:8021
    /// Field-Ops platform tier (ADR-0015) — courier identity, assignment/claim, GPS ingest.
    #[serde(default)]
    pub field_ops_url:            Option<String>,  // http://field-ops:8090
    /// OmniDeliv product tier (ADR-0009) — vendor catalog, baskets, orders.
    #[serde(default)]
    pub omnideliv_url:            Option<String>,  // http://omnideliv:8091
    /// Promotions — offers, promo codes, redemptions. Its own prefix because
    /// `/v1/offers` is dispatch's gig load board.
    #[serde(default)]
    pub promotions_url:           Option<String>,  // http://promotions:8022
}

#[derive(Debug, Deserialize, Clone)]
pub struct RedisConfig {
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
