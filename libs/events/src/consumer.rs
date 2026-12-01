//! Kafka consumer helper.
//! Each service creates a ConsumerGroup pointing at its subscribed topics.
//!
//! # What happens to an event whose handler fails
//!
//! Leaving its offset uncommitted does **not** get it redelivered. The client's
//! in-memory position has already moved past it, and committing the next event
//! on that partition commits past it for good. So every event ends in one of
//! two ways, and only then is its offset committed:
//!
//! 1. the handler returned `Ok`, possibly after retries, or
//! 2. a dead letter was acknowledged by the broker on `<topic>.dlq`.
//!
//! If neither has happened the offset is not committed and the position does
//! not advance. See ADR-0020.

use std::{collections::HashMap, time::Duration};

use rdkafka::{
    config::ClientConfig,
    consumer::{CommitMode, Consumer, StreamConsumer},
    message::BorrowedMessage,
    Message, Offset,
};
use tracing::{error, info, warn};

use crate::dead_letter::{self, DeadLetter, DeadLetterQueue, DeadLetterReason};
use crate::retry::{Permanent, RetryPolicy, MAX_POLL_INTERVAL};

/// How long to wait before re-reading an event whose dead letter could not be
/// published, so an unreachable broker is not hammered.
const DEAD_LETTER_RETRY_DELAY: Duration = Duration::from_secs(1);

const SEEK_TIMEOUT: Duration = Duration::from_secs(1);

pub struct KafkaConsumer {
    inner:        StreamConsumer,
    group_id:     String,
    topics:       Vec<String>,
    retry:        RetryPolicy,
    dead_letters: DeadLetterQueue,
}

impl KafkaConsumer {
    /// A consumer that runs each handler once and dead-letters a failure. Add
    /// [`with_retry`](Self::with_retry) if the handler is safe to run again.
    pub fn new(brokers: &str, group_id: &str, topics: &[&str]) -> anyhow::Result<Self> {
        let consumer: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", group_id)
            .set("enable.auto.commit", "false")   // manual commit for at-least-once delivery
            .set("auto.offset.reset", "earliest")
            .set("max.poll.interval.ms", MAX_POLL_INTERVAL.as_millis().to_string())
            .create()?;

        consumer.subscribe(topics)?;
        info!(group_id, ?topics, "Kafka consumer subscribed");

        Ok(Self {
            inner:        consumer,
            group_id:     group_id.to_owned(),
            topics:       topics.iter().map(|t| (*t).to_owned()).collect(),
            retry:        RetryPolicy::no_retry(),
            dead_letters: DeadLetterQueue::new(brokers)?,
        })
    }

    /// Retry a failing handler before dead-lettering. Read
    /// [`RetryPolicy::idempotent`] before calling this: the handler must be safe
    /// to run again after failing at any point. ADR-0020 lists each consumer.
    #[must_use]
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Process messages in a loop, calling `handler` for each.
    ///
    /// The offset is committed once the handler returns `Ok`, or once the event
    /// is safely on its dead-letter topic. A handler still running when the
    /// policy's budget is spent is dropped where it stands.
    pub async fn run<F, Fut>(&self, mut handler: F) -> anyhow::Result<()>
    where
        F: FnMut(String, serde_json::Value) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        // Events whose handling is over but whose dead letter is not published
        // yet, by topic and partition. They are read again, and must not run
        // the handler again.
        let mut held: HashMap<(String, i32), DeadLetter> = HashMap::new();

        loop {
            let msg = match self.inner.recv().await {
                Ok(msg) => msg,
                Err(e) => {
                    error!("Kafka receive error: {e}");
                    continue;
                }
            };

            let partition = (msg.topic().to_owned(), msg.partition());
            let given_up = match held.remove(&partition) {
                Some(letter) if letter.original_offset == msg.offset() => Some(letter),
                // Another member finished it while the partition was away.
                Some(_) | None => self.process(&msg, &mut handler).await,
            };

            if let Some(letter) = given_up {
                if let Err(e) = self.dead_letters.publish(&letter).await {
                    error!(
                        topic = msg.topic(), partition = msg.partition(), offset = msg.offset(),
                        group_id = %self.group_id,
                        "dead letter not published, holding the partition: {e}"
                    );
                    held.insert(partition, letter);
                    self.rewind(&msg);
                    tokio::time::sleep(DEAD_LETTER_RETRY_DELAY).await;
                    continue;
                }
                error!(
                    topic = msg.topic(), partition = msg.partition(), offset = msg.offset(),
                    group_id = %self.group_id, reason = ?letter.error_type,
                    retries = letter.retry_count, err = %letter.error_message,
                    "event dead-lettered"
                );
            }

            if let Err(e) = self.inner.commit_message(&msg, CommitMode::Async) {
                warn!("Kafka commit failed: {e}");
            }
        }
    }

    /// Runs the handler under the retry policy. `None` means it succeeded;
    /// otherwise the letter to send.
    async fn process<F, Fut>(
        &self,
        msg: &BorrowedMessage<'_>,
        handler: &mut F,
    ) -> Option<DeadLetter>
    where
        F: FnMut(String, serde_json::Value) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        let json = match decode(msg.payload()) {
            Ok(v) => v,
            Err(e) => return Some(self.letter(msg, DeadLetterReason::InvalidPayload, &e, 0)),
        };

        let started = tokio::time::Instant::now();
        let deadline = started + self.retry.budget();
        let mut retries = 0;
        loop {
            let attempt = handler(msg.topic().to_owned(), json.clone());
            let err = match tokio::time::timeout_at(deadline, attempt).await {
                Ok(Ok(())) => {
                    if retries > 0 {
                        info!(topic = msg.topic(), offset = msg.offset(), retries,
                            "handler succeeded after retry");
                    }
                    return None;
                }
                Ok(Err(e)) => e,
                Err(_) => {
                    let e = anyhow::anyhow!("handler still running after {:?}", self.retry.budget());
                    return Some(self.letter(msg, DeadLetterReason::HandlerTimeout, &e, retries));
                }
            };

            if Permanent::is(&err) {
                return Some(self.letter(msg, DeadLetterReason::PermanentError, &err, retries));
            }
            let Some(wait) = self.retry.next_wait(retries + 1, started.elapsed()) else {
                return Some(self.letter(msg, DeadLetterReason::HandlerError, &err, retries));
            };
            retries += 1;
            warn!(
                topic = msg.topic(), partition = msg.partition(), offset = msg.offset(),
                group_id = %self.group_id, retry = retries, ?wait,
                "handler failed, retrying: {err:#}"
            );
            tokio::time::sleep(wait).await;
        }
    }

    fn letter(
        &self,
        msg: &BorrowedMessage<'_>,
        reason: DeadLetterReason,
        err: &anyhow::Error,
        retries: u32,
    ) -> DeadLetter {
        DeadLetter {
            original_topic:         msg.topic().to_owned(),
            original_partition:     msg.partition(),
            original_offset:        msg.offset(),
            original_key_bytes:     msg.key().map(dead_letter::encode),
            original_payload_bytes: msg.payload().map(dead_letter::encode),
            consumer_group:         self.group_id.clone(),
            error_type:             reason,
            error_message:          dead_letter::truncate(&format!("{err:#}")),
            retry_count:            retries,
            failed_at:              chrono::Utc::now(),
        }
    }

    /// Puts the position back on `msg`, so it is the next event read from its
    /// partition and nothing after it can be committed first.
    fn rewind(&self, msg: &BorrowedMessage<'_>) {
        let Err(e) = self.inner.seek(
            msg.topic(), msg.partition(), Offset::Offset(msg.offset()), SEEK_TIMEOUT,
        ) else {
            return;
        };
        // Usually the partition was revoked meanwhile, and its new owner starts
        // from the committed offset. If we do still own it, rejoining the group
        // has the same effect; continuing without either would skip the event.
        warn!(topic = msg.topic(), partition = msg.partition(), offset = msg.offset(),
            "seek failed, rejoining the group: {e}");
        self.inner.unsubscribe();
        let topics: Vec<&str> = self.topics.iter().map(String::as_str).collect();
        if let Err(e) = self.inner.subscribe(&topics) {
            error!(group_id = %self.group_id, "could not resubscribe: {e}");
        }
    }
}

fn decode(payload: Option<&[u8]>) -> anyhow::Result<serde_json::Value> {
    let bytes = payload.ok_or_else(|| anyhow::anyhow!("empty payload"))?;
    let text = std::str::from_utf8(bytes).map_err(|e| anyhow::anyhow!("not UTF-8: {e}"))?;
    serde_json::from_str(text).map_err(|e| anyhow::anyhow!("not JSON: {e}"))
}
