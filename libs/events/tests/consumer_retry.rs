//! What becomes of an event whose handler fails, against rdkafka's in-process
//! broker. Every test gets its own broker, so topic and group names can repeat.
//!
//! Restarts are checked through the group's committed offset, which is where a
//! restarted consumer resumes. Actually restarting proves nothing quickly: this
//! broker keeps a departed member for 45s, so a new one reads nothing and an
//! "it read nothing again" assertion passes whatever was committed.

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use logisticos_events::{
    consumer::KafkaConsumer,
    dead_letter::{DeadLetter, DeadLetterReason},
    retry::{Permanent, RetryPolicy},
};
use rdkafka::{
    consumer::{Consumer, StreamConsumer},
    mocking::MockCluster,
    producer::{DefaultProducerContext, FutureProducer, FutureRecord},
    types::{RDKafkaApiKey, RDKafkaRespErr},
    ClientConfig, Message, Offset, TopicPartitionList,
};
use serde_json::{json, Value};

const TOPIC: &str = "orders";
const GROUP: &str = "test-group";

/// Long enough for a group join on the mock broker (about 3s) plus the work.
const PATIENCE: Duration = Duration::from_secs(30);

struct Broker {
    cluster: MockCluster<'static, DefaultProducerContext>,
    addr:    String,
}

impl Broker {
    fn start() -> Self {
        let cluster = MockCluster::new(1).expect("mock broker");
        for t in [TOPIC, "orders.dlq"] {
            cluster.create_topic(t, 1, 1).expect("topic");
        }
        let addr = cluster.bootstrap_servers();
        Self { cluster, addr }
    }

    async fn publish(&self, payloads: &[&[u8]]) {
        let producer: FutureProducer = ClientConfig::new()
            .set("bootstrap.servers", &self.addr)
            .create()
            .expect("producer");
        for p in payloads {
            producer
                .send(FutureRecord::to(TOPIC).key("k1").payload(*p), Duration::from_secs(5))
                .await
                .expect("publish");
        }
    }

    fn consumer(&self, retry: RetryPolicy) -> KafkaConsumer {
        KafkaConsumer::new(&self.addr, GROUP, &[TOPIC]).expect("consumer").with_retry(retry)
    }

    async fn dead_letters(&self, want: usize) -> Vec<DeadLetter> {
        let c: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", &self.addr)
            .set("group.id", "dlq-reader")
            .set("auto.offset.reset", "earliest")
            .create()
            .expect("dlq reader");
        c.subscribe(&["orders.dlq"]).expect("subscribe");
        let mut out = Vec::new();
        let _ = tokio::time::timeout(PATIENCE, async {
            while out.len() < want {
                let Ok(m) = c.recv().await else { continue };
                out.push(serde_json::from_slice(m.payload().expect("payload")).expect("envelope"));
            }
        })
        .await;
        // One too many would be a bug as much as one too few.
        if let Ok(Ok(m)) = tokio::time::timeout(Duration::from_secs(2), c.recv()).await {
            out.push(serde_json::from_slice(m.payload().expect("payload")).expect("envelope"));
        }
        out
    }

    /// Where a restarted consumer in the group would resume. `None` if nothing
    /// has been committed, which means from the beginning.
    fn resumes_at(&self) -> Option<i64> {
        let c: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", &self.addr)
            .set("group.id", GROUP)
            .create()
            .expect("offset reader");
        let mut tpl = TopicPartitionList::new();
        tpl.add_partition_offset(TOPIC, 0, Offset::Invalid).expect("partition");
        let tpl = c.committed_offsets(tpl, Duration::from_secs(5)).expect("committed offsets");
        match tpl.find_partition(TOPIC, 0).expect("partition").offset() {
            Offset::Offset(o) => Some(o),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Value>>>);

impl Seen {
    /// Records `v`, returning how many times it has now been seen.
    fn push(&self, v: Value) -> usize {
        let mut g = self.0.lock().expect("lock");
        g.push(v.clone());
        g.iter().filter(|x| **x == v).count()
    }
    fn all(&self) -> Vec<Value> {
        self.0.lock().expect("lock").clone()
    }
}

/// Runs until `seen` holds `want` events, then a moment more so an extra one
/// would show and the async commit can land.
async fn run_until<F, Fut>(seen: &Seen, want: usize, c: &KafkaConsumer, h: F)
where
    F: FnMut(String, Value) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let done = async {
        while seen.all().len() < want {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    };
    tokio::select! {
        r = c.run(h) => panic!("consumer stopped: {r:?}"),
        () = done => {}
        () = tokio::time::sleep(PATIENCE) => {}
    }
}

fn quick(retries: u32) -> RetryPolicy {
    RetryPolicy::new(retries, Duration::from_millis(20), 2, Duration::from_secs(5))
}

/// The original bug: 1 fails once, 2 succeeds, and 1 was never seen again, not
/// even after a restart.
#[tokio::test]
async fn a_transient_failure_is_retried_and_then_succeeds() {
    let b = Broker::start();
    b.publish(&[b"1", b"2"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 4, &b.consumer(quick(3)), move |_, v| {
        let n = s.push(v.clone());
        async move {
            anyhow::ensure!(v != 1 || n > 2, "db blip {n}");
            Ok(())
        }
    })
    .await;

    // In order: 2 does not overtake 1 while 1 is being retried.
    assert_eq!(seen.all(), [json!(1), json!(1), json!(1), json!(2)]);
    assert!(b.dead_letters(0).await.is_empty(), "nothing was given up on");
    assert_eq!(b.resumes_at(), Some(2), "both are committed");
}

#[tokio::test]
async fn an_event_that_never_succeeds_is_dead_lettered_and_does_not_block_the_next() {
    let b = Broker::start();
    b.publish(&[b"{\"id\":1}", b"{\"id\":2}"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 4, &b.consumer(quick(2)), move |_, v| {
        s.push(v.clone());
        async move {
            if v["id"] == 1 {
                return Err(anyhow::anyhow!("lock timeout").context("saving order"));
            }
            Ok(())
        }
    })
    .await;

    let id = |n| json!({ "id": n });
    assert_eq!(seen.all(), [id(1), id(1), id(1), id(2)], "one attempt, two retries, then on");

    let letters = b.dead_letters(1).await;
    assert_eq!(letters.len(), 1);
    let l = &letters[0];
    assert_eq!((l.original_topic.as_str(), l.original_partition, l.original_offset), (TOPIC, 0, 0));
    assert_eq!(l.consumer_group, GROUP);
    assert_eq!(l.error_type, DeadLetterReason::HandlerError);
    assert_eq!(l.error_message, "saving order: lock timeout");
    assert_eq!(l.retry_count, 2);
    assert_eq!(l.payload().expect("base64").as_deref(), Some(&b"{\"id\":1}"[..]));
    assert!(l.original_key_bytes.is_some());

    assert_eq!(b.resumes_at(), Some(2), "the dead-lettered offset is committed");
}

/// The default, for handlers that are not safe to run twice.
#[tokio::test]
async fn without_a_retry_policy_a_failing_handler_runs_exactly_once() {
    let b = Broker::start();
    b.publish(&[b"1", b"2"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    let c = KafkaConsumer::new(&b.addr, GROUP, &[TOPIC]).expect("consumer");
    run_until(&seen, 2, &c, move |_, v| {
        s.push(v.clone());
        async move {
            anyhow::ensure!(v != 1, "receipt already half issued");
            Ok(())
        }
    })
    .await;
    drop(c);

    assert_eq!(seen.all(), [json!(1), json!(2)]);
    let letters = b.dead_letters(1).await;
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].retry_count, 0);
    assert_eq!(b.resumes_at(), Some(2));
}

#[tokio::test]
async fn a_permanent_error_is_not_retried() {
    let b = Broker::start();
    b.publish(&[b"1"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 1, &b.consumer(quick(3)), move |_, v| {
        s.push(v);
        async { Err(Permanent(anyhow::anyhow!("no shipment_id")).into()) }
    })
    .await;

    assert_eq!(seen.all().len(), 1);
    let letters = b.dead_letters(1).await;
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].error_type, DeadLetterReason::PermanentError);
    assert_eq!(letters[0].error_message, "no shipment_id");
}

#[tokio::test]
async fn unreadable_payloads_are_dead_lettered_and_committed() {
    let b = Broker::start();
    b.publish(&[&[0xff, 0xfe], b"{not json", b"1"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 1, &b.consumer(quick(3)), move |_, v| {
        s.push(v);
        async { Ok(()) }
    })
    .await;

    assert_eq!(seen.all(), [json!(1)], "the handler saw only the readable one");
    let letters = b.dead_letters(2).await;
    assert_eq!(letters.len(), 2);
    assert!(letters.iter().all(|l| l.error_type == DeadLetterReason::InvalidPayload));
    assert_eq!(letters[0].payload().expect("base64").as_deref(), Some(&[0xff, 0xfe][..]));
    assert!(letters[1].error_message.starts_with("not JSON"), "{}", letters[1].error_message);
    assert_eq!(b.resumes_at(), Some(3));
}

/// The budget spans retries: the first attempt fails quickly, the second hangs
/// and is cut off when the budget ends, and there is no third.
#[tokio::test]
async fn a_hung_handler_is_cut_off_and_dead_lettered() {
    let b = Broker::start();
    b.publish(&[b"1", b"2"]).await;

    let seen = Seen::default();
    let s = seen.clone();
    let policy = RetryPolicy::new(3, Duration::from_millis(20), 1, Duration::from_millis(500));
    run_until(&seen, 3, &b.consumer(policy), move |_, v| {
        let n = s.push(v.clone());
        async move {
            if v == 1 {
                anyhow::ensure!(n > 1, "quick failure");
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    })
    .await;

    assert_eq!(seen.all(), [json!(1), json!(1), json!(2)]);
    let letters = b.dead_letters(1).await;
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0].error_type, DeadLetterReason::HandlerTimeout);
    assert_eq!(letters[0].retry_count, 1);
    assert_eq!(b.resumes_at(), Some(2));
}

/// The dead letter is the only record left, so an event must not be passed by
/// until it exists, and waiting for it must not run the handler again.
#[tokio::test]
async fn a_dead_letter_that_cannot_be_published_holds_the_partition() {
    let b = Broker::start();
    b.publish(&[b"1", b"2"]).await;
    let denied = RDKafkaRespErr::RD_KAFKA_RESP_ERR_TOPIC_AUTHORIZATION_FAILED;
    b.cluster.request_errors(RDKafkaApiKey::Produce, &[denied, denied]);

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 2, &b.consumer(RetryPolicy::no_retry()), move |_, v| {
        s.push(v.clone());
        async move {
            anyhow::ensure!(v != 1, "broken");
            Ok(())
        }
    })
    .await;

    assert_eq!(seen.all(), [json!(1), json!(2)], "1 ran once, and 2 waited for its letter");
    assert_eq!(b.dead_letters(1).await.len(), 1);
    assert_eq!(b.resumes_at(), Some(2));
}

/// Killed before the dead letter exists: the event must come back.
#[tokio::test]
async fn an_event_with_no_dead_letter_yet_survives_a_restart() {
    let b = Broker::start();
    b.publish(&[b"1", b"2"]).await;
    let denied = RDKafkaRespErr::RD_KAFKA_RESP_ERR_TOPIC_AUTHORIZATION_FAILED;
    b.cluster.request_errors(RDKafkaApiKey::Produce, &[denied; 200]);

    let seen = Seen::default();
    let s = seen.clone();
    run_until(&seen, 1, &b.consumer(RetryPolicy::no_retry()), move |_, v| {
        s.push(v);
        async { anyhow::bail!("broken") }
    })
    .await;
    assert_eq!(seen.all(), [json!(1)], "2 is not reached while 1 has no letter");

    assert_eq!(b.resumes_at(), None, "a restart reads 1 again");
}
