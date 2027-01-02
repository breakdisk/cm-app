use serde::Deserialize;

use crate::container_loading::gates::Gates;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub app: AppConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub kafka: KafkaConfig,
    #[serde(default)]
    pub payments: PaymentsConfig,
    #[serde(default)]
    pub pod: PodConfig,
    #[serde(default)]
    pub order_intake: OrderIntakeConfig,
    #[serde(default)]
    pub services: ServicesConfig,
    #[serde(default)]
    pub partner_services: PartnerServicesConfig,
}

/// `PARTNER_SERVICES__*`.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct PartnerServicesConfig {
    /// Refuse a partner that does not do last mile. Off means report mode:
    /// parcels are routed as the rule says and the refusal is only logged.
    #[serde(default)]
    pub enforce: bool,
}

/// `SERVICES__*` base URLs.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct ServicesConfig {
    /// Dispatch, which reserves a partner job before a store gets a parcel.
    /// Unset means every assignment answers "hold this parcel".
    #[serde(default)]
    pub dispatch_url: String,
    /// Asked before a container is loaded, closed or sent off: see `Config::gates`.
    #[serde(default)]
    pub payments_url: String,
    #[serde(default)]
    pub pod_url: String,
    #[serde(default)]
    pub order_intake_url: String,
    /// Asked whether a partner does last mile. Unset means it cannot be asked.
    #[serde(default)]
    pub carrier_url: String,
}

/// Downstream payments service config for billing clearance checks.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct PaymentsConfig {
    /// Base URL of the payments service (e.g. "http://payments:8080").
    /// When empty, `SERVICES__PAYMENTS_URL` is used; without that too, the unpaid check is off.
    #[serde(default)]
    pub url: String,
}

/// Downstream pod service config for POP status checks.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct PodConfig {
    /// Base URL of the pod service (e.g. "http://pod:8080").
    /// When empty, `SERVICES__POD_URL` is used; without that too, the pickup check is off.
    #[serde(default)]
    pub url: String,
}

/// Downstream order-intake service config for manifest dims enrichment.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct OrderIntakeConfig {
    /// Base URL of the order-intake service (e.g. "http://order-intake:8080").
    /// When empty, `SERVICES__ORDER_INTAKE_URL` is used; without that too, the manifest
    /// estimates every box's size and scans into a container are refused.
    #[serde(default)]
    pub url: String,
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
    /// Where to ask whether a shipment may travel. A service's own setting wins
    /// over the shared `SERVICES__*` one, which every deployment has.
    pub fn gates(&self) -> Gates {
        let first = |own: &String, shared: &String| if own.is_empty() { shared.clone() } else { own.clone() };
        Gates {
            payments_url: first(&self.payments.url, &self.services.payments_url),
            pod_url: first(&self.pod.url, &self.services.pod_url),
            order_intake_url: first(&self.order_intake.url, &self.services.order_intake_url),
        }
    }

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

    fn with(settings: &[(&str, &str)]) -> Config {
        let required = [
            ("app.host", "0.0.0.0"), ("app.port", "8009"), ("app.env", "test"),
            ("database.url", "postgres://db"), ("database.max_connections", "5"),
            ("redis.url", "redis://r"), ("kafka.brokers", "k"), ("kafka.group_id", "g"),
        ];
        required.iter().chain(settings)
            .fold(config::Config::builder(), |b, (key, value)| b.set_override(*key, *value).unwrap())
            .build().unwrap().try_deserialize().unwrap()
    }

    /// The names the deployment sets (docker-compose.yml).
    #[test]
    fn the_checks_ask_the_services_the_deployment_names() {
        let gates = with(&[
            ("services.order_intake_url", "http://order-intake:8004"),
            ("services.payments_url", "http://payments:8012"),
            ("services.pod_url", "http://pod:8011"),
        ]).gates();
        assert_eq!(gates.order_intake_url, "http://order-intake:8004");
        assert_eq!(gates.payments_url, "http://payments:8012");
        assert_eq!(gates.pod_url, "http://pod:8011");
    }

    #[test]
    fn an_address_of_its_own_wins() {
        let gates = with(&[("services.payments_url", "http://a"), ("payments.url", "http://b")]).gates();
        assert_eq!(gates.payments_url, "http://b");
    }

    #[test]
    fn partner_checks_are_off_until_the_deployment_turns_them_on() {
        assert!(!with(&[]).partner_services.enforce);
        assert!(!with(&[("partner_services.enforce", "false")]).partner_services.enforce);
        assert!(with(&[("partner_services.enforce", "true")]).partner_services.enforce);
    }

    #[test]
    fn a_check_without_an_address_is_named() {
        assert_eq!(with(&[]).gates().off(), ["box count", "unpaid invoice", "proof of pickup"]);
        assert_eq!(with(&[("payments.url", "http://b")]).gates().off(), ["box count", "proof of pickup"]);
    }
}
