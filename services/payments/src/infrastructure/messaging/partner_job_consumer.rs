//! Consumes `partner.job.changed` from dispatch and writes what the job earned
//! its store. Nothing else: no wallet, no driver ledger, no event.
//!
//! Safe to repeat (ADR-0020): one insert, keyed per shipment or attempt.

use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::PartnerJobChanged,
    retry::{Permanent, RetryPolicy},
    topics::PARTNER_JOB_CHANGED,
};

use crate::domain::entities::partner_ledger::fee_for;
use crate::infrastructure::db::PartnerLedgerRepo;

pub struct PartnerJobConsumer {
    inner: KafkaConsumer,
    repo:  PartnerLedgerRepo,
}

impl PartnerJobConsumer {
    pub fn new(brokers: &str, group_id: &str, repo: PartnerLedgerRepo) -> anyhow::Result<Self> {
        let inner = KafkaConsumer::new(brokers, &format!("{group_id}-partner-ledger"), &[PARTNER_JOB_CHANGED])
            .context("Failed to create PartnerJobConsumer Kafka client")?
            .with_retry(RetryPolicy::idempotent());
        Ok(Self { inner, repo })
    }

    pub async fn run(self) {
        let repo = self.repo;
        let result = self
            .inner
            .run(move |_topic, json| {
                let repo = repo.clone();
                async move { handle(&repo, json).await }
            })
            .await;
        if let Err(e) = result {
            tracing::error!("PartnerJobConsumer loop exited with error: {e}");
        }
    }
}

async fn handle(repo: &PartnerLedgerRepo, json: serde_json::Value) -> anyhow::Result<()> {
    let event: Event<PartnerJobChanged> = serde_json::from_value(json)
        .context("Failed to deserialise PartnerJobChanged")
        .map_err(Permanent)?;
    if event.tenant_id != event.data.tenant_id {
        return Err(Permanent(anyhow::anyhow!("envelope and payload name different tenants")).into());
    }
    let Some(fee) = fee_for(&event.data).map_err(|why| Permanent(anyhow::anyhow!(why)))? else {
        return Ok(());
    };
    if repo.post_fee(&fee, event.id).await.context("Failed to write store fee")? {
        tracing::info!(
            shipment_id = %fee.shipment_id, carrier_id = %fee.carrier_id,
            entry_type = fee.kind.entry_type(), amount_cents = fee.amount_cents,
            "store fee recorded"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::messaging::test_support::{pool, Broker};
    use logisticos_types::Pagination;
    use rdkafka::{
        consumer::{Consumer, StreamConsumer},
        ClientConfig, Message,
    };
    use uuid::Uuid;

    struct Job {
        id:       Uuid,
        tenant:   Uuid,
        carrier:  Uuid,
        shipment: Uuid,
    }

    impl Job {
        fn new() -> Self {
            Self { id: Uuid::new_v4(), tenant: Uuid::new_v4(), carrier: Uuid::new_v4(), shipment: Uuid::new_v4() }
        }

        fn event(&self, status: &str, attempt: i32, fee: i64, evidence_ok: bool) -> serde_json::Value {
            let data = serde_json::json!({
                "job_id": self.id, "tenant_id": self.tenant, "shipment_id": self.shipment,
                "awb": "AWB-1", "carrier_id": self.carrier, "status": status, "attempt_no": attempt,
                "rate_id": Uuid::new_v4(), "delivery_fee_cents": fee,
                "failed_attempt_fee_cents": 700, "currency": "PHP", "evidence_ok": evidence_ok,
                "version": 1, "occurred_at": "2026-01-01T00:00:00Z",
            });
            serde_json::to_value(Event::new("dispatch", "partner.job.changed", self.tenant, data)).expect("event")
        }

        /// `(entry_type, amount)`, sorted.
        async fn ledger(&self, repo: &PartnerLedgerRepo) -> Vec<(String, i64)> {
            let (rows, _) = repo
                .entries(self.tenant, self.carrier, &Pagination { page: 1, per_page: 50 })
                .await
                .expect("entries");
            let mut out: Vec<_> = rows.into_iter().map(|e| (e.entry_type, e.amount_cents)).collect();
            out.sort();
            out
        }
    }

    #[tokio::test]
    async fn attempts_and_replays_earn_one_fee_each() {
        let Some(pool) = pool().await else { return };
        let repo = PartnerLedgerRepo::new(pool);
        let job = Job::new();
        let events = [
            job.event("failed", 1, 2500, true),
            job.event("failed", 1, 2500, true),
            job.event("at_store", 1, 2500, false),
            job.event("failed", 2, 2500, false),
            job.event("delivered", 3, 2500, false),
            job.event("delivered", 3, 2500, false),
            // A later job or a new rate never adds a second delivery fee.
            job.event("delivered", 4, 9900, false),
        ];
        for e in events {
            handle(&repo, e).await.expect("handled");
        }
        assert_eq!(
            job.ledger(&repo).await,
            vec![("delivery_fee".to_owned(), 2500), ("failed_attempt_fee".to_owned(), 700)]
        );
    }

    #[tokio::test]
    async fn each_job_of_a_shipment_earns_its_own_failed_fee() {
        let Some(pool) = pool().await else { return };
        let repo = PartnerLedgerRepo::new(pool);
        let first = Job::new();
        // The shipment came back and went to another store as a new job.
        let second = Job { id: Uuid::new_v4(), carrier: Uuid::new_v4(), ..first };
        for job in [&first, &second] {
            for status in ["failed", "return_pending", "failed"] {
                handle(&repo, job.event(status, 1, 2500, true)).await.expect("handled");
            }
        }
        for job in [&first, &second] {
            assert_eq!(job.ledger(&repo).await, vec![("failed_attempt_fee".to_owned(), 700)]);
        }

        handle(&repo, first.event("delivered", 2, 2500, false)).await.expect("handled");
        handle(&repo, second.event("delivered", 2, 2500, false)).await.expect("handled");
        assert_eq!(second.ledger(&repo).await.len(), 1, "one delivery fee per shipment");
    }

    #[tokio::test]
    async fn an_unusable_event_is_permanent_and_writes_nothing() {
        let Some(pool) = pool().await else { return };
        let repo = PartnerLedgerRepo::new(pool);
        let job = Job::new();
        let mut no_currency = job.event("delivered", 1, 100, false);
        no_currency["data"].as_object_mut().expect("data").remove("currency");
        let mut other_tenant = job.event("delivered", 1, 100, false);
        other_tenant["tenant_id"] = Uuid::new_v4().to_string().into();
        for e in [
            no_currency,
            other_tenant,
            job.event("delivered", 1, -100, false),
            job.event("delivered", 1, i64::MAX, false),
        ] {
            let err = handle(&repo, e).await.expect_err("refused");
            assert!(Permanent::is(&err), "{err:#}");
        }
        assert!(job.ledger(&repo).await.is_empty());
    }

    #[tokio::test]
    async fn a_negative_amount_reaches_the_dead_letter_topic() {
        let Some(pool) = pool().await else { return };
        let dlq = format!("{PARTNER_JOB_CHANGED}.dlq");
        let broker = Broker::start(&[PARTNER_JOB_CHANGED, &dlq]);
        let job = Job::new();
        let repo = PartnerLedgerRepo::new(pool);
        let consumer = PartnerJobConsumer::new(&broker.addr, "t", repo.clone()).expect("consumer");
        let running = tokio::spawn(consumer.run());

        let reader: StreamConsumer = ClientConfig::new()
            .set("bootstrap.servers", &broker.addr)
            .set("group.id", "dlq-reader")
            .set("auto.offset.reset", "earliest")
            .create()
            .expect("reader");
        reader.subscribe(&[&dlq]).expect("subscribe");
        let event = job.event("delivered", 1, -1, false);
        broker.publish(PARTNER_JOB_CHANGED, event.to_string().as_bytes()).await;

        let letter = tokio::time::timeout(std::time::Duration::from_secs(30), reader.recv())
            .await
            .expect("a dead letter")
            .expect("message");
        let body = String::from_utf8_lossy(letter.payload().expect("payload")).into_owned();
        running.abort();
        assert!(body.contains("PermanentError"), "{body}");
        assert!(job.ledger(&repo).await.is_empty());
    }
}
