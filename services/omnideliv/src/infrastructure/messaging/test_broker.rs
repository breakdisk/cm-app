//! An in-process broker, so a test reads back what a publisher actually sent.

use std::{sync::Arc, time::{Duration, Instant}};

use logisticos_events::producer::KafkaProducer;
use rdkafka::{
    consumer::{BaseConsumer, Consumer},
    mocking::MockCluster,
    producer::DefaultProducerContext,
    ClientConfig, Message, Offset, TopicPartitionList,
};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(10);

pub(crate) struct Broker {
    cluster: MockCluster<'static, DefaultProducerContext>,
}

impl Broker {
    pub fn new() -> Self {
        Self { cluster: MockCluster::new(1).expect("mock kafka cluster") }
    }

    pub fn producer(&self) -> Arc<KafkaProducer> {
        Arc::new(KafkaProducer::new(&self.cluster.bootstrap_servers()).expect("producer"))
    }

    /// Everything on `topic`, oldest first within one key. A publish is
    /// acknowledged before it returns, so the watermarks are the exact count.
    pub fn read(&self, topic: &str) -> Vec<serde_json::Value> {
        let consumer: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", self.cluster.bootstrap_servers())
            .set("group.id", "test-reader")
            .set("enable.auto.commit", "false")
            .create()
            .expect("consumer");

        let metadata = consumer.fetch_metadata(Some(topic), WAIT).expect("metadata");
        let mut partitions = TopicPartitionList::new();
        let mut total = 0;
        for p in metadata.topics()[0].partitions() {
            let (low, high) = consumer.fetch_watermarks(topic, p.id(), WAIT).expect("watermarks");
            total += usize::try_from(high - low).expect("message count");
            partitions.add_partition_offset(topic, p.id(), Offset::Beginning).expect("partition");
        }
        consumer.assign(&partitions).expect("assign");

        let mut read = Vec::with_capacity(total);
        let deadline = Instant::now() + WAIT;
        while read.len() < total {
            assert!(Instant::now() < deadline, "read {} of {total} on {topic}", read.len());
            if let Some(message) = consumer.poll(Duration::from_millis(100)) {
                let message = message.expect("message");
                read.push(serde_json::from_slice(message.payload().expect("payload")).expect("json"));
            }
        }
        read
    }
}

/// The envelope id as engagement reads it: a top-level, non-nil UUID string.
pub(crate) fn id_of(event: &serde_json::Value) -> Uuid {
    let id: Uuid = event["id"]
        .as_str()
        .unwrap_or_else(|| panic!("event carries no id: {event}"))
        .parse()
        .expect("id is a uuid");
    assert!(!id.is_nil());
    id
}

/// The event as it was before it carried an id.
pub(crate) fn without_id(mut event: serde_json::Value) -> serde_json::Value {
    event.as_object_mut().expect("object").remove("id");
    event
}
