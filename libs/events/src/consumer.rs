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

use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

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
        let mut held = Held::default();

        loop {
            let msg = match self.inner.recv().await {
                Ok(msg) => msg,
                Err(e) => {
                    error!("Kafka receive error: {e}");
                    continue;
                }
            };

            let given_up = match held.take(msg.topic(), msg.partition(), msg.offset()) {
                Some(letter) => Some(letter),
                None => self.process(&msg, &mut handler).await,
            };

            if let Some(letter) = given_up {
                if let Err(e) = self.dead_letters.publish(&letter).await {
                    error!(
                        topic = msg.topic(), partition = msg.partition(), offset = msg.offset(),
                        group_id = %self.group_id,
                        "dead letter not published, holding the partition: {e}"
                    );
                    held.keep(letter);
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

/// Dead letters that could not be published yet. Their events are read again,
/// and must not run the handler again.
///
/// Kept per offset rather than one per partition: after a rejoin the partition
/// is read from its committed offset, which can be *before* a held event if an
/// async commit did not land. Dropping the letter there would run the held
/// event's handler a second time, whatever the retry policy says.
#[derive(Default)]
struct Held(HashMap<(String, i32), BTreeMap<i64, DeadLetter>>);

impl Held {
    fn keep(&mut self, letter: DeadLetter) {
        self.0
            .entry((letter.original_topic.clone(), letter.original_partition))
            .or_default()
            .insert(letter.original_offset, letter);
    }

    /// The letter for the event just read, if it has one. Letters before it are
    /// forgotten: the group has committed past them, so another member settled
    /// them while the partition was away. Letters after it stay.
    fn take(&mut self, topic: &str, partition: i32, offset: i64) -> Option<DeadLetter> {
        let key = (topic.to_owned(), partition);
        let letters = self.0.get_mut(&key)?;
        *letters = letters.split_off(&offset);
        let letter = letters.remove(&offset);
        if letters.is_empty() {
            self.0.remove(&key);
        }
        letter
    }
}

fn decode(payload: Option<&[u8]>) -> anyhow::Result<serde_json::Value> {
    let bytes = payload.ok_or_else(|| anyhow::anyhow!("empty payload"))?;
    let text = std::str::from_utf8(bytes).map_err(|e| anyhow::anyhow!("not UTF-8: {e}"))?;
    serde_json::from_str(text).map_err(|e| anyhow::anyhow!("not JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(partition: i32, offset: i64) -> DeadLetter {
        DeadLetter {
            original_topic:         "t".into(),
            original_partition:     partition,
            original_offset:        offset,
            original_key_bytes:     None,
            original_payload_bytes: None,
            consumer_group:         "g".into(),
            error_type:             DeadLetterReason::HandlerError,
            error_message:          String::new(),
            retry_count:            0,
            failed_at:              chrono::Utc::now(),
        }
    }

    fn take(held: &mut Held, partition: i32, offset: i64) -> Option<i64> {
        held.take("t", partition, offset).map(|l| l.original_offset)
    }

    #[test]
    fn a_held_letter_survives_rereading_an_earlier_event() {
        let mut held = Held::default();
        held.keep(letter(0, 7));
        assert_eq!(take(&mut held, 0, 5), None);
        // The earlier event can end up held as well.
        held.keep(letter(0, 5));
        assert_eq!(take(&mut held, 0, 5), Some(5));
        assert_eq!(take(&mut held, 0, 6), None);
        assert_eq!(take(&mut held, 0, 7), Some(7));
        assert_eq!(take(&mut held, 0, 7), None);
    }

    #[test]
    fn a_letter_the_group_has_moved_past_is_forgotten() {
        let mut held = Held::default();
        held.keep(letter(0, 7));
        assert_eq!(take(&mut held, 0, 8), None);
        assert_eq!(take(&mut held, 0, 7), None);
        assert!(held.0.is_empty());
    }

    #[test]
    fn other_partitions_are_left_alone() {
        let mut held = Held::default();
        held.keep(letter(0, 7));
        assert_eq!(take(&mut held, 1, 9), None);
        assert_eq!(take(&mut held, 0, 7), Some(7));
    }
}
