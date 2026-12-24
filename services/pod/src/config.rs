use serde::Deserialize;

use crate::domain::value_objects::{delivery_pin::DeliveryPinPolicy, JobHolderCheck};

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub kafka: KafkaConfig,
    // Field name must match the env-var prefix segment.
    // config crate maps S3__ACCESS_KEY_ID  → config.s3.access_key_id
    //                    S3__SECRET_ACCESS_KEY → config.s3.secret_access_key
    // A field named `storage` would require STORAGE__* vars instead.
    #[serde(default)]
    pub s3: StorageConfig,
    /// Sibling service base URLs. Maps SERVICES__ORDER_INTAKE_URL →
    /// config.services.order_intake_url (already present on every service
    /// container in docker-compose.yml).
    #[serde(default)]
    pub services: ServicesConfig,
    /// `DELIVERY_PIN__REQUIRED` (default true), `DELIVERY_PIN__TTL_HOURS` (default
    /// 1440), `DELIVERY_PIN__MAX_ATTEMPTS` (default 5).
    #[serde(default)]
    pub delivery_pin: DeliveryPinPolicy,
    /// `REQUIRE_BOX_PAYMENT` (default false): refuse to complete the pickup of
    /// an unpaid box. Turn on once the driver app that collects it is out.
    #[serde(default)]
    pub require_box_payment: bool,
    /// `JOB_HOLDER_CHECK` = enforce (default) | report.
    #[serde(default)]
    pub job_holder_check: JobHolderCheck,
}

/// Base URLs of sibling services POD calls over the internal mesh.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct ServicesConfig {
    /// e.g. http://order-intake:8004 — source of truth for a shipment's billing
    /// track and declared value at POP initiation. Optional: when absent, POP
    /// falls back to the driver device's own classification.
    pub order_intake_url: Option<String>,
    /// e.g. http://driver-ops:8006 — says who holds a job. Without it no proof
    /// can be opened (unless `JOB_HOLDER_CHECK=report`).
    pub driver_ops_url: Option<String>,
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

/// S3 / Cloudflare R2 / MinIO storage configuration.
///
/// All fields are optional so existing deployments without these env vars
/// keep working. For Cloudflare R2, set S3_ACCESS_KEY_ID and
/// S3_SECRET_ACCESS_KEY explicitly — R2 keys are 32 chars and the AWS SDK's
/// auto-discovery chain will pick up any 20-char AWS_ACCESS_KEY_ID instead,
/// causing presigned URLs to be rejected with "Credential access key has
/// length 20, should be 32".
#[derive(Debug, Deserialize, Clone, Default)]
pub struct StorageConfig {
    /// R2/S3/MinIO access key ID — 32 chars for R2, 20 chars for AWS S3.
    /// Env var: S3__ACCESS_KEY_ID  (matches parent field name `s3` + separator `__`)
    pub access_key_id: Option<String>,
    /// Corresponding secret access key.
    /// Env var: S3__SECRET_ACCESS_KEY
    pub secret_access_key: Option<String>,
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

    fn load(check: Option<&str>) -> Result<Config, serde_json::Error> {
        let mut cfg = serde_json::json!({
            "app": { "host": "0.0.0.0", "port": 1, "env": "test" },
            "database": { "url": "u", "max_connections": 1 },
            "redis": { "url": "u" },
            "kafka": { "brokers": "b", "group_id": "g" },
        });
        if let Some(check) = check {
            cfg["job_holder_check"] = check.into();
        }
        serde_json::from_value(cfg)
    }

    #[test]
    fn the_job_holder_check_enforces_unless_told_to_report() {
        let check = |v| load(v).map(|c| c.job_holder_check);
        assert_eq!(check(None).expect("default"), JobHolderCheck::Enforce);
        assert_eq!(check(Some("enforce")).expect("enforce"), JobHolderCheck::Enforce);
        assert_eq!(check(Some("report")).expect("report"), JobHolderCheck::Report);
        assert!(check(Some("off")).is_err());
    }
}
