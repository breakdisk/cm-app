//! Where an event goes when its consumer gave up on it.
//!
//! One topic per source topic, named `<source>.dlq` (ADR-0006), holding a JSON
//! envelope around the original bytes. See ADR-0020.

use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use rdkafka::{
    config::ClientConfig,
    producer::{FutureProducer, FutureRecord},
    util::Timeout,
};
use serde::{Deserialize, Serialize};

/// Enough to diagnose; an error that embeds a whole response body must not push
/// the dead letter over the broker's message size limit.
const MAX_ERROR_CHARS: usize = 2_000;

/// The dead-letter topic for `topic`. Must be created by
/// `scripts/create-kafka-topics.sh`; `scripts/check-kafka-topics.sh` enforces it.
#[must_use]
pub fn dead_letter_topic(topic: &str) -> String {
    format!("{topic}.dlq")
}

/// Why an event was dead-lettered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeadLetterReason {
    /// Empty, not UTF-8 or not JSON. The handler never ran.
    InvalidPayload,
    /// The handler said no retry could help (`Permanent`).
    PermanentError,
    /// The handler failed on every allowed attempt.
    HandlerError,
    /// The handler was still running when its time budget ended. What it did
    /// before that is unknown.
    HandlerTimeout,
}

/// ADR-0006 section 6's DLQ schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadLetter {
    pub original_topic:         String,
    pub original_partition:     i32,
    pub original_offset:        i64,
    /// Base64. `None` for a message without a key.
    pub original_key_bytes:     Option<String>,
    /// Base64 of the payload exactly as received. `None` for a null payload.
    pub original_payload_bytes: Option<String>,
    /// The group that gave up. Other groups may have handled this event fine.
    pub consumer_group:         String,
    pub error_type:             DeadLetterReason,
    pub error_message:          String,
    /// Retries after the first attempt.
    pub retry_count:            u32,
    pub failed_at:              chrono::DateTime<chrono::Utc>,
}

impl DeadLetter {
    /// The original payload bytes, for replay or inspection.
    pub fn payload(&self) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self.original_payload_bytes.as_deref().map(|p| BASE64.decode(p)).transpose()?)
    }
}

pub(crate) fn encode(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

pub(crate) fn truncate(message: &str) -> String {
    message.chars().take(MAX_ERROR_CHARS).collect()
}

pub(crate) struct DeadLetterQueue {
    producer: FutureProducer,
}

impl DeadLetterQueue {
    pub(crate) fn new(brokers: &str) -> anyhow::Result<Self> {
        let producer: FutureProducer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            // Stricter than `KafkaProducer`: once this is acknowledged the
            // source offset is committed, and nothing reads the original again.
            .set("acks", "all")
            .set("message.timeout.ms", "5000")
            .set("compression.type", "lz4")
            // base64 grows a payload by a third and compresses badly, so the
            // 1 MB default would refuse a large event that its source topic
            // accepted, and an unpublishable letter holds its partition. The
            // topics are created with the matching `max.message.bytes`.
            .set("message.max.bytes", "4194304")
            .create()?;
        Ok(Self { producer })
    }

    /// Returns once the broker has acknowledged the letter. Bounded at about 10s.
    pub(crate) async fn publish(&self, letter: &DeadLetter) -> anyhow::Result<()> {
        let body = serde_json::to_string(letter)?;
        let topic = dead_letter_topic(&letter.original_topic);
        // The origin, so a letter published twice (a lost acknowledgement) is
        // recognisable as one event.
        let key = format!(
            "{}:{}:{}",
            letter.consumer_group, letter.original_partition, letter.original_offset,
        );
        self.producer
            .send(
                FutureRecord::to(&topic).key(&key).payload(&body),
                Timeout::After(Duration::from_secs(5)),
            )
            .await
            .map_err(|(e, _)| anyhow::anyhow!("dead letter publish to {topic} failed: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_envelope_survives_json_and_keeps_the_original_bytes() {
        let raw = [0xff, 0x00, b'{'];
        let letter = DeadLetter {
            original_topic:         "a.b".into(),
            original_partition:     2,
            original_offset:        42,
            original_key_bytes:     None,
            original_payload_bytes: Some(encode(&raw)),
            consumer_group:         "g".into(),
            error_type:             DeadLetterReason::InvalidPayload,
            error_message:          "not UTF-8".into(),
            retry_count:            0,
            failed_at:              chrono::Utc::now(),
        };
        let json = serde_json::to_string(&letter).expect("serialises");
        let back: DeadLetter = serde_json::from_str(&json).expect("round trips");
        assert_eq!(back, letter);
        assert_eq!(back.payload().expect("base64"), Some(raw.to_vec()));
    }

    #[test]
    fn a_long_error_is_cut_on_a_character_boundary() {
        assert_eq!(truncate(&"é".repeat(5_000)).chars().count(), MAX_ERROR_CHARS);
    }

    #[test]
    fn the_topic_name_follows_adr_0006() {
        assert_eq!(dead_letter_topic("logisticos.pod.captured"), "logisticos.pod.captured.dlq");
    }
}
