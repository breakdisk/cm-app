//! `driver.registered` — telling compliance a driver exists.
//!
//! Compliance opens a driver's profile when it hears `driver.registered` on the
//! `driver` topic. field-ops has published it for OmniDeliv couriers since #138;
//! driver-ops never did, so a LogisticOS driver (full-time or gig) got a
//! profile only when their own app happened to open the compliance screen, and
//! the ops roster read them as "not onboarded" until then.
//!
//! The wire shape is compliance's, and is the same one field-ops sends:
//! `tenant_id` is repeated inside the payload because compliance's struct
//! declares it without `#[serde(default)]`.

use std::sync::Arc;

use logisticos_events::{envelope::Event, producer::KafkaProducer};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Owned by compliance, which subscribes to it. Not in `logisticos_events::topics`
/// because field-ops declares it locally too; both name the same broker topic.
pub const TOPIC_DRIVER: &str = "driver";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriverRegisteredPayload {
    /// The identity user. Compliance stores it as the profile's `entity_id`;
    /// migration 0014 makes it equal to `drivers.id`.
    pub driver_id:    Uuid,
    pub tenant_id:    Uuid,
    pub jurisdiction: String,
}

/// Build the envelope. Split out so the wire contract is tested without a broker.
pub fn registered_event(tenant_id: Uuid, user_id: Uuid, jurisdiction: &str) -> Event<DriverRegisteredPayload> {
    Event::new(
        "logisticos/driver-ops",
        "driver.registered",
        tenant_id,
        DriverRegisteredPayload { driver_id: user_id, tenant_id, jurisdiction: jurisdiction.to_owned() },
    )
}

#[async_trait::async_trait]
pub trait DriverRegistrations: Send + Sync {
    async fn publish_registered(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<()>;
}

pub struct KafkaDriverRegistrations {
    producer:     Arc<KafkaProducer>,
    jurisdiction: String,
}

impl KafkaDriverRegistrations {
    pub fn new(producer: Arc<KafkaProducer>, jurisdiction: String) -> Self {
        Self { producer, jurisdiction }
    }
}

#[async_trait::async_trait]
impl DriverRegistrations for KafkaDriverRegistrations {
    async fn publish_registered(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<()> {
        self.producer
            .publish_event(TOPIC_DRIVER, &registered_event(tenant_id, user_id, &self.jurisdiction))
            .await
    }
}

/// For tests and for a service built without a broker.
pub struct NoopDriverRegistrations;

#[async_trait::async_trait]
impl DriverRegistrations for NoopDriverRegistrations {
    async fn publish_registered(&self, _tenant_id: Uuid, _user_id: Uuid) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Publish, and log rather than fail. Matches field-ops: a broker outage must
/// not refuse a registration that is already saved, and a lost announcement
/// fails open (an unknown compliance verdict does not block work).
/// `TIER=drivers scripts/backfill-courier-compliance-profiles.sh` is the repair.
pub async fn announce(publisher: &dyn DriverRegistrations, tenant_id: Uuid, user_id: Uuid) {
    if let Err(e) = publisher.publish_registered(tenant_id, user_id).await {
        tracing::warn!(
            error = %e, %tenant_id, %user_id,
            "driver registered but driver.registered was not published: no compliance profile until it is replayed",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact JSON compliance's consumer deserialises
    /// (`Event<DriverRegisteredPayload>` with `event_type == "driver.registered"`).
    #[test]
    fn the_envelope_matches_the_compliance_consumer() {
        let (t, u) = (Uuid::new_v4(), Uuid::new_v4());
        let v = serde_json::to_value(registered_event(t, u, "PH")).unwrap();
        assert_eq!(v["event_type"], "driver.registered");
        assert_eq!(v["tenant_id"], t.to_string());
        assert_eq!(v["data"]["driver_id"], u.to_string());
        assert_eq!(v["data"]["tenant_id"], t.to_string());
        assert_eq!(v["data"]["jurisdiction"], "PH");
    }
}
