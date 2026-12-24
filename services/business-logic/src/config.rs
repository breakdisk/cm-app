use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub kafka: KafkaConfig,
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
        config::Config::builder()
            .add_source(config::Environment::default().separator("__"))
            .build()?
            .try_deserialize()
            .map_err(Into::into)
    }
}

/// The key sign-in tokens are checked with, under the name every service reads
/// it by. There is no default: without it the service does not start.
pub fn jwt_secret(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    get("AUTH__JWT_SECRET")
        .filter(|secret| !secret.trim().is_empty())
        .context("AUTH__JWT_SECRET env var not set or empty")
}

/// Where the services this one calls listen: `SERVICES__<NAME>_URL`, as every
/// service in the stack names them, else the address the service has in
/// `docker-compose.yml`.
pub struct ServiceUrls {
    pub cdp:          String,
    pub engagement:   String,
    pub order_intake: String,
    pub dispatch:     String,
    pub driver_ops:   String,
    pub marketing:    String,
}

impl ServiceUrls {
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let url = |name: &str, default: &str| get(name).unwrap_or_else(|| default.to_owned());
        Self {
            cdp:          url("SERVICES__CDP_URL", "http://cdp:8002"),
            engagement:   url("SERVICES__ENGAGEMENT_URL", "http://engagement:8003"),
            order_intake: url("SERVICES__ORDER_INTAKE_URL", "http://order-intake:8004"),
            dispatch:     url("SERVICES__DISPATCH_URL", "http://dispatch:8005"),
            driver_ops:   url("SERVICES__DRIVER_OPS_URL", "http://driver-ops:8006"),
            marketing:    url("SERVICES__MARKETING_URL", "http://marketing:8014"),
        }
    }
}

/// The wiring is checked against the compose file itself: a port or a variable
/// name that only this service believes in is the bug these tests are for.
#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{jwt_secret, ServiceUrls};

    const COMPOSE: &str = include_str!("../../../docker-compose.yml");

    /// The `environment:` entries of one compose service.
    fn environment(service: &str) -> HashMap<&'static str, &'static str> {
        let header = format!("  {service}:");
        COMPOSE
            .lines()
            .skip_while(|line| *line != header)
            .skip(1)
            // Up to the next service or top-level key.
            .take_while(|line| line.is_empty() || line.starts_with("    ") || line.trim_start().starts_with('#'))
            .filter_map(|line| line.strip_prefix("      ")?.split_once(": "))
            .map(|(name, value)| (name, value.trim_matches('"')))
            .collect()
    }

    fn check(urls: &ServiceUrls) {
        for (service, url) in [
            ("cdp", &urls.cdp),
            ("engagement", &urls.engagement),
            ("order-intake", &urls.order_intake),
            ("dispatch", &urls.dispatch),
            ("driver-ops", &urls.driver_ops),
            ("marketing", &urls.marketing),
        ] {
            let port = environment(service)["APP__PORT"];
            assert_eq!(*url, format!("http://{service}:{port}"), "{service}");
        }
    }

    #[test]
    fn composes_settings_reach_each_service() {
        let env = environment("business-logic");
        check(&ServiceUrls::from_lookup(|name| env.get(name).map(|v| (*v).to_owned())));
    }

    #[test]
    fn the_defaults_reach_each_service() {
        check(&ServiceUrls::from_lookup(|_| None));
    }

    #[test]
    fn a_setting_overrides_the_default() {
        let urls = ServiceUrls::from_lookup(|name| {
            (name == "SERVICES__MARKETING_URL").then(|| "http://elsewhere:1".to_owned())
        });
        assert_eq!(urls.marketing, "http://elsewhere:1");
    }

    #[test]
    fn composes_settings_give_the_sign_in_key() {
        let env = environment("business-logic");
        let secret = jwt_secret(|name| env.get(name).map(|v| (*v).to_owned())).expect("sign-in key");
        assert_eq!(secret, env["AUTH__JWT_SECRET"]);
    }

    #[test]
    fn a_missing_or_blank_sign_in_key_is_an_error() {
        for value in [None, Some(""), Some("   ")] {
            assert!(jwt_secret(|_| value.map(str::to_owned)).is_err(), "{value:?}");
        }
    }

    /// Calls to `/v1/internal` are refused unless both ends hold the secret.
    #[test]
    fn compose_gives_both_ends_the_internal_secret() {
        for service in ["business-logic", "cdp"] {
            assert!(
                environment(service).contains_key("LOGISTICOS_INTERNAL_SECRET"),
                "{service} has no LOGISTICOS_INTERNAL_SECRET"
            );
        }
    }
}
