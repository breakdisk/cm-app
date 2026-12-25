//! Kafka consumer for `logisticos.order.shipment.cancelled`.
//!
//! order-intake publishes this event for every cancellation reason —
//! merchant/customer-initiated cancel (`ShipmentService::cancel`) and the
//! payment-expiry sweep (`ShipmentService::sweep_expired_payments`) alike.
//! If the cancelled shipment has an open `shipping_fee` card page, close it,
//! so a later payment is returned. If it had a captured intent, refund it. A
//! shipment that was never paid online (the common case — cash at pickup) has
//! neither and this handler is a no-op.
//!
//! # Refund-failure handling
//!
//! A refund failure is logged and swallowed (the handler still returns
//! `Ok(())`, so the Kafka offset commits) rather than propagated:
//!
//! 1. The shipment cancellation itself is already durable in order-intake
//!    regardless of what this consumer does — there is nothing to roll back.
//! 2. The refund has its own durable retry, below, which outlasts the consumer's
//!    few seconds of it (ADR-0020).
//!
//! Failures before the obligation is recorded (a database error) do propagate,
//! and are retried: nothing has happened yet that a second run could repeat.
//!
//! `PaymentIntentService::refund` marks the intent `Refunded` locally only
//! *after* the gateway call succeeds. A refused refund leaves the intent
//! `Captured`; one with no clear answer leaves it `refunding` until the claim's
//! lease ends. The backstop for both:
//! `intent_repo.mark_refund_requested` (below) durably records the
//! obligation, **before** the gateway call is attempted — so it survives a
//! crash mid-call, not only a call that returns an error — and
//! `PaymentIntentService::sweep_pending_refunds` (spawned in `bootstrap.rs`
//! on an interval, symmetric to `sweep_expired`) retries every such intent
//! with that field set. The `error!` log below is what makes a
//! given failure visible immediately; the sweep is what makes it eventually
//! self-healing.

use std::sync::Arc;
use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    retry::{Permanent, RetryPolicy},
    topics,
};
use uuid::Uuid;

use crate::application::services::payment_intent_service::CloseOutcome;
use crate::application::services::PaymentIntentService;
use crate::domain::repositories::PaymentIntentRepository;
use crate::domain::value_objects::refund_decision::{refund_decision, RefundDecision};

pub struct ShipmentCancelledConsumer {
    inner: KafkaConsumer,
    intent_repo: Arc<dyn PaymentIntentRepository>,
    intent_service: Arc<PaymentIntentService>,
}

impl ShipmentCancelledConsumer {
    pub fn new(
        brokers: &str,
        group_id: &str,
        intent_repo: Arc<dyn PaymentIntentRepository>,
        intent_service: Arc<PaymentIntentService>,
    ) -> anyhow::Result<Self> {
        let inner = KafkaConsumer::new(
            brokers,
            &format!("{group_id}-shipment-cancelled"),
            &[topics::SHIPMENT_CANCELLED],
        )
        .context("Failed to create ShipmentCancelledConsumer Kafka client")?
        .with_retry(RetryPolicy::idempotent());
        Ok(Self { inner, intent_repo, intent_service })
    }

    pub async fn run(self) {
        let intent_repo = self.intent_repo;
        let intent_service = self.intent_service;

        let result = self.inner.run(move |_topic, json| {
            let intent_repo = Arc::clone(&intent_repo);
            let intent_service = Arc::clone(&intent_service);
            async move { handle(json, &*intent_repo, &intent_service).await }
        }).await;

        if let Err(e) = result {
            tracing::error!("ShipmentCancelledConsumer loop exited with error: {e}");
        }
    }
}

async fn handle(
    json: serde_json::Value,
    intent_repo: &dyn PaymentIntentRepository,
    intent_service: &PaymentIntentService,
) -> anyhow::Result<()> {
    let data = json.get("data").cloned().unwrap_or_else(|| json.clone());
    let shipment_id: Uuid = data
        .get("shipment_id")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| Permanent(anyhow::anyhow!("shipment.cancelled event missing/invalid shipment_id")))?;

    // A card page still open can be paid after this, so close it first. One
    // found already paid is picked up as captured below. A bank that cannot be
    // asked is an error, and the event is retried.
    while let Some(open) = intent_repo
        .find_open_by_reference("shipping_fee", "shipment", shipment_id)
        .await?
    {
        if intent_service.close_unpaid(open.id).await? == CloseOutcome::Paid {
            break;
        }
    }

    let Some(intent) = intent_repo
        .find_captured_by_reference("shipping_fee", "shipment", shipment_id)
        .await?
    else {
        tracing::debug!(shipment_id = %shipment_id, "shipment cancelled — no captured shipping_fee intent, nothing to refund");
        return Ok(());
    };

    // How much is kept. order-intake sends a rate, never an amount: it cannot
    // reliably know what was captured, and this service can. An event from an
    // order-intake that predates the penalty policy carries no `retention_bps`,
    // and those were always full refunds. A field that is present but not an
    // integer is an error, never a silent fall-through to a full refund.
    let retention_bps = match data.get("retention_bps") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(|| {
            Permanent(anyhow::anyhow!("shipment.cancelled for {shipment_id} has a non-integer retention_bps: {v}"))
        })?),
    };

    let owed = match refund_decision(intent.captured_or_full(), retention_bps)
        .map_err(|e| Permanent(anyhow::anyhow!("shipment.cancelled for {shipment_id}: {e}")))?
    {
        RefundDecision::None => {
            tracing::info!(
                shipment_id = %shipment_id,
                intent_id = %intent.id,
                "shipment cancelled with the full amount retained — nothing to refund",
            );
            return Ok(());
        }
        RefundDecision::Full => None,
        RefundDecision::Partial(cents) => Some(cents),
    };

    // Durably record the obligation, with its amount, BEFORE attempting the
    // gateway call, so a crash between this line and `refund()` completing still
    // leaves it discoverable by `sweep_pending_refunds` on the next tick — and
    // the sweep retries that same amount, never a full refund. See the module
    // doc comment above.
    intent_repo.mark_refund_requested(intent.id, owed).await?;

    if let Err(e) = intent_service.refund(intent.id).await {
        tracing::error!(
            shipment_id = %shipment_id,
            intent_id = %intent.id,
            error = %e,
            "refund failed after shipment cancellation — needs manual follow-up",
        );
        // Deliberately Ok(()) here — see the module doc comment. The obligation
        // is recorded, so the pending-refund sweep picks it up.
    } else {
        tracing::info!(shipment_id = %shipment_id, intent_id = %intent.id, "refunded captured shipping_fee intent for cancelled shipment");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    //! Kafka is real (in-process `MockCluster`), not stubbed — mirrors
    //! `payment_intent_service.rs`'s own test module: `PaymentIntentService`
    //! takes a concrete `Arc<KafkaProducer>`, not a trait object, so a
    //! hand-rolled fake publisher isn't an option without changing that
    //! service's constructor signature (out of scope here).

    use std::collections::HashMap;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use chrono::Utc;
    use logisticos_events::producer::KafkaProducer;

    use super::*;
    use crate::application::services::payment_intent_service::INTENT_TTL;
    use crate::domain::entities::{PaymentIntent, PaymentIntentStatus};
    use crate::domain::repositories::payment_gateway::{CreateSessionRequest, GatewaySession, OrderOutcome, PaymentGateway, WebhookEvent};

    fn test_kafka_producer() -> Arc<KafkaProducer> {
        use rdkafka::mocking::MockCluster;
        let cluster = MockCluster::new(1).expect("mock kafka cluster");
        let brokers = cluster.bootstrap_servers();
        // Leak the cluster so it outlives the producer for the duration of the
        // test — acceptable for a short-lived test process.
        Box::leak(Box::new(cluster));
        Arc::new(KafkaProducer::new(&brokers).expect("kafka producer over mock cluster"))
    }

    // ── Fake PaymentIntentRepository ────────────────────────────────────────

    #[derive(Default)]
    struct FakeRepo {
        intents: Mutex<HashMap<Uuid, PaymentIntent>>,
    }

    impl FakeRepo {
        fn seed(&self, intent: PaymentIntent) {
            self.intents.lock().unwrap().insert(intent.id, intent);
        }
    }

    #[async_trait]
    impl PaymentIntentRepository for FakeRepo {
        async fn save_transition(&self, intent: &PaymentIntent, from: crate::domain::entities::PaymentIntentStatus) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            match intents.get_mut(&intent.id) {
                Some(stored) if stored.status == from => {
                    *stored = intent.clone();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().get(&id).cloned())
        }

        async fn find_by_gateway_payment_ref(&self, gateway_payment_ref: &str) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .find(|i| i.gateway_payment_ref.as_deref() == Some(gateway_payment_ref))
                .cloned())
        }

        async fn find_by_gateway_order_ref(&self, gateway_order_ref: &str) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .find(|i| i.gateway_order_ref.as_deref() == Some(gateway_order_ref))
                .cloned())
        }

        async fn save(&self, intent: &PaymentIntent) -> anyhow::Result<()> {
            self.intents.lock().unwrap().insert(intent.id, intent.clone());
            Ok(())
        }

        async fn list_expired(&self, _before: chrono::DateTime<Utc>) -> anyhow::Result<Vec<PaymentIntent>> {
            Ok(Vec::new())
        }

        async fn find_captured_by_reference(
            &self,
            purpose: &str,
            reference_type: &str,
            reference_id: Uuid,
        ) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .find(|i| {
                    i.purpose == purpose
                        && i.reference_type == reference_type
                        && i.reference_id == reference_id
                        && i.status == PaymentIntentStatus::Captured
                })
                .cloned())
        }

        async fn find_open_by_reference(&self, purpose: &str, reference_type: &str, reference_id: Uuid) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .find(|i| {
                    i.purpose == purpose
                        && i.reference_type == reference_type
                        && i.reference_id == reference_id
                        && matches!(i.status, PaymentIntentStatus::Created | PaymentIntentStatus::Pending)
                })
                .cloned())
        }

        async fn find_money_taken_by_reference(&self, purpose: &str, reference_type: &str, reference_id: Uuid) -> anyhow::Result<Option<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .find(|i| {
                    i.purpose == purpose
                        && i.reference_type == reference_type
                        && i.reference_id == reference_id
                        && matches!(
                            i.status,
                            PaymentIntentStatus::Captured | PaymentIntentStatus::Refunding | PaymentIntentStatus::Refunded
                        )
                })
                .cloned())
        }

        async fn mark_refund_requested(&self, id: Uuid, amount_cents: Option<i64>) -> anyhow::Result<()> {
            if let Some(intent) = self.intents.lock().unwrap().get_mut(&id) {
                if intent.refund_requested_at.is_none() {
                    intent.refund_requested_at = Some(Utc::now());
                    intent.refund_requested_cents = amount_cents;
                }
            }
            Ok(())
        }

        async fn claim_for_refund(&self, id: Uuid) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            match intents.get_mut(&id) {
                Some(intent) if intent.status == PaymentIntentStatus::Captured => {
                    intent.status = PaymentIntentStatus::Refunding;
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn list_pending_refunds(&self) -> anyhow::Result<Vec<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .filter(|i| i.status == PaymentIntentStatus::Captured && i.refund_requested_at.is_some())
                .cloned()
                .collect())
        }

        // The cancellation consumer never captures or voids; these exist only
        // to satisfy the trait. The real claim semantics are exercised against
        // the full fake in `payment_intent_service.rs`.
        async fn claim_for_capture(&self, _id: Uuid, _amount_cents: i64) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn claim_for_void(&self, _id: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn complete_capture(&self, _id: Uuid, _capture_ref: &str) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn complete_void(&self, _id: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn release_claim(&self, _id: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn record_claim_error(&self, _id: Uuid, _error: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
    }

    // ── Fake PaymentGateway ──────────────────────────────────────────────────

    #[derive(Default)]
    struct FakeGateway {
        refund_calls: Mutex<Vec<(String, i64)>>,
        refund_should_fail: bool,
        /// What `order_outcome` answers; `None` means the lookup is not expected.
        outcome: Option<Result<OrderOutcome, String>>,
    }

    impl FakeGateway {
        fn refund_calls(&self) -> Vec<(String, i64)> {
            self.refund_calls.lock().unwrap().clone()
        }

        fn with_refund_failure() -> Self {
            Self { refund_should_fail: true, ..Self::default() }
        }
    }

    #[async_trait]
    impl PaymentGateway for FakeGateway {
        async fn order_outcome(&self, _gateway_order_ref: &str) -> anyhow::Result<OrderOutcome> {
            self.outcome.clone().expect("no lookup expected").map_err(|e| anyhow::anyhow!(e))
        }

        async fn create_session(&self, _req: CreateSessionRequest<'_>) -> anyhow::Result<GatewaySession> {
            unreachable!("not exercised by these tests")
        }

        fn verify_webhook(&self, _headers: &reqwest::header::HeaderMap, _raw_body: &[u8]) -> anyhow::Result<WebhookEvent> {
            unreachable!("not exercised by these tests")
        }

        async fn refund(&self, _order_ref: &str, gateway_payment_ref: &str, amount_cents: i64, _currency: &str) -> anyhow::Result<()> {
            self.refund_calls.lock().unwrap().push((gateway_payment_ref.to_string(), amount_cents));
            if self.refund_should_fail {
                // A definite refusal: the claim is given back and the sweep retries.
                return Err(crate::domain::repositories::payment_gateway::GatewayError::Rejected(
                    "gateway refund failed".into(),
                )
                .into());
            }
            Ok(())
        }

        async fn capture(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str, _amount_cents: i64, _currency: &str) -> anyhow::Result<String> {
            unreachable!("not exercised by these tests")
        }

        async fn void(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str) -> anyhow::Result<()> {
            unreachable!("not exercised by these tests")
        }
    }

    // ── Test helpers ─────────────────────────────────────────────────────────

    fn captured_intent(tenant_id: Uuid, reference_id: Uuid, amount_cents: i64) -> PaymentIntent {
        let mut intent = PaymentIntent::new(
            tenant_id,
            "shipping_fee",
            "shipment",
            reference_id,
            amount_cents,
            "AED",
            "network_international",
            INTENT_TTL,
        );
        intent.capture(format!("ni-txn-{}", intent.id)).unwrap();
        intent.gateway_order_ref = Some(format!("order-{}", intent.id));
        intent
    }

    fn cancelled_event(shipment_id: Uuid) -> serde_json::Value {
        serde_json::json!({
            "id": Uuid::new_v4(),
            "source": "logisticos/order-intake",
            "event_type": "shipment.cancelled",
            "time": Utc::now(),
            "tenant_id": Uuid::new_v4(),
            "data": { "shipment_id": shipment_id, "reason": "merchant_requested" },
        })
    }

    // ── 1: no captured intent → no refund ────────────────────────────────────

    #[tokio::test]
    async fn shipment_never_paid_online_triggers_no_refund() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = Arc::new(PaymentIntentService::new(
            repo.clone() as _,
            gateway.clone() as _,
            test_kafka_producer(),
        ));

        let shipment_id = Uuid::new_v4();
        // repo has no intent seeded for this shipment at all — cash-at-pickup case.
        handle(cancelled_event(shipment_id), &*repo, &svc).await.expect("no-op must succeed");

        assert_eq!(gateway.refund_calls(), Vec::new(), "gateway must not be called when there is nothing to refund");
    }

    // ── 2: captured intent → exactly one refund ──────────────────────────────

    #[tokio::test]
    async fn shipment_with_captured_intent_triggers_exactly_one_refund() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = Arc::new(PaymentIntentService::new(
            repo.clone() as _,
            gateway.clone() as _,
            test_kafka_producer(),
        ));

        let tenant_id = Uuid::new_v4();
        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(tenant_id, shipment_id, 7_500);
        let expected_ref = intent.gateway_payment_ref.clone().unwrap();
        repo.seed(intent);

        handle(cancelled_event(shipment_id), &*repo, &svc).await.expect("refund path must succeed");

        let calls = gateway.refund_calls();
        assert_eq!(calls.len(), 1, "gateway refund must be called exactly once");
        assert_eq!(calls[0], (expected_ref, 7_500), "refund must target the captured intent's own reference and amount");
    }

    // ── 3: malformed event → error, not a silent no-op ───────────────────────

    #[tokio::test]
    async fn malformed_event_missing_shipment_id_errors() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = Arc::new(PaymentIntentService::new(
            repo.clone() as _,
            gateway.clone() as _,
            test_kafka_producer(),
        ));

        let malformed = serde_json::json!({
            "id": Uuid::new_v4(),
            "source": "logisticos/order-intake",
            "event_type": "shipment.cancelled",
            "time": Utc::now(),
            "tenant_id": Uuid::new_v4(),
            "data": { "reason": "merchant_requested" },
        });

        let err = handle(malformed, &*repo, &svc).await.expect_err("missing shipment_id must error, not silently no-op");
        assert!(err.to_string().contains("shipment_id"));
        assert_eq!(gateway.refund_calls(), Vec::new());
    }

    // ── 4: Gap 1 — obligation recorded even when the gateway call fails ──────

    #[tokio::test]
    async fn refund_obligation_is_recorded_even_when_the_gateway_call_fails() {
        // The crux of Gap 1: `handle()` still returns Ok (offset commits —
        // see the module doc comment for why redelivery isn't a reliable
        // retry mechanism here), but `refund_requested_at` must already be
        // durably set so `PaymentIntentService::sweep_pending_refunds` can
        // find and retry this intent on its own schedule, independent of
        // whatever Kafka does or doesn't redeliver.
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::with_refund_failure());
        let svc = Arc::new(PaymentIntentService::new(
            repo.clone() as _,
            gateway.clone() as _,
            test_kafka_producer(),
        ));

        let tenant_id = Uuid::new_v4();
        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(tenant_id, shipment_id, 7_500);
        let intent_id = intent.id;
        repo.seed(intent);

        handle(cancelled_event(shipment_id), &*repo, &svc).await
            .expect("handle() must still return Ok even though the refund itself failed");

        assert_eq!(gateway.refund_calls().len(), 1, "the gateway must have been attempted exactly once");

        let stored = repo.find_by_id(intent_id).await.unwrap().expect("intent must still exist");
        assert_eq!(stored.status, PaymentIntentStatus::Captured, "must remain captured, not stuck in refunding");
        assert!(
            stored.refund_requested_at.is_some(),
            "the obligation must be durably recorded regardless of the gateway outcome"
        );
    }

    // ── open card pages ──────────────────────────────────────────────────────

    fn open_intent(reference_id: Uuid) -> PaymentIntent {
        PaymentIntent::new(
            Uuid::new_v4(), "shipping_fee", "shipment", reference_id, 7_500, "AED",
            "network_international", INTENT_TTL,
        )
        .with_gateway_order_ref("order-open".into())
    }

    fn answering(outcome: Result<OrderOutcome, String>) -> Arc<FakeGateway> {
        Arc::new(FakeGateway { outcome: Some(outcome), ..FakeGateway::default() })
    }

    #[tokio::test]
    async fn a_cancelled_shipment_closes_its_open_card_page() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = answering(Ok(OrderOutcome::NotPaid));
        let shipment_id = Uuid::new_v4();
        let intent = open_intent(shipment_id);
        let id = intent.id;
        repo.seed(intent);

        handle(cancelled_event(shipment_id), &*repo, &service(&repo, &gateway)).await.expect("close");

        assert_eq!(repo.find_by_id(id).await.unwrap().unwrap().status, PaymentIntentStatus::Expired);
        assert_eq!(gateway.refund_calls(), Vec::new());
    }

    #[tokio::test]
    async fn a_cancelled_shipment_paid_a_moment_ago_is_refunded() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = answering(Ok(OrderOutcome::Captured { payment_ref: "pay-just".into() }));
        let shipment_id = Uuid::new_v4();
        let intent = open_intent(shipment_id);
        let id = intent.id;
        repo.seed(intent);

        handle(cancelled_event(shipment_id), &*repo, &service(&repo, &gateway)).await.expect("refund");

        assert_eq!(repo.find_by_id(id).await.unwrap().unwrap().status, PaymentIntentStatus::Refunded);
        assert_eq!(gateway.refund_calls(), vec![("pay-just".to_string(), 7_500)]);
    }

    #[tokio::test]
    async fn an_open_page_is_retried_when_the_bank_cannot_be_asked() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = answering(Err("gateway unreachable".into()));
        let shipment_id = Uuid::new_v4();
        let intent = open_intent(shipment_id);
        let id = intent.id;
        repo.seed(intent);

        handle(cancelled_event(shipment_id), &*repo, &service(&repo, &gateway)).await.expect_err("retried");

        assert_eq!(repo.find_by_id(id).await.unwrap().unwrap().status, PaymentIntentStatus::Pending);
    }

    // ── 5–9: the penalty policy — refund only what a cancellation returns ────

    fn cancelled_event_retaining(shipment_id: Uuid, retention_bps: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "id": Uuid::new_v4(),
            "source": "logisticos/order-intake",
            "event_type": "shipment.cancelled",
            "time": Utc::now(),
            "tenant_id": Uuid::new_v4(),
            "data": {
                "shipment_id": shipment_id,
                "reason": "late_cancellation",
                "retention_bps": retention_bps,
            },
        })
    }

    fn service(repo: &Arc<FakeRepo>, gateway: &Arc<FakeGateway>) -> Arc<PaymentIntentService> {
        Arc::new(PaymentIntentService::new(
            repo.clone() as _,
            gateway.clone() as _,
            test_kafka_producer(),
        ))
    }

    /// A late cancellation retains a fee. Before this, the consumer refunded the
    /// whole capture on every cancel, so any retention was handed straight back.
    #[tokio::test]
    async fn a_late_cancellation_refunds_only_the_remainder() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = service(&repo, &gateway);

        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(Uuid::new_v4(), shipment_id, 21_400);
        let (intent_id, expected_ref) = (intent.id, intent.gateway_payment_ref.clone().unwrap());
        repo.seed(intent);

        handle(cancelled_event_retaining(shipment_id, serde_json::json!(1_500)), &*repo, &svc).await
            .expect("a partial refund must succeed");

        assert_eq!(gateway.refund_calls(), vec![(expected_ref, 18_190)]);
        let stored = repo.find_by_id(intent_id).await.unwrap().unwrap();
        assert_eq!(stored.status, PaymentIntentStatus::Refunded);
        assert_eq!(stored.refunded_cents, Some(18_190), "what came back must be recorded");
    }

    /// Move day: the whole capture is retained. No gateway call, and no
    /// obligation for the sweep to find and turn into a refund later.
    #[tokio::test]
    async fn a_fully_retained_cancellation_calls_no_gateway_and_owes_nothing() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = service(&repo, &gateway);

        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(Uuid::new_v4(), shipment_id, 21_400);
        let intent_id = intent.id;
        repo.seed(intent);

        handle(cancelled_event_retaining(shipment_id, serde_json::json!(10_000)), &*repo, &svc).await
            .expect("a fully retained cancellation is not an error");

        assert_eq!(gateway.refund_calls(), Vec::new());
        let stored = repo.find_by_id(intent_id).await.unwrap().unwrap();
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert!(stored.refund_requested_at.is_none(), "nothing is owed, so nothing may be recorded as owed");
    }

    /// The trap this change exists for: the obligation used to be a timestamp
    /// only, and the sweep retried with a full refund. A failed partial refund
    /// must be retried for the same partial amount.
    #[tokio::test]
    async fn a_failed_partial_refund_is_retried_for_the_same_partial_amount() {
        let repo = Arc::new(FakeRepo::default());
        let failing = Arc::new(FakeGateway::with_refund_failure());
        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(Uuid::new_v4(), shipment_id, 21_400);
        let (intent_id, expected_ref) = (intent.id, intent.gateway_payment_ref.clone().unwrap());
        repo.seed(intent);

        handle(cancelled_event_retaining(shipment_id, serde_json::json!(1_500)), &*repo, &service(&repo, &failing)).await
            .expect("handle returns Ok even when the gateway fails");
        let owed = repo.find_by_id(intent_id).await.unwrap().unwrap();
        assert_eq!(owed.refund_requested_cents, Some(18_190), "the owed amount must be durable");

        let healthy = Arc::new(FakeGateway::default());
        let retried = service(&repo, &healthy).sweep_pending_refunds().await.expect("sweep must not error");

        assert_eq!(retried, 1);
        assert_eq!(healthy.refund_calls(), vec![(expected_ref, 18_190)], "the retry must not become a full refund");
    }

    /// A rate above 100% is a malformed event. Nothing moves.
    #[tokio::test]
    async fn a_retention_above_100_percent_is_refused() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = service(&repo, &gateway);

        let shipment_id = Uuid::new_v4();
        let intent = captured_intent(Uuid::new_v4(), shipment_id, 21_400);
        let intent_id = intent.id;
        repo.seed(intent);

        handle(cancelled_event_retaining(shipment_id, serde_json::json!(10_001)), &*repo, &svc).await
            .expect_err("a rate above 100% must be refused");

        assert_eq!(gateway.refund_calls(), Vec::new());
        let stored = repo.find_by_id(intent_id).await.unwrap().unwrap();
        assert!(stored.refund_requested_at.is_none());
    }

    /// A retention_bps that is present but not an integer must not fall through
    /// to "absent", which means a full refund.
    #[tokio::test]
    async fn a_malformed_retention_is_refused_not_refunded_in_full() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::default());
        let svc = service(&repo, &gateway);

        let shipment_id = Uuid::new_v4();
        repo.seed(captured_intent(Uuid::new_v4(), shipment_id, 21_400));

        handle(cancelled_event_retaining(shipment_id, serde_json::json!("1500")), &*repo, &svc).await
            .expect_err("a string rate must be refused");
        assert_eq!(gateway.refund_calls(), Vec::new(), "must not refund in full on a malformed rate");
    }
}
