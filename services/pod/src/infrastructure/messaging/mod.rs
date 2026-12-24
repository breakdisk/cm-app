pub use logisticos_events::consumer::KafkaConsumer;

use async_trait::async_trait;
use logisticos_events::producer::KafkaProducer;

/// Where the outbox relay sends. Kafka outside tests.
#[async_trait]
pub trait EventSink: Send + Sync {
    async fn publish(&self, topic: &str, key: &str, payload: &str) -> anyhow::Result<()>;
}

#[async_trait]
impl EventSink for KafkaProducer {
    async fn publish(&self, topic: &str, key: &str, payload: &str) -> anyhow::Result<()> {
        self.publish_raw(topic, key, payload).await
    }
}
