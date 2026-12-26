//! PaymentIntentService — orchestrates creating a gateway session, and
//! transitioning an intent on webhook capture/failure or sweep expiry,
//! publishing the corresponding Kafka event each time.

use std::sync::Arc;

use chrono::Duration;
use logisticos_events::{envelope::Event, payloads::{PaymentIntentAuthorized, PaymentIntentCaptured, PaymentIntentFailed, PaymentIntentRefunded, PaymentIntentVoided}, producer::KafkaProducer, topics};
use uuid::Uuid;

use crate::domain::entities::{PaymentIntent, PaymentIntentStatus};
use crate::domain::repositories::{
    payment_gateway::{CreateSessionRequest, GatewayError, OrderOutcome, PaymentAction, PaymentGateway, WebhookEvent},
    PaymentIntentRepository,
};
use crate::domain::value_objects::refund_decision::RefundDecision;

/// Hosted-checkout sessions must be completed within this window before the
/// sweep expires them — matches the design spec's stated 30-minute figure.
pub const INTENT_TTL: Duration = Duration::minutes(30);

/// How long past expiry a failing order lookup is retried before the intent is
/// expired without an answer.
const LOOKUP_GRACE: Duration = Duration::hours(24);

pub struct PaymentIntentService {
    repo: Arc<dyn PaymentIntentRepository>,
    gateway: Arc<dyn PaymentGateway>,
    kafka: Arc<KafkaProducer>,
}

pub struct CreateIntentCommand {
    pub tenant_id: Uuid,
    pub purpose: String,
    pub reference_type: String,
    pub reference_id: Uuid,
    pub amount_cents: i64,
    pub currency: String,
    pub return_url: String,
    /// `Sale` (immediate capture, the original behavior) or `Authorize`
    /// (ring-fence only — OmniDeliv's prepaid-checkout foundation).
    pub action: PaymentAction,
}

pub struct CreatedIntent {
    pub intent_id: Uuid,
    pub checkout_url: String,
}

/// Distinguishes "reject this webhook permanently" (bad signature, unknown
/// intent — NI should stop retrying) from "something transient broke after
/// the signature already verified" (DB/Kafka failure — NI should retry,
/// since the money was genuinely captured and must not be silently lost).
#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error("webhook rejected: {0}")]
    Rejected(anyhow::Error),
    #[error("webhook processing failed: {0}")]
    Internal(anyhow::Error),
}

/// Marker for "the webhook's order/payment reference doesn't correspond to
/// any `payment_intent` row this service knows about." Returned (via the
/// ordinary `anyhow::Result` chain, not a signature change) from
/// `find_by_order_ref` so `handle_webhook` can downcast it out of the flat
/// `anyhow::Result<()>` that the `apply_*` methods return,
/// and classify it as `WebhookError::Rejected` rather than `::Internal`.
///
/// This is safe specifically because this service has a single Postgres
/// primary with no read replica (see `infrastructure/db/payment_intent_repo.rs`):
/// `find_by_id` returning `None` here means the row genuinely does not
/// exist, not a stale/lagging read — a real transient DB error (timeout,
/// connection drop) on the SELECT itself surfaces as `Err` from `find_by_id`
/// and bypasses this marker entirely, so it is correctly classified as
/// `Internal` (retry) instead. An unknown intent id is therefore a permanent
/// condition: retrying the same webhook will never make the row appear.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct UnknownIntentError(pub(crate) String);

/// The bank could not be asked about an order, so nothing was changed.
#[derive(Debug, thiserror::Error)]
#[error("the bank could not be asked about this payment: {0}")]
pub struct BankUnreachable(pub(crate) anyhow::Error);

/// How `close_unpaid` left a payment page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    /// Nothing is kept: no payment, or one already on its way back.
    Closed,
    /// The money was taken and stays taken.
    Paid,
}

impl PaymentIntentService {
    pub fn new(
        repo: Arc<dyn PaymentIntentRepository>,
        gateway: Arc<dyn PaymentGateway>,
        kafka: Arc<KafkaProducer>,
    ) -> Self {
        Self { repo, gateway, kafka }
    }

    pub async fn create_intent(&self, cmd: CreateIntentCommand) -> anyhow::Result<CreatedIntent> {
        let intent = PaymentIntent::new(
            cmd.tenant_id,
            &cmd.purpose,
            &cmd.reference_type,
            cmd.reference_id,
            cmd.amount_cents,
            &cmd.currency,
            "network_international",
            INTENT_TTL,
        );
        self.repo.save(&intent).await?;

        let session = self.gateway.create_session(CreateSessionRequest {
            amount_cents: cmd.amount_cents,
            currency: &cmd.currency,
            intent_id: intent.id,
            return_url: &cmd.return_url,
            action: cmd.action,
        }).await?;

        let intent = intent.with_gateway_order_ref(session.gateway_order_ref);
        self.repo.save(&intent).await?;

        Ok(CreatedIntent { intent_id: intent.id, checkout_url: session.checkout_url })
    }

    /// Verifies and applies a webhook payload — the only path by which an
    /// intent can reach `captured`.
    ///
    /// Signature verification failures classify as `WebhookError::Rejected`
    /// unconditionally (permanent — NI should stop retrying). Failures from
    /// `apply_captured`/`apply_failed` — which run only after the signature
    /// already verified, meaning NI genuinely believes it captured real
    /// money — default to `WebhookError::Internal` (transient — NI should
    /// retry) EXCEPT the specific "unknown intent" case (see
    /// `UnknownIntentError`), which is also `Rejected` since retrying can't
    /// manufacture a row that will never exist.
    pub async fn handle_webhook(&self, headers: &reqwest::header::HeaderMap, raw_body: &[u8]) -> Result<(), WebhookError> {
        let event = self.gateway.verify_webhook(headers, raw_body).map_err(WebhookError::Rejected)?;
        let result = match event {
            WebhookEvent::Captured { gateway_order_ref, gateway_payment_ref } => {
                self.apply_captured(&gateway_order_ref, &gateway_payment_ref).await
            }
            WebhookEvent::Authorized { gateway_order_ref, gateway_payment_ref } => {
                self.apply_authorized(&gateway_order_ref, &gateway_payment_ref).await
            }
            WebhookEvent::Failed { gateway_order_ref } => {
                self.apply_failed(&gateway_order_ref).await
            }
            WebhookEvent::Ignored { reason } => {
                tracing::info!(reason = %reason, "webhook ignored");
                Ok(())
            }
        };
        result.map_err(|e| {
            if e.downcast_ref::<UnknownIntentError>().is_some() {
                WebhookError::Rejected(e)
            } else {
                WebhookError::Internal(e)
            }
        })
    }

    /// Resolves a webhook's `orderReference` to the intent it belongs to.
    ///
    /// Which value NI actually echoes back here is unverified against a live
    /// sandbox — it could be our own `merchant_order_reference` (our intent
    /// id, passed to `create_session`) or NI's own `reference` (stored on the
    /// intent as `gateway_order_ref` by `create_session` — see
    /// `network_international.rs`). Getting this wrong is the
    /// highest-consequence unknown in the integration: if only one
    /// convention is tried and NI uses the other, every capture webhook
    /// fails permanently and no payment is ever recorded, while the
    /// customer has been charged. So both are tried, in order:
    ///
    /// 1. Parse as a UUID and look up by intent id — the convention this
    ///    method used to assume unconditionally.
    /// 2. Fall back to `find_by_gateway_order_ref` — matches NI's own
    ///    reference, whether or not step 1's parse even succeeded (NI's
    ///    reference need not be UUID-shaped at all).
    ///
    /// Whichever path resolves is logged at INFO so the first real webhook
    /// against a live sandbox immediately reveals which convention NI uses.
    ///
    /// Both failure paths return `UnknownIntentError` (not a bare
    /// `anyhow!(...)`) so `handle_webhook` can classify "neither lookup
    /// resolved" as `WebhookError::Rejected` — see that type's doc comment
    /// for why. A genuine transient error from either repo call (a DB
    /// timeout, not "no such row") propagates via `?` unmodified and is
    /// therefore classified `Internal` instead, exactly as before.
    async fn find_by_order_ref(&self, gateway_order_ref: &str) -> anyhow::Result<PaymentIntent> {
        if let Ok(intent_id) = gateway_order_ref.parse::<Uuid>() {
            if let Some(intent) = self.repo.find_by_id(intent_id).await? {
                tracing::info!(
                    intent_id = %intent_id,
                    "find_by_order_ref: resolved via intent-id convention (webhook orderReference == our merchant_order_reference)",
                );
                return Ok(intent);
            }
        }

        if let Some(intent) = self.repo.find_by_gateway_order_ref(gateway_order_ref).await? {
            tracing::info!(
                intent_id = %intent.id,
                gateway_order_ref = %gateway_order_ref,
                "find_by_order_ref: resolved via gateway_order_ref fallback (webhook orderReference == NI's own reference)",
            );
            return Ok(intent);
        }

        Err(UnknownIntentError(format!(
            "webhook order reference {gateway_order_ref:?} matched neither an intent id nor a stored gateway_order_ref"
        )).into())
    }

    /// The intent a payment notification is about. The stored payment
    /// reference is tried first, so a replay resolves whatever order
    /// reference it carries.
    async fn find_paid(&self, gateway_order_ref: &str, gateway_payment_ref: &str) -> anyhow::Result<PaymentIntent> {
        match self.repo.find_by_gateway_payment_ref(gateway_payment_ref).await? {
            Some(intent) => Ok(intent),
            None => self.find_by_order_ref(gateway_order_ref).await,
        }
    }

    /// Money taken. Reached from the webhook and from the expiry sweep, which
    /// can race: the row is written only if it is still in the status read
    /// here, and only the writer publishes.
    async fn apply_captured(&self, gateway_order_ref: &str, gateway_payment_ref: &str) -> anyhow::Result<()> {
        for _ in 0..2 {
            let mut intent = self.find_paid(gateway_order_ref, gateway_payment_ref).await?;
            let same_payment = intent.gateway_payment_ref.as_deref() == Some(gateway_payment_ref);
            let from = intent.status;
            match from {
                // Ours already: our own capture call (which owns that
                // transition), a replay, or what has happened since.
                PaymentIntentStatus::Authorized
                | PaymentIntentStatus::Capturing
                | PaymentIntentStatus::Captured
                | PaymentIntentStatus::Refunding
                | PaymentIntentStatus::Refunded
                    if same_payment => return Ok(()),
                PaymentIntentStatus::Voiding | PaymentIntentStatus::Voided if same_payment => {
                    tracing::warn!(intent_id = %intent.id, "capture reported for a voided hold — check with NI");
                    return Ok(());
                }
                PaymentIntentStatus::Expired | PaymentIntentStatus::Failed => {
                    intent.capture_after_close(gateway_payment_ref.to_string())
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    if self.repo.save_transition(&intent, from).await? {
                        tracing::error!(
                            intent_id = %intent.id,
                            "payment taken after the order was cancelled — recorded as owed back",
                        );
                        return Ok(());
                    }
                }
                _ => {
                    intent.capture(gateway_payment_ref.to_string())
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    if self.repo.save_transition(&intent, from).await? {
                        return self.publish_captured(&intent).await;
                    }
                }
            }
        }
        anyhow::bail!("payment intent changed while a capture was being recorded")
    }

    /// The `AUTH` counterpart of `apply_captured`: funds are held, not taken.
    async fn apply_authorized(&self, gateway_order_ref: &str, gateway_payment_ref: &str) -> anyhow::Result<()> {
        for _ in 0..2 {
            let mut intent = self.find_paid(gateway_order_ref, gateway_payment_ref).await?;
            let same_payment = intent.gateway_payment_ref.as_deref() == Some(gateway_payment_ref);
            let from = intent.status;
            match from {
                // A replay, or the hold has since moved on.
                PaymentIntentStatus::Authorized
                | PaymentIntentStatus::Capturing
                | PaymentIntentStatus::Captured
                | PaymentIntentStatus::Refunding
                | PaymentIntentStatus::Refunded
                | PaymentIntentStatus::Voiding
                | PaymentIntentStatus::Voided
                    if same_payment => return Ok(()),
                PaymentIntentStatus::Expired | PaymentIntentStatus::Failed => {
                    intent.authorize_after_close(gateway_payment_ref.to_string())
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    if self.repo.save_transition(&intent, from).await? {
                        tracing::error!(
                            intent_id = %intent.id,
                            "hold placed after the order was cancelled — releasing it",
                        );
                        if let Err(e) = self.void_intent(intent.id).await {
                            tracing::error!(
                                intent_id = %intent.id,
                                error = %e,
                                "could not release the hold of a cancelled order — release it in NI's portal",
                            );
                        }
                        return Ok(());
                    }
                }
                _ => {
                    intent.authorize(gateway_payment_ref.to_string())
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    if self.repo.save_transition(&intent, from).await? {
                        let evt = Event::new(
                            "logisticos/payments",
                            "payment.intent.authorized",
                            intent.tenant_id,
                            PaymentIntentAuthorized {
                                intent_id: intent.id,
                                purpose: intent.purpose.clone(),
                                reference_type: intent.reference_type.clone(),
                                reference_id: intent.reference_id,
                                amount_cents: intent.amount_cents,
                                currency: intent.currency.clone(),
                            },
                        );
                        self.kafka.publish_event(topics::PAYMENT_INTENT_AUTHORIZED, &evt).await?;
                        return Ok(());
                    }
                }
            }
        }
        anyhow::bail!("payment intent changed while a hold was being recorded")
    }

    /// One declined attempt. The customer may try again on the same order, so
    /// nothing is closed here: the expiry sweep looks the order up and cancels
    /// only if nothing on it was paid.
    async fn apply_failed(&self, gateway_order_ref: &str) -> anyhow::Result<()> {
        let intent = self.find_by_order_ref(gateway_order_ref).await?;
        tracing::info!(intent_id = %intent.id, status = intent.status.as_str(), "payment attempt declined");
        Ok(())
    }

    /// Called by the periodic sweep in `bootstrap.rs`. An overdue intent with
    /// a gateway order is looked up first: a payment found there is applied
    /// exactly as its webhook would be. Otherwise it expires and publishes
    /// `payment.intent.failed`, on which order-intake cancels the shipment.
    ///
    /// Returns how many expired.
    pub async fn sweep_expired(&self) -> anyhow::Result<usize> {
        let now = chrono::Utc::now();
        let expired = self.repo.list_expired(now).await?;
        let mut expired_count = 0;
        for mut intent in expired {
            let from = intent.status;
            if !matches!(from, PaymentIntentStatus::Created | PaymentIntentStatus::Pending) {
                continue;
            }
            if let Some(order_ref) = intent.gateway_order_ref.clone() {
                let applied = match self.gateway.order_outcome(&order_ref).await {
                    Ok(OrderOutcome::Captured { payment_ref }) => {
                        Some(self.apply_captured(&order_ref, &payment_ref).await)
                    }
                    Ok(OrderOutcome::Authorized { payment_ref }) => {
                        Some(self.apply_authorized(&order_ref, &payment_ref).await)
                    }
                    Ok(OrderOutcome::NotPaid) => None,
                    Err(e) if now < intent.expires_at + LOOKUP_GRACE => {
                        tracing::warn!(intent_id = %intent.id, error = %e, "sweep_expired: order lookup failed — will retry");
                        continue;
                    }
                    Err(e) => {
                        tracing::error!(
                            intent_id = %intent.id,
                            error = %e,
                            "sweep_expired: order could not be looked up for a day — expiring it",
                        );
                        None
                    }
                };
                if let Some(result) = applied {
                    if let Err(e) = result {
                        tracing::error!(intent_id = %intent.id, error = %e, "sweep_expired: could not record a payment found on the order");
                    }
                    continue;
                }
            }
            if intent.expire().is_err() {
                continue;
            }
            match self.repo.save_transition(&intent, from).await {
                Ok(true) => {}
                Ok(false) => continue, // a webhook moved it first
                Err(e) => {
                    tracing::error!(intent_id = %intent.id, error = %e, "sweep_expired: failed to save expired intent — will retry next tick");
                    continue; // don't publish an event for a state change that didn't persist
                }
            }
            expired_count += 1;
            let evt = Event::new(
                "logisticos/payments",
                "payment.intent.failed",
                intent.tenant_id,
                PaymentIntentFailed {
                    intent_id: intent.id,
                    purpose: intent.purpose.clone(),
                    reference_type: intent.reference_type.clone(),
                    reference_id: intent.reference_id,
                    reason: "expired".into(),
                },
            );
            if let Err(e) = self.kafka.publish_event(topics::PAYMENT_INTENT_FAILED, &evt).await {
                tracing::warn!(intent_id = %intent.id, error = %e, "failed to publish expiry event (will retry next sweep tick — intent stays expired)");
            }
        }
        Ok(expired_count)
    }

    /// Ends a payment page the customer may still have open. The bank is asked
    /// first, so a payment it already holds is recorded instead of closed over.
    /// One made after this returns `Closed` is recorded as owed back by
    /// `apply_captured`. Publishes nothing for the close itself. A payment
    /// that stays taken is announced again under the same event id, in case
    /// the first publish was lost.
    pub async fn close_unpaid(&self, intent_id: Uuid) -> anyhow::Result<CloseOutcome> {
        // A third read, so that a lost race can be seen after two tries.
        for _ in 0..3 {
            let mut intent = self.repo.find_by_id(intent_id).await?
                .ok_or_else(|| UnknownIntentError(format!("no payment_intent {intent_id}")))?;
            let from = intent.status;
            match from {
                PaymentIntentStatus::Captured if intent.refund_requested_at.is_none() => {
                    self.publish_captured(&intent).await?;
                    return Ok(CloseOutcome::Paid);
                }
                PaymentIntentStatus::Captured
                | PaymentIntentStatus::Refunding
                | PaymentIntentStatus::Refunded
                | PaymentIntentStatus::Expired
                | PaymentIntentStatus::Failed => return Ok(CloseOutcome::Closed),
                PaymentIntentStatus::Authorized
                | PaymentIntentStatus::Capturing
                | PaymentIntentStatus::Voiding
                | PaymentIntentStatus::Voided => {
                    return Err(IntentConflict(format!(
                        "intent {intent_id} is {} and cannot be closed",
                        from.as_str()
                    )).into());
                }
                PaymentIntentStatus::Created | PaymentIntentStatus::Pending => {}
            }
            // With no order at the bank there was no page to pay on.
            if let Some(order_ref) = intent.gateway_order_ref.clone() {
                match self.gateway.order_outcome(&order_ref).await.map_err(BankUnreachable)? {
                    OrderOutcome::Captured { payment_ref } => {
                        self.apply_captured(&order_ref, &payment_ref).await?;
                        continue;
                    }
                    OrderOutcome::Authorized { payment_ref } => {
                        self.apply_authorized(&order_ref, &payment_ref).await?;
                        continue;
                    }
                    OrderOutcome::NotPaid => {}
                }
            }
            intent.expire().map_err(|e| anyhow::anyhow!("{e}"))?;
            if self.repo.save_transition(&intent, from).await? {
                return Ok(CloseOutcome::Closed);
            }
        }
        anyhow::bail!("payment intent changed while its page was being closed")
    }

    /// Returns everything paid for an order and closes its open pages. `false`
    /// only when nothing was ever paid. Errors with [`BankUnreachable`] while an
    /// open page cannot be checked; refunds already known are recorded by then.
    pub async fn refund_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<bool> {
        self.return_order_money(purpose, reference_type, reference_id, |_| Ok(RefundDecision::Full))
            .await
    }

    /// `refund_by_reference` with the caller deciding how much of each capture
    /// goes back. Known captures are dealt with before the bank is asked about
    /// open pages, then whatever closing them found paid.
    pub async fn return_order_money(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
        decide: impl Fn(i64) -> anyhow::Result<RefundDecision> + Send + Sync,
    ) -> anyhow::Result<bool> {
        let paid_before = self.refund_captures(purpose, reference_type, reference_id, &decide).await?;
        // Ends because a close that succeeds always leaves the page not open.
        while let Some(open) = self.repo
            .find_open_by_reference(purpose, reference_type, reference_id)
            .await?
        {
            self.close_unpaid(open.id).await?;
        }
        let paid_after = self.refund_captures(purpose, reference_type, reference_id, &decide).await?;
        Ok(paid_before || paid_after)
    }

    /// Records a refund for each capture that has none, then asks the bank for
    /// each. A bank failure is logged: `sweep_pending_refunds` retries it.
    /// Returns whether anything was ever paid.
    async fn refund_captures(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
        decide: &(impl Fn(i64) -> anyhow::Result<RefundDecision> + Send + Sync),
    ) -> anyhow::Result<bool> {
        let taken = self.repo
            .list_money_taken_by_reference(purpose, reference_type, reference_id)
            .await?;
        let mut owed = Vec::new();
        for intent in &taken {
            if intent.status != PaymentIntentStatus::Captured || intent.refund_requested_at.is_some() {
                continue;
            }
            let cents = match decide(intent.captured_or_full())? {
                RefundDecision::None => {
                    tracing::info!(intent_id = %intent.id, "the full amount is retained, nothing to refund");
                    continue;
                }
                RefundDecision::Full => None,
                RefundDecision::Partial(cents) => Some(cents),
            };
            self.repo.mark_refund_requested(intent.id, cents).await?;
            owed.push(intent.id);
        }
        for intent_id in owed {
            if let Err(e) = self.refund(intent_id).await {
                tracing::error!(intent_id = %intent_id, error = %e, "refund by order failed, the sweep retries it");
            }
        }
        Ok(!taken.is_empty())
    }

    /// Refunds a captured intent. Two layers guard against ever calling the
    /// live gateway more than once for the same intent:
    ///
    /// 1. A local `status == Captured` check, rejecting the obviously-wrong
    ///    case (never captured, already refunded, ...) with zero repo/gateway
    ///    round-trips.
    /// 2. `repo.claim_for_refund` — an atomic `captured -> refunding` DB
    ///    claim. This, not step 1, is what actually serializes two genuinely
    ///    concurrent callers (the shipment-cancellation consumer and the
    ///    pending-refund retry sweep can both reach this method for the same
    ///    intent): both may pass the local check, but only one claim can win.
    ///    The loser bails without ever touching the gateway.
    ///
    /// `intent` is fetched BEFORE the claim and stays a `Captured` snapshot.
    /// On success it becomes `Refunded`. On a failure the gateway certainly did
    /// not act on ([`GatewayError::Rejected`]) the snapshot is saved back, which
    /// releases the claim. On any other failure the refund may have been made,
    /// so nothing is written: the row stays `refunding` until its lease ends,
    /// and the gateway then sends only what the order does not show as returned.
    pub async fn refund(&self, intent_id: Uuid) -> anyhow::Result<()> {
        let mut intent = self.repo.find_by_id(intent_id).await?
            .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;
        // Domain-level status guard MUST run before any gateway call: intent.refund()
        // (below) doesn't clear gateway_payment_ref on transition to Refunded, so a
        // retried/concurrent refund against an already-refunded (or otherwise
        // non-captured) intent would pass the Option check that used to gate the
        // gateway call and hit the live gateway a second time. Reject locally first —
        // zero gateway calls for a non-captured intent.
        // `Refunding` is allowed through as well as `Captured`: it may be an
        // abandoned claim from a process that died mid-refund. The atomic claim
        // below is the real guard -- it only succeeds for a `Captured` row or a
        // `Refunding` one whose lease has expired, so a refund still genuinely
        // in flight is still rejected.
        if !matches!(intent.status, PaymentIntentStatus::Captured | PaymentIntentStatus::Refunding) {
            // A state conflict, not an internal error: the HTTP route maps
            // `IntentConflict` to 409. The message is unchanged.
            return Err(IntentConflict("Only a captured intent can be refunded".to_string()).into());
        }
        let gateway_payment_ref = intent.gateway_payment_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no captured payment to refund"))?;
        let gateway_order_ref = intent.gateway_order_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no gateway order reference"))?;

        if !self.repo.claim_for_refund(intent_id).await? {
            return Err(IntentConflict(format!(
                "intent {intent_id} is already being refunded (lost the claim race)"
            )).into());
        }

        // Winning the claim means this call now owns the refund, whether the
        // row was `Captured` or an abandoned `Refunding` we just reclaimed.
        // Normalise the snapshot so both outcomes below behave identically:
        // `intent.refund()` requires `Captured`, and the failure branch writes
        // this same snapshot back to release the claim.
        intent.status = PaymentIntentStatus::Captured;

        // What is owed: the amount recorded with the obligation, or the whole
        // capture. Capped at what was captured, never the authorized amount: a
        // partially captured intent used to be refunded against `amount_cents`,
        // asking the gateway to return money it never took.
        let refund_cents = intent
            .refund_requested_cents
            .unwrap_or_else(|| intent.captured_or_full())
            .min(intent.captured_or_full());

        match self.gateway.refund(&gateway_order_ref, &gateway_payment_ref, refund_cents, &intent.currency).await {
            Ok(()) => {
                intent.refund().map_err(|e| anyhow::anyhow!("{e}"))?;
                intent.refunded_cents = Some(refund_cents);
                self.repo.save(&intent).await?;
                // Best effort, deliberately: the money has already moved and the
                // row is `Refunded`, so failing here would make the caller treat
                // a completed refund as failed. A lost event is recovered by the
                // idempotent replay in `refund_intent`, which re-publishes.
                if let Err(e) = self.publish_refunded(&intent).await {
                    tracing::error!(
                        intent_id = %intent_id,
                        error = %e,
                        "refund: gateway refund succeeded and was saved, but publishing \
                         payment.intent.refunded failed — a replayed refund request re-publishes it",
                    );
                }
                Ok(())
            }
            Err(e) if !GatewayError::is_rejected(&e) => {
                tracing::warn!(
                    intent_id = %intent_id,
                    gateway_error = %e,
                    "refund: outcome unknown — claim kept; the sweep looks again after the lease",
                );
                Err(e)
            }
            Err(e) => {
                tracing::warn!(
                    intent_id = %intent_id,
                    gateway_error = %e,
                    "refund: not made — claim released for the next attempt",
                );
                // `intent` is still the pre-claim `Captured` snapshot, so saving
                // it writes `captured` back over `refunding`.
                intent.updated_at = chrono::Utc::now();
                if let Err(save_err) = self.repo.save(&intent).await {
                    tracing::error!(
                        intent_id = %intent_id,
                        revert_error = %save_err,
                        "refund: releasing the claim failed — the lease makes it reclaimable",
                    );
                }
                Err(e)
            }
        }
    }

    /// The mesh-internal refund route's entry point (`POST .../:id/refund`).
    ///
    /// * `amount_cents` of `None` refunds what is left: captured minus already
    ///   refunded. `Some(n)` is clamped to that, never above it, and must be
    ///   positive.
    /// * Idempotent: an already-`Refunded` intent is a success with NO gateway
    ///   call, and its `refunded` event is re-published (deterministic envelope
    ///   id) so a publish lost on the first attempt is recovered by the
    ///   caller's retry.
    /// * Anything that is not `Captured`/`Refunding`/`Refunded` is an
    ///   [`IntentConflict`] (409): never captured, voided, expired.
    /// * The amount is recorded as the refund obligation BEFORE the gateway is
    ///   called (`mark_refund_requested`), so a crash or a gateway failure
    ///   leaves it for `sweep_pending_refunds` to retry at the same amount.
    ///   First writer wins, so a retry asking for a different amount does not
    ///   change what is owed.
    ///
    /// `reason` is logged; the intent row has no column for it.
    pub async fn refund_intent(
        &self,
        intent_id: Uuid,
        amount_cents: Option<i64>,
        reason: &str,
    ) -> anyhow::Result<RefundOutcome> {
        let intent = self.repo.find_by_id(intent_id).await?
            .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;

        match intent.status {
            PaymentIntentStatus::Refunded => {
                self.publish_refunded(&intent).await?;
                return Ok(RefundOutcome::of(&intent));
            }
            PaymentIntentStatus::Captured | PaymentIntentStatus::Refunding => {}
            _ => {
                return Err(IntentConflict(format!(
                    "intent {intent_id} is {} — only a captured intent can be refunded",
                    intent.status.as_str()
                )).into());
            }
        }

        let remaining = intent.captured_or_full() - intent.refunded_cents.unwrap_or(0);
        let owed = match amount_cents {
            Some(n) if n <= 0 => anyhow::bail!("a refund must be a positive amount"),
            Some(n) => n.min(remaining),
            None => remaining,
        };
        if owed <= 0 {
            return Err(IntentConflict(format!("intent {intent_id} has nothing left to refund")).into());
        }

        tracing::info!(intent_id = %intent_id, owed_cents = owed, reason, "refund requested");
        self.repo.mark_refund_requested(intent_id, Some(owed)).await?;
        self.refund(intent_id).await?;

        let refunded = self.repo.find_by_id(intent_id).await?
            .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;
        Ok(RefundOutcome::of(&refunded))
    }

    async fn publish_refunded(&self, intent: &PaymentIntent) -> anyhow::Result<()> {
        let refunded = intent.refunded_cents.unwrap_or_else(|| intent.captured_or_full());
        let evt = Event::with_id(
            Self::event_id(intent.id, "refunded"),
            "logisticos/payments",
            "payment.intent.refunded",
            intent.tenant_id,
            PaymentIntentRefunded {
                intent_id: intent.id,
                tenant_id: intent.tenant_id,
                purpose: intent.purpose.clone(),
                reference_type: intent.reference_type.clone(),
                reference_id: intent.reference_id,
                refunded_cents: refunded,
                total_refunded_cents: refunded,
                currency: intent.currency.clone(),
                gateway_ref: intent.gateway_payment_ref.clone(),
            },
        );
        self.kafka.publish_event(topics::PAYMENT_INTENT_REFUNDED, &evt).await?;
        Ok(())
    }

    /// Called by the periodic sweep in `bootstrap.rs`, alongside
    /// `sweep_expired`. Retries every `captured` intent (or `refunding` one
    /// whose lease has ended) with a recorded
    /// `refund_requested_at` — a refund `ShipmentCancelledConsumer` already
    /// asked for but never completed (the gateway call failed, or the
    /// process crashed between recording the obligation and calling the
    /// gateway). `refund()`'s own atomic claim already makes each retry safe
    /// against a concurrent attempt; this loop's job is only to not let one
    /// bad row abort the rest of the batch. Returns the count *actually
    /// refunded* in this pass, not the count found — mirrors `sweep_expired`.
    pub async fn sweep_pending_refunds(&self) -> anyhow::Result<usize> {
        let pending = self.repo.list_pending_refunds().await?;
        let mut refunded_count = 0;
        for intent in pending {
            match self.refund(intent.id).await {
                Ok(()) => refunded_count += 1,
                Err(e) => {
                    tracing::warn!(intent_id = %intent.id, error = %e, "sweep_pending_refunds: refund attempt failed — will retry next tick");
                    continue;
                }
            }
        }
        Ok(refunded_count)
    }

    /// Captures a ring-fenced hold, in full or in part. Returns the gateway's
    /// capture reference.
    ///
    /// # State machine
    ///
    /// ```text
    ///                 claim_for_capture            complete_capture
    ///   authorized ───────────────────▶ capturing ─────────────────▶ captured
    ///        ▲                              │   (gateway ok)
    ///        └──────── release_claim ───────┘   (gateway error)
    ///   authorized ──claim_for_void──▶ voiding ──complete_void──▶ voided
    /// ```
    ///
    /// * **Idempotent:** an already-`captured` intent returns its recorded
    ///   capture reference with NO gateway call (same request, same result).
    ///   A replay asking for a different amount is a conflict, not a silent
    ///   success.
    /// * **Mutually exclusive with void:** `voided`/`voiding` is a 409
    ///   ([`IntentConflict`]) with no gateway call. The exclusion is the atomic
    ///   conditional `UPDATE ... WHERE status = 'authorized'` in
    ///   `claim_for_capture`/`claim_for_void`, taken BEFORE the gateway call,
    ///   so two concurrent requests cannot both reach the gateway.
    /// * **Crash window:** if the process dies after the claim but before the
    ///   gateway answers, the row stays `capturing`. A fresh `capturing` row is
    ///   reported as a 409 "in progress" (a live caller owns it); once its
    ///   lease (5 min, `updated_at`) expires the next retry reclaims the claim
    ///   and re-issues the gateway capture. There is no background sweep: the
    ///   caller's own retry (omnideliv HTTP retry / recovery sweep) is the
    ///   resolver. The re-issued capture is NOT keyed by an idempotency key —
    ///   nothing in this codebase shows NI accepting one on captures — so if
    ///   the first attempt reached NI but its response was lost, the retry
    ///   relies on NI refusing a second capture of an already-captured payment
    ///   (unverified; see the NI adapter's doc comment).
    /// * **Gateway failure:** classified by `GatewayError`. A definite
    ///   `Rejected` releases the claim back to `authorized` (retryable). An
    ///   `Ambiguous` error (timeout, 5xx, transport, anything unclassified)
    ///   KEEPS the `capturing` claim and records `last_gateway_error`: the
    ///   gateway may have captured, so a void must not run. The opposite
    ///   operation stays 409; only a capture retry after the lease re-drives it.
    /// * **Events:** the captured event carries a deterministic id and is
    ///   re-published on an idempotent replay, so a lost publish is recovered.
    ///
    /// `amount_cents` of `None` captures the whole authorization. A partial
    /// capture exists for ADR-0017's acceptance barrier: a foodcourt basket
    /// authorizes the whole table, then some stalls accept and some refuse.
    /// The amount is validated BEFORE the gateway is called.
    pub async fn capture_intent(
        &self,
        intent_id: Uuid,
        amount_cents: Option<i64>,
    ) -> anyhow::Result<String> {
        let mut intent = self.repo.find_by_id(intent_id).await?
            .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;

        let to_capture = amount_cents.unwrap_or(intent.amount_cents);
        match intent.status {
            PaymentIntentStatus::Captured => return self.replayed_capture(&intent, amount_cents).await,
            PaymentIntentStatus::Voided | PaymentIntentStatus::Voiding => {
                return Err(IntentConflict(format!(
                    "intent {intent_id} is voided or being voided and cannot be captured"
                )).into());
            }
            // `Capturing` falls through: the claim below succeeds only if its
            // lease expired (crash recovery).
            PaymentIntentStatus::Authorized | PaymentIntentStatus::Capturing => {}
            _ => {
                return Err(IntentConflict(
                    "Only an authorized intent can be captured".to_string(),
                ).into());
            }
        }
        if to_capture <= 0 {
            anyhow::bail!(
                "A capture must take a positive amount; void the hold instead of capturing zero"
            );
        }
        if to_capture > intent.amount_cents {
            anyhow::bail!(
                "cannot capture {to_capture} against an authorization of {}",
                intent.amount_cents
            );
        }
        // A reclaimed claim must take the amount the first attempt asked for.
        if intent.status == PaymentIntentStatus::Capturing {
            if let Some(claimed) = intent.captured_amount_cents {
                if claimed != to_capture {
                    return Err(IntentConflict(format!(
                        "intent {intent_id} has an in-flight capture of {claimed}; \
                         refusing a conflicting capture of {to_capture}"
                    )).into());
                }
            }
        }
        let gateway_order_ref = intent.gateway_order_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no gateway order reference"))?;
        let gateway_payment_ref = intent.gateway_payment_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no authorized payment to capture"))?;

        if !self.repo.claim_for_capture(intent_id, to_capture).await? {
            // Lost the race. If the winner already finished, this is a replay.
            let current = self.repo.find_by_id(intent_id).await?
                .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;
            if current.status == PaymentIntentStatus::Captured {
                return self.replayed_capture(&current, amount_cents).await;
            }
            return Err(IntentConflict(format!(
                "intent {intent_id} is {} — another capture or void holds it",
                current.status.as_str()
            )).into());
        }

        match self.gateway.capture(&gateway_order_ref, &gateway_payment_ref, to_capture, &intent.currency).await {
            Ok(capture_ref) => {
                tracing::info!(
                    intent_id = %intent_id,
                    capture_ref = %capture_ref,
                    "capture_intent: gateway capture succeeded",
                );
                if !self.repo.complete_capture(intent_id, &capture_ref).await? {
                    // Our claim was reclaimed and completed by another caller
                    // after the lease lapsed; they own the event.
                    tracing::warn!(
                        intent_id = %intent_id,
                        "capture_intent: claim no longer held at completion; not re-publishing",
                    );
                    return Ok(capture_ref);
                }
                intent.capture_authorized(to_capture).map_err(|e| anyhow::anyhow!("{e}"))?;
                self.publish_captured(&intent).await?;
                Ok(capture_ref)
            }
            Err(e) => {
                self.settle_failed_claim(intent_id, "capture", &e).await;
                Err(e)
            }
        }
    }

    /// Deterministic envelope id (UUIDv5 of the intent id + event kind), so a
    /// re-published event is recognised by id-deduping consumers as the same
    /// event.
    fn event_id(intent_id: Uuid, kind: &str) -> Uuid {
        Uuid::new_v5(&intent_id, kind.as_bytes())
    }

    async fn publish_captured(&self, intent: &PaymentIntent) -> anyhow::Result<()> {
        let evt = Event::with_id(
            Self::event_id(intent.id, "captured"),
            "logisticos/payments",
            "payment.intent.captured",
            intent.tenant_id,
            PaymentIntentCaptured {
                intent_id: intent.id,
                purpose: intent.purpose.clone(),
                reference_type: intent.reference_type.clone(),
                reference_id: intent.reference_id,
                // What was TAKEN, not what was held. On a partial capture
                // these differ, and a consumer reconciling the authorized
                // figure against the bank would be short.
                amount_cents: intent.captured_or_full(),
                currency: intent.currency.clone(),
            },
        );
        self.kafka.publish_event(topics::PAYMENT_INTENT_CAPTURED, &evt).await?;
        Ok(())
    }

    async fn publish_voided(&self, intent: &PaymentIntent) -> anyhow::Result<()> {
        let evt = Event::with_id(
            Self::event_id(intent.id, "voided"),
            "logisticos/payments",
            "payment.intent.voided",
            intent.tenant_id,
            PaymentIntentVoided {
                intent_id: intent.id,
                purpose: intent.purpose.clone(),
                reference_type: intent.reference_type.clone(),
                reference_id: intent.reference_id,
                amount_cents: intent.amount_cents,
                currency: intent.currency.clone(),
            },
        );
        self.kafka.publish_event(topics::PAYMENT_INTENT_VOIDED, &evt).await?;
        Ok(())
    }

    /// What to do with a held claim after a gateway failure.
    ///
    /// * `Rejected` (the gateway definitely did not act): release back to
    ///   `authorized`.
    /// * Anything else (ambiguous — the gateway may have acted): KEEP the
    ///   claim and record the error. Releasing would let the opposite
    ///   operation run against a capture/void that may have succeeded at the
    ///   gateway. Only the same operation can reclaim it after the lease.
    async fn settle_failed_claim(&self, intent_id: Uuid, op: &str, e: &anyhow::Error) {
        if GatewayError::is_rejected(e) {
            if let Err(release_err) = self.repo.release_claim(intent_id).await {
                tracing::error!(
                    intent_id = %intent_id,
                    gateway_error = %e,
                    release_error = %release_err,
                    "{op}_intent: gateway rejected AND releasing the claim failed — the intent \
                     stays claimed until its lease expires, then a retry reclaims it",
                );
            }
            return;
        }
        tracing::warn!(
            intent_id = %intent_id,
            operation = op,
            gateway_error = %e,
            "payment claim ambiguous: gateway outcome unknown, claim kept; the opposite \
             operation is blocked and the same operation may re-drive it after the lease",
        );
        if let Err(rec_err) = self.repo.record_claim_error(intent_id, &e.to_string()).await {
            tracing::error!(
                intent_id = %intent_id,
                record_error = %rec_err,
                "{op}_intent: could not record last_gateway_error",
            );
        }
    }

    /// The idempotent answer for an already-captured intent. A retry that
    /// asks for a different amount than was taken is a conflict.
    ///
    /// The captured event is RE-PUBLISHED (deterministic envelope id, see
    /// `event_id`) so an event lost to a publish failure on the first attempt
    /// is recovered by the caller's retry. A publish failure here fails the
    /// replay so the caller retries again.
    async fn replayed_capture(&self, intent: &PaymentIntent, requested: Option<i64>) -> anyhow::Result<String> {
        if let Some(req) = requested {
            if req != intent.captured_or_full() {
                return Err(IntentConflict(format!(
                    "intent {} was already captured for {}; refusing a capture of {req}",
                    intent.id,
                    intent.captured_or_full()
                )).into());
            }
        }
        self.publish_captured(intent).await?;
        Ok(intent.gateway_capture_ref.clone()
            .or_else(|| intent.gateway_payment_ref.clone())
            .unwrap_or_default())
    }

    /// Releases an authorization hold that was never captured — the
    /// "no courier accepted this order" half of OmniDeliv's prepaid
    /// checkout. Same claim mechanism as `capture_intent` (see its state
    /// machine): idempotent when already `voided` (no gateway call), a 409
    /// ([`IntentConflict`]) when `captured`/`capturing`, claim reclaimable
    /// after its 5-minute lease when the holder crashed. On a gateway failure
    /// the claim is released only for a definite `Rejected`; an ambiguous error
    /// keeps `voiding` (a capture is then 409) and only a void retry after the
    /// lease re-drives it. The voided event is re-published on replay.
    ///
    /// A failed void is the money-safety-critical direction: the customer's
    /// funds stay ring-fenced. It is logged at `error!` and propagated, never
    /// swallowed; the retry is safe. NI voids are same-day only, so the
    /// retry must land the same day.
    ///
    /// Publishes `logisticos.payments.intent.voided` on success (not on an
    /// idempotent replay).
    pub async fn void_intent(&self, intent_id: Uuid) -> anyhow::Result<()> {
        let mut intent = self.repo.find_by_id(intent_id).await?
            .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;
        match intent.status {
            PaymentIntentStatus::Voided => return self.publish_voided(&intent).await, // idempotent replay (re-emits)
            PaymentIntentStatus::Captured | PaymentIntentStatus::Capturing => {
                return Err(IntentConflict(format!(
                    "intent {intent_id} is captured or being captured and cannot be voided"
                )).into());
            }
            PaymentIntentStatus::Authorized | PaymentIntentStatus::Voiding => {}
            _ => {
                return Err(IntentConflict(
                    "Only an authorized intent can be voided".to_string(),
                ).into());
            }
        }
        let gateway_order_ref = intent.gateway_order_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no gateway order reference"))?;
        let gateway_payment_ref = intent.gateway_payment_ref.clone()
            .ok_or_else(|| anyhow::anyhow!("intent {intent_id} has no authorized payment to void"))?;

        if !self.repo.claim_for_void(intent_id).await? {
            let current = self.repo.find_by_id(intent_id).await?
                .ok_or_else(|| anyhow::anyhow!("no payment_intent {intent_id}"))?;
            if current.status == PaymentIntentStatus::Voided {
                return self.publish_voided(&current).await;
            }
            return Err(IntentConflict(format!(
                "intent {intent_id} is {} — another capture or void holds it",
                current.status.as_str()
            )).into());
        }

        match self.gateway.void(&gateway_order_ref, &gateway_payment_ref).await {
            Ok(()) => {
                if !self.repo.complete_void(intent_id).await? {
                    tracing::warn!(
                        intent_id = %intent_id,
                        "void_intent: claim no longer held at completion; not re-publishing",
                    );
                    return Ok(());
                }
                intent.void().map_err(|e| anyhow::anyhow!("{e}"))?;
                self.publish_voided(&intent).await
            }
            Err(e) => {
                // Funds may remain ring-fenced on the customer's card; loud.
                tracing::error!(
                    intent_id = %intent_id,
                    gateway_error = %e,
                    "void_intent: gateway void call failed — funds may remain ring-fenced \
                     (NI voids are same-day only)",
                );
                self.settle_failed_claim(intent_id, "void", &e).await;
                Err(e)
            }
        }
    }
}

/// What a refund returned, for the route's response body.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RefundOutcome {
    pub refunded_cents: i64,
    pub total_refunded_cents: i64,
    pub gateway_ref: Option<String>,
}

impl RefundOutcome {
    fn of(intent: &PaymentIntent) -> Self {
        let refunded = intent.refunded_cents.unwrap_or_else(|| intent.captured_or_full());
        Self {
            refunded_cents: refunded,
            total_refunded_cents: refunded,
            gateway_ref: intent.gateway_payment_ref.clone(),
        }
    }
}

/// A capture/void that the intent's current state forbids (already captured,
/// already voided, or claimed by another in-flight caller). Carried inside the
/// `anyhow::Error` so the HTTP layer can downcast it to a 409.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct IntentConflict(pub String);

#[cfg(test)]
mod tests {
    //! Kafka is deliberately *real*, not stubbed: `PaymentIntentService` takes
    //! a concrete `Arc<KafkaProducer>` (not a trait object), so a hand-rolled
    //! fake publisher isn't an option without changing the service's
    //! constructor signature — out of scope for this task. Instead we point
    //! the producer at an in-process `rdkafka::mocking::MockCluster`, the same
    //! approach `services/dispatch/tests/integration/main.rs::create_noop_kafka`
    //! already uses: publishes complete instantly against a real (if fake)
    //! broker, so tests assert actual publish success rather than merely
    //! tolerating a real-broker timeout.

    use std::collections::HashMap;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use chrono::Utc;

    use super::*;

    /// Must match the lease in `payment_intent_repo.rs`'s claim SQL.
    const LEASE_MINUTES: i64 = 15;
    /// Must match the capture/void claim lease in `payment_intent_repo.rs`.
    const CLAIM_LEASE_MINUTES: i64 = 5;
    use crate::domain::repositories::payment_gateway::GatewaySession;

    // ── Kafka: real producer over an in-process mock broker ────────────────

    fn test_kafka_producer() -> Arc<KafkaProducer> {
        use rdkafka::mocking::MockCluster;
        let cluster = MockCluster::new(1).expect("mock kafka cluster");
        let brokers = cluster.bootstrap_servers();
        // Leak the cluster so it outlives the producer for the duration of the
        // test — acceptable for a short-lived test process (each test spins up
        // its own cluster).
        Box::leak(Box::new(cluster));
        Arc::new(KafkaProducer::new(&brokers).expect("kafka producer over mock cluster"))
    }

    // ── Fake PaymentIntentRepository ────────────────────────────────────────

    #[derive(Default)]
    struct FakeRepo {
        intents: Mutex<HashMap<Uuid, PaymentIntent>>,
        save_count: Mutex<u32>,
        /// When set, `list_expired` returns exactly this set regardless of
        /// status — lets a test stage a defensive scenario (an already-final
        /// intent showing up in the sweep) that production `list_expired`
        /// (which filters to created/pending) would never actually produce.
        expired_override: Mutex<Option<Vec<PaymentIntent>>>,
        /// When set, `save()` returns an error for this one intent id (and
        /// leaves the stored row untouched) instead of persisting it — lets a
        /// test simulate a transient DB failure for exactly one row in a
        /// batch without a real database.
        fail_save_for: Mutex<Option<Uuid>>,
        /// `last_gateway_error` per intent, as recorded by `record_claim_error`.
        claim_errors: Mutex<HashMap<Uuid, String>>,
        /// Written over its row just before the next `save_transition`, as a
        /// webhook landing between the read and the write would.
        before_transition: Mutex<Option<PaymentIntent>>,
    }

    impl FakeRepo {
        fn seed(&self, intent: PaymentIntent) {
            self.intents.lock().unwrap().insert(intent.id, intent);
        }

        fn get(&self, id: Uuid) -> PaymentIntent {
            self.intents.lock().unwrap().get(&id).cloned().expect("intent must be seeded")
        }

        fn save_count(&self) -> u32 {
            *self.save_count.lock().unwrap()
        }

        fn set_expired_override(&self, intents: Vec<PaymentIntent>) {
            *self.expired_override.lock().unwrap() = Some(intents);
        }

        fn set_fail_save_for(&self, id: Uuid) {
            *self.fail_save_for.lock().unwrap() = Some(id);
        }
    }

    #[async_trait]
    impl PaymentIntentRepository for FakeRepo {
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
            if *self.fail_save_for.lock().unwrap() == Some(intent.id) {
                anyhow::bail!("simulated save failure for intent {}", intent.id);
            }
            *self.save_count.lock().unwrap() += 1;
            self.intents.lock().unwrap().insert(intent.id, intent.clone());
            Ok(())
        }

        async fn save_transition(&self, intent: &PaymentIntent, from: PaymentIntentStatus) -> anyhow::Result<bool> {
            if *self.fail_save_for.lock().unwrap() == Some(intent.id) {
                anyhow::bail!("simulated save failure for intent {}", intent.id);
            }
            let mut intents = self.intents.lock().unwrap();
            if let Some(changed) = self.before_transition.lock().unwrap().take() {
                intents.insert(changed.id, changed);
            }
            match intents.get_mut(&intent.id) {
                Some(stored) if stored.status == from => {
                    *stored = intent.clone();
                    *self.save_count.lock().unwrap() += 1;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn list_expired(&self, before: chrono::DateTime<Utc>) -> anyhow::Result<Vec<PaymentIntent>> {
            if let Some(overridden) = self.expired_override.lock().unwrap().clone() {
                return Ok(overridden);
            }
            Ok(self.intents.lock().unwrap().values()
                .filter(|i| {
                    matches!(i.status, PaymentIntentStatus::Created | PaymentIntentStatus::Pending)
                        && i.expires_at < before
                })
                .cloned()
                .collect())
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

        async fn list_money_taken_by_reference(&self, purpose: &str, reference_type: &str, reference_id: Uuid) -> anyhow::Result<Vec<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                .filter(|i| {
                    i.purpose == purpose
                        && i.reference_type == reference_type
                        && i.reference_id == reference_id
                        && matches!(
                            i.status,
                            PaymentIntentStatus::Captured | PaymentIntentStatus::Refunding | PaymentIntentStatus::Refunded
                        )
                })
                .cloned()
                .collect())
        }

        async fn mark_refund_requested(&self, id: Uuid, amount_cents: Option<i64>) -> anyhow::Result<()> {
            if let Some(intent) = self.intents.lock().unwrap().get_mut(&id) {
                // COALESCE-equivalent: don't reset an already-recorded obligation.
                if intent.refund_requested_at.is_none() {
                    intent.refund_requested_at = Some(Utc::now());
                    intent.refund_requested_cents = amount_cents;
                }
            }
            Ok(())
        }

        async fn claim_for_refund(&self, id: Uuid) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            // Mirrors the SQL: a `Captured` row, or a `Refunding` one whose
            // claim lease has expired (an abandoned claim).
            let lease_cutoff = Utc::now() - chrono::Duration::minutes(LEASE_MINUTES);
            match intents.get_mut(&id) {
                Some(intent)
                    if intent.status == PaymentIntentStatus::Captured
                        || (intent.status == PaymentIntentStatus::Refunding
                            && intent.updated_at < lease_cutoff) =>
                {
                    intent.status = PaymentIntentStatus::Refunding;
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn list_pending_refunds(&self) -> anyhow::Result<Vec<PaymentIntent>> {
            Ok(self.intents.lock().unwrap().values()
                // Mirrors the SQL: a refund is owed, and the row is either
                // captured or holding an expired claim lease.
                // Mirrors the SQL: a refund is owed, and the row is either
                // captured or holding an expired claim lease.
                .filter(|i| i.refund_requested_at.is_some()
                    && (i.status == PaymentIntentStatus::Captured
                        || (i.status == PaymentIntentStatus::Refunding
                            && i.updated_at < Utc::now() - chrono::Duration::minutes(LEASE_MINUTES))))
                .cloned()
                .collect())
        }

        async fn claim_for_capture(&self, id: Uuid, amount_cents: i64) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            // Mirrors the SQL: `authorized`, or a `capturing` row past its lease.
            let cutoff = Utc::now() - chrono::Duration::minutes(CLAIM_LEASE_MINUTES);
            match intents.get_mut(&id) {
                Some(intent)
                    if intent.status == PaymentIntentStatus::Authorized
                        || (intent.status == PaymentIntentStatus::Capturing
                            && intent.updated_at < cutoff) =>
                {
                    intent.status = PaymentIntentStatus::Capturing;
                    intent.captured_amount_cents = Some(amount_cents);
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn claim_for_void(&self, id: Uuid) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            let cutoff = Utc::now() - chrono::Duration::minutes(CLAIM_LEASE_MINUTES);
            match intents.get_mut(&id) {
                Some(intent)
                    if intent.status == PaymentIntentStatus::Authorized
                        || (intent.status == PaymentIntentStatus::Voiding
                            && intent.updated_at < cutoff) =>
                {
                    intent.status = PaymentIntentStatus::Voiding;
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn complete_capture(&self, id: Uuid, capture_ref: &str) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            match intents.get_mut(&id) {
                Some(intent) if intent.status == PaymentIntentStatus::Capturing => {
                    intent.status = PaymentIntentStatus::Captured;
                    intent.gateway_capture_ref = Some(capture_ref.to_string());
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn complete_void(&self, id: Uuid) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            match intents.get_mut(&id) {
                Some(intent) if intent.status == PaymentIntentStatus::Voiding => {
                    intent.status = PaymentIntentStatus::Voided;
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        async fn record_claim_error(&self, id: Uuid, error: &str) -> anyhow::Result<bool> {
            let held = matches!(
                self.intents.lock().unwrap().get(&id).map(|i| i.status),
                Some(PaymentIntentStatus::Capturing | PaymentIntentStatus::Voiding)
            );
            if held {
                self.claim_errors.lock().unwrap().insert(id, error.to_string());
            }
            Ok(held)
        }

        async fn release_claim(&self, id: Uuid) -> anyhow::Result<bool> {
            let mut intents = self.intents.lock().unwrap();
            match intents.get_mut(&id) {
                Some(intent)
                    if matches!(
                        intent.status,
                        PaymentIntentStatus::Capturing | PaymentIntentStatus::Voiding
                    ) =>
                {
                    intent.status = PaymentIntentStatus::Authorized;
                    intent.captured_amount_cents = None;
                    intent.updated_at = Utc::now();
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
    }

    // ── Fake PaymentGateway ──────────────────────────────────────────────────

    enum FakeWebhook {
        Captured { order_ref: String, payment_ref: String },
        Authorized { order_ref: String, payment_ref: String },
        Failed { order_ref: String },
        Ignored,
    }

    struct FakeGateway {
        checkout_url: String,
        webhook: Mutex<Option<FakeWebhook>>,
        refund_should_fail: bool,
        refund_calls: Mutex<u32>,
        capture_should_fail: bool,
        /// When a configured capture/void failure should classify as a definite
        /// `GatewayError::Rejected` rather than `Ambiguous`.
        failure_is_rejection: bool,
        capture_calls: Mutex<u32>,
        /// What the gateway was actually asked to take. A partial capture that
        /// counted a call but sent the full amount would pass a call-count
        /// assertion and still charge the customer for the whole table.
        capture_amounts: Mutex<Vec<i64>>,
        void_should_fail: bool,
        void_calls: Mutex<u32>,
        /// What `order_outcome` answers; `Err` is a failed lookup.
        outcome: Result<OrderOutcome, String>,
        lookups: Mutex<u32>,
        /// `(order_ref, payment_ref, amount_cents, currency)` per refund.
        refund_requests: Mutex<Vec<(String, String, i64, String)>>,
    }

    impl FakeGateway {
        fn new() -> Self {
            Self {
                checkout_url: "https://pay.example/checkout/abc".into(),
                webhook: Mutex::new(None),
                refund_should_fail: false,
                refund_calls: Mutex::new(0),
                capture_should_fail: false,
                failure_is_rejection: false,
                capture_calls: Mutex::new(0),
                capture_amounts: Mutex::new(Vec::new()),
                void_should_fail: false,
                void_calls: Mutex::new(0),
                outcome: Ok(OrderOutcome::NotPaid),
                lookups: Mutex::new(0),
                refund_requests: Mutex::new(Vec::new()),
            }
        }

        fn with_webhook(mut self, webhook: FakeWebhook) -> Self {
            self.webhook = Mutex::new(Some(webhook));
            self
        }

        fn with_outcome(mut self, outcome: Result<OrderOutcome, String>) -> Self {
            self.outcome = outcome;
            self
        }

        fn with_refund_failure(mut self) -> Self {
            self.refund_should_fail = true;
            self
        }

        /// Makes a configured capture/void failure a definite rejection.
        fn rejecting(mut self) -> Self {
            self.failure_is_rejection = true;
            self
        }

        fn failure(&self, msg: &str) -> anyhow::Error {
            if self.failure_is_rejection {
                GatewayError::Rejected(msg.into()).into()
            } else {
                GatewayError::Ambiguous(msg.into()).into()
            }
        }

        fn with_capture_failure(mut self) -> Self {
            self.capture_should_fail = true;
            self
        }

        fn with_void_failure(mut self) -> Self {
            self.void_should_fail = true;
            self
        }

        fn refund_calls(&self) -> u32 {
            *self.refund_calls.lock().unwrap()
        }

        fn capture_calls(&self) -> u32 {
            *self.capture_calls.lock().unwrap()
        }

        fn capture_amounts(&self) -> Vec<i64> {
            self.capture_amounts.lock().unwrap().clone()
        }

        fn void_calls(&self) -> u32 {
            *self.void_calls.lock().unwrap()
        }
    }

    #[async_trait]
    impl PaymentGateway for FakeGateway {
        async fn create_session(&self, req: CreateSessionRequest<'_>) -> anyhow::Result<GatewaySession> {
            // The real NI adapter mints its order reference as the intent id
            // round-tripped; mirror that here so `find_by_order_ref` in the
            // service resolves correctly in tests that go through
            // `create_intent` and then a webhook.
            Ok(GatewaySession {
                checkout_url: self.checkout_url.clone(),
                gateway_order_ref: req.intent_id.to_string(),
            })
        }

        fn verify_webhook(&self, _headers: &reqwest::header::HeaderMap, _raw_body: &[u8]) -> anyhow::Result<WebhookEvent> {
            match &*self.webhook.lock().unwrap() {
                Some(FakeWebhook::Captured { order_ref, payment_ref }) => Ok(WebhookEvent::Captured {
                    gateway_order_ref: order_ref.clone(),
                    gateway_payment_ref: payment_ref.clone(),
                }),
                Some(FakeWebhook::Authorized { order_ref, payment_ref }) => Ok(WebhookEvent::Authorized {
                    gateway_order_ref: order_ref.clone(),
                    gateway_payment_ref: payment_ref.clone(),
                }),
                Some(FakeWebhook::Failed { order_ref }) => Ok(WebhookEvent::Failed {
                    gateway_order_ref: order_ref.clone(),
                }),
                Some(FakeWebhook::Ignored) => Ok(WebhookEvent::Ignored { reason: "REFUNDED".into() }),
                None => Err(anyhow::anyhow!("test did not configure a webhook event")),
            }
        }

        async fn order_outcome(&self, _gateway_order_ref: &str) -> anyhow::Result<OrderOutcome> {
            *self.lookups.lock().unwrap() += 1;
            self.outcome.clone().map_err(|e| anyhow::anyhow!(e))
        }

        async fn refund(&self, order_ref: &str, payment_ref: &str, amount_cents: i64, currency: &str) -> anyhow::Result<()> {
            *self.refund_calls.lock().unwrap() += 1;
            self.refund_requests.lock().unwrap()
                .push((order_ref.into(), payment_ref.into(), amount_cents, currency.into()));
            if self.refund_should_fail {
                return Err(self.failure("gateway refund failed"));
            }
            Ok(())
        }

        async fn capture(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str, _amount_cents: i64, _currency: &str) -> anyhow::Result<String> {
            self.capture_amounts.lock().unwrap().push(_amount_cents);
            *self.capture_calls.lock().unwrap() += 1;
            if self.capture_should_fail {
                return Err(self.failure("gateway capture failed"));
            }
            Ok("ni-capture-ref".into())
        }

        async fn void(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str) -> anyhow::Result<()> {
            *self.void_calls.lock().unwrap() += 1;
            if self.void_should_fail {
                return Err(self.failure("gateway void failed"));
            }
            Ok(())
        }
    }

    /// A gateway that fails `refund` only for one specific
    /// `gateway_payment_ref`, succeeding for every other — lets
    /// `sweep_pending_refunds` tests seed two intents in the same batch with
    /// only one of them actually failing, using a single shared gateway
    /// (`PaymentIntentService` takes one `Arc<dyn PaymentGateway>`, so two
    /// intents processed by the same sweep call necessarily share one).
    struct SelectiveFailGateway {
        fail_ref: String,
        calls: Mutex<Vec<String>>,
    }

    impl SelectiveFailGateway {
        fn new(fail_ref: impl Into<String>) -> Self {
            Self { fail_ref: fail_ref.into(), calls: Mutex::new(Vec::new()) }
        }
    }

    #[async_trait]
    impl PaymentGateway for SelectiveFailGateway {
        async fn create_session(&self, _req: CreateSessionRequest<'_>) -> anyhow::Result<GatewaySession> {
            unreachable!("not exercised by sweep_pending_refunds tests")
        }

        async fn order_outcome(&self, _gateway_order_ref: &str) -> anyhow::Result<OrderOutcome> {
            unreachable!("not exercised by sweep_pending_refunds tests")
        }

        fn verify_webhook(&self, _headers: &reqwest::header::HeaderMap, _raw_body: &[u8]) -> anyhow::Result<WebhookEvent> {
            unreachable!("not exercised by sweep_pending_refunds tests")
        }

        async fn refund(&self, _order_ref: &str, gateway_payment_ref: &str, _amount_cents: i64, _currency: &str) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(gateway_payment_ref.to_string());
            if gateway_payment_ref == self.fail_ref {
                return Err(GatewayError::Rejected(format!("gateway refund failed for {gateway_payment_ref}")).into());
            }
            Ok(())
        }

        async fn capture(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str, _amount_cents: i64, _currency: &str) -> anyhow::Result<String> {
            unreachable!("not exercised by sweep_pending_refunds tests")
        }

        async fn void(&self, _gateway_order_ref: &str, _gateway_payment_ref: &str) -> anyhow::Result<()> {
            unreachable!("not exercised by sweep_pending_refunds tests")
        }
    }

    // ── Test helpers ─────────────────────────────────────────────────────────

    fn make_intent(tenant_id: Uuid) -> PaymentIntent {
        let mut intent = PaymentIntent::new(
            tenant_id,
            "shipping_fee",
            "shipment",
            Uuid::new_v4(),
            5_000,
            "AED",
            "network_international",
            INTENT_TTL,
        );
        intent.gateway_order_ref = Some(format!("order-{}", intent.id));
        intent
    }

    fn service(repo: Arc<FakeRepo>, gateway: Arc<FakeGateway>) -> PaymentIntentService {
        PaymentIntentService::new(repo, gateway, test_kafka_producer())
    }

    // ── N-Genius confirmations and late payments ─────────────────────────────

    use rdkafka::consumer::{BaseConsumer, Consumer};
    use rdkafka::Message;

    async fn deliver(svc: &PaymentIntentService) {
        svc.handle_webhook(&reqwest::header::HeaderMap::new(), b"{}").await.expect("webhook must be accepted");
    }

    /// A service plus a reader of everything it publishes.
    fn observed(repo: Arc<FakeRepo>, gateway: Arc<FakeGateway>) -> (PaymentIntentService, BaseConsumer) {
        let cluster: &'static _ = Box::leak(Box::new(
            rdkafka::mocking::MockCluster::new(1).expect("mock kafka cluster"),
        ));
        let brokers = cluster.bootstrap_servers();
        let topics = [
            topics::PAYMENT_INTENT_CAPTURED,
            topics::PAYMENT_INTENT_AUTHORIZED,
            topics::PAYMENT_INTENT_FAILED,
            topics::PAYMENT_INTENT_VOIDED,
        ];
        for t in topics {
            cluster.create_topic(t, 1, 1).expect("topic");
        }
        let consumer: BaseConsumer = rdkafka::ClientConfig::new()
            .set("bootstrap.servers", &brokers)
            .set("group.id", "observer")
            .create()
            .expect("consumer");
        let mut partitions = rdkafka::TopicPartitionList::new();
        for t in topics {
            partitions.add_partition_offset(t, 0, rdkafka::Offset::Beginning).expect("offset");
        }
        consumer.assign(&partitions).expect("assign");
        let kafka = Arc::new(KafkaProducer::new(&brokers).expect("producer"));
        (PaymentIntentService::new(repo, gateway, kafka), consumer)
    }

    /// Topics of every event published so far.
    fn published(consumer: &BaseConsumer) -> Vec<String> {
        let mut out = Vec::new();
        let mut quiet = 0;
        while quiet < 10 {
            match consumer.poll(std::time::Duration::from_millis(100)) {
                Some(Ok(m)) => {
                    out.push(m.topic().to_string());
                    quiet = 0;
                }
                _ => quiet += 1,
            }
        }
        out.sort();
        out
    }

    /// Envelope ids of every event published so far.
    fn published_ids(consumer: &BaseConsumer) -> Vec<Uuid> {
        let mut out = Vec::new();
        let mut quiet = 0;
        while quiet < 10 {
            match consumer.poll(std::time::Duration::from_millis(100)) {
                Some(Ok(m)) => {
                    let event: serde_json::Value =
                        serde_json::from_slice(m.payload().expect("payload")).expect("json");
                    out.push(event["id"].as_str().expect("id").parse().expect("uuid"));
                    quiet = 0;
                }
                _ => quiet += 1,
            }
        }
        out
    }

    fn closed_intent(repo: &FakeRepo, status: PaymentIntentStatus) -> Uuid {
        let mut intent = make_intent(Uuid::new_v4()).with_gateway_order_ref("order-late".into());
        intent.status = status;
        let id = intent.id;
        repo.seed(intent);
        id
    }

    fn overdue_intent(repo: &FakeRepo, hours_past: i64) -> Uuid {
        let mut intent = make_intent(Uuid::new_v4()).with_gateway_order_ref("order-due".into());
        intent.expires_at = Utc::now() - chrono::Duration::hours(hours_past);
        let id = intent.id;
        repo.seed(intent);
        id
    }

    #[tokio::test]
    async fn an_ignored_notification_changes_nothing() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Ignored));
        deliver(&service(repo.clone(), gateway)).await;
        assert_eq!(repo.save_count(), 0);
    }

    #[tokio::test]
    async fn money_taken_for_a_closed_intent_is_recorded_as_owed_back_and_returned() {
        for status in [PaymentIntentStatus::Expired, PaymentIntentStatus::Failed] {
            let repo = Arc::new(FakeRepo::default());
            let id = closed_intent(&repo, status);
            let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
                order_ref: "order-late".into(),
                payment_ref: "pay-late".into(),
            }));
            let (svc, events) = observed(repo.clone(), gateway.clone());

            deliver(&svc).await;
            deliver(&svc).await; // replay

            let stored = repo.get(id);
            assert_eq!(stored.status, PaymentIntentStatus::Captured);
            assert_eq!(stored.gateway_payment_ref.as_deref(), Some("pay-late"));
            assert!(stored.refund_requested_at.is_some());
            assert_eq!(repo.save_count(), 1, "payment and obligation are one write");
            assert_eq!(published(&events), Vec::<String>::new());

            assert_eq!(svc.sweep_pending_refunds().await.unwrap(), 1);
            assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
            assert_eq!(
                *gateway.refund_requests.lock().unwrap(),
                vec![("order-late".to_string(), "pay-late".to_string(), 5_000, "AED".to_string())]
            );
            deliver(&svc).await; // replay after the money went back
            assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        }
    }

    #[tokio::test]
    async fn a_hold_placed_for_a_closed_intent_is_released() {
        for status in [PaymentIntentStatus::Expired, PaymentIntentStatus::Failed] {
            let repo = Arc::new(FakeRepo::default());
            let id = closed_intent(&repo, status);
            let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Authorized {
                order_ref: "order-late".into(),
                payment_ref: "pay-hold".into(),
            }));
            let (svc, events) = observed(repo.clone(), gateway.clone());

            deliver(&svc).await;
            deliver(&svc).await; // replay

            assert_eq!(repo.get(id).status, PaymentIntentStatus::Voided);
            assert_eq!(gateway.void_calls(), 1);
            assert_eq!(published(&events), vec![topics::PAYMENT_INTENT_VOIDED.to_string()]);
        }
    }

    #[tokio::test]
    async fn the_confirmation_of_our_own_capture_is_a_no_op_while_it_is_in_flight() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_authorized_intent(Uuid::new_v4());
        intent.status = PaymentIntentStatus::Capturing;
        let order = intent.gateway_order_ref.clone().unwrap();
        let payment = intent.gateway_payment_ref.clone().unwrap();
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new()
            .with_webhook(FakeWebhook::Captured { order_ref: order, payment_ref: payment }));
        let (svc, events) = observed(repo.clone(), gateway);

        deliver(&svc).await;

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Capturing);
        assert_eq!(repo.save_count(), 0);
        assert_eq!(published(&events), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_sweep_applies_a_payment_it_finds_on_an_overdue_order() {
        for (outcome, status, topic) in [
            (OrderOutcome::Captured { payment_ref: "pay-found".into() }, PaymentIntentStatus::Captured, topics::PAYMENT_INTENT_CAPTURED),
            (OrderOutcome::Authorized { payment_ref: "pay-found".into() }, PaymentIntentStatus::Authorized, topics::PAYMENT_INTENT_AUTHORIZED),
        ] {
            let repo = Arc::new(FakeRepo::default());
            let id = overdue_intent(&repo, 0);
            let gateway = Arc::new(FakeGateway::new().with_outcome(Ok(outcome)));
            let (svc, events) = observed(repo.clone(), gateway);

            assert_eq!(svc.sweep_expired().await.unwrap(), 0);

            let stored = repo.get(id);
            assert_eq!(stored.status, status);
            assert_eq!(stored.gateway_payment_ref.as_deref(), Some("pay-found"));
            assert_eq!(stored.refund_requested_at, None);
            assert_eq!(published(&events), vec![topic.to_string()]);
        }
    }

    #[tokio::test]
    async fn the_sweep_expires_an_order_nobody_paid() {
        let repo = Arc::new(FakeRepo::default());
        let id = overdue_intent(&repo, 0);
        let gateway = Arc::new(FakeGateway::new());
        let (svc, events) = observed(repo.clone(), gateway.clone());

        assert_eq!(svc.sweep_expired().await.unwrap(), 1);

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Expired);
        assert_eq!(*gateway.lookups.lock().unwrap(), 1);
        assert_eq!(published(&events), vec![topics::PAYMENT_INTENT_FAILED.to_string()]);
    }

    #[tokio::test]
    async fn a_failed_lookup_is_retried_for_a_day_then_the_intent_expires() {
        for (hours, expected, count) in [
            (23, PaymentIntentStatus::Pending, 0),
            (25, PaymentIntentStatus::Expired, 1),
        ] {
            let repo = Arc::new(FakeRepo::default());
            let id = overdue_intent(&repo, hours);
            let gateway = Arc::new(FakeGateway::new().with_outcome(Err("gateway unreachable".into())));

            assert_eq!(service(repo.clone(), gateway).sweep_expired().await.unwrap(), count);
            assert_eq!(repo.get(id).status, expected, "{hours}h past expiry");
        }
    }

    /// A webhook lands between the sweep reading the row and writing it.
    #[tokio::test]
    async fn the_sweep_does_not_overwrite_a_payment_recorded_meanwhile() {
        let repo = Arc::new(FakeRepo::default());
        let id = overdue_intent(&repo, 0);
        repo.set_expired_override(vec![repo.get(id)]);
        let mut paid = repo.get(id);
        paid.capture("pay-raced".into()).unwrap();
        repo.seed(paid);

        for outcome in [OrderOutcome::NotPaid, OrderOutcome::Captured { payment_ref: "pay-raced".into() }] {
            let gateway = Arc::new(FakeGateway::new().with_outcome(Ok(outcome)));
            let (svc, events) = observed(repo.clone(), gateway);
            assert_eq!(svc.sweep_expired().await.unwrap(), 0);
            let stored = repo.get(id);
            assert_eq!(stored.status, PaymentIntentStatus::Captured);
            assert_eq!(stored.gateway_payment_ref.as_deref(), Some("pay-raced"));
            assert_eq!(published(&events), Vec::<String>::new());
        }
    }

    // ── closing an unpaid page, refunding by order ──────────────────────────

    fn open_intent(repo: &FakeRepo) -> (Uuid, Uuid) {
        let intent = make_intent(Uuid::new_v4()).with_gateway_order_ref("order-open".into());
        let ids = (intent.id, intent.reference_id);
        repo.seed(intent);
        ids
    }

    #[tokio::test]
    async fn closing_an_unpaid_page_expires_it_and_announces_nothing() {
        let repo = Arc::new(FakeRepo::default());
        let (id, _) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new());
        let (svc, events) = observed(repo.clone(), gateway.clone());

        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Closed);

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Expired);
        assert_eq!(*gateway.lookups.lock().unwrap(), 1);
        assert_eq!(published(&events), Vec::<String>::new());
    }

    #[tokio::test]
    async fn closing_a_page_already_paid_at_the_bank_records_the_payment() {
        let repo = Arc::new(FakeRepo::default());
        let (id, _) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new()
            .with_outcome(Ok(OrderOutcome::Captured { payment_ref: "pay-found".into() })));
        let (svc, events) = observed(repo.clone(), gateway);

        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Paid);
        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Paid);

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Captured);
        // Announced more than once, always as the same event.
        let ids = published_ids(&events);
        assert!(!ids.is_empty());
        assert!(ids.iter().all(|e| *e == PaymentIntentService::event_id(id, "captured")), "{ids:?}");
    }

    #[tokio::test]
    async fn closing_when_the_bank_cannot_be_asked_changes_nothing() {
        let repo = Arc::new(FakeRepo::default());
        let (id, _) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new().with_outcome(Err("gateway unreachable".into())));

        let err = service(repo.clone(), gateway).close_unpaid(id).await.unwrap_err();

        assert!(err.downcast_ref::<BankUnreachable>().is_some());
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Pending);
        assert_eq!(repo.save_count(), 0);
    }

    #[tokio::test]
    async fn closing_twice_answers_closed() {
        let repo = Arc::new(FakeRepo::default());
        let (id, _) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Closed);
        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Closed);
        assert_eq!(*gateway.lookups.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn closing_a_page_that_never_reached_the_bank_asks_nobody() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.gateway_order_ref = None;
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new().with_outcome(Err("gateway unreachable".into())));

        assert_eq!(service(repo.clone(), gateway.clone()).close_unpaid(id).await.unwrap(), CloseOutcome::Closed);
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Expired);
        assert_eq!(*gateway.lookups.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn closing_an_unknown_intent_or_a_held_one_is_refused() {
        let repo = Arc::new(FakeRepo::default());
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));
        let err = svc.close_unpaid(Uuid::new_v4()).await.unwrap_err();
        assert!(err.downcast_ref::<UnknownIntentError>().is_some());

        let held = make_authorized_intent(Uuid::new_v4());
        let id = held.id;
        repo.seed(held);
        assert!(is_conflict(&svc.close_unpaid(id).await.unwrap_err()));
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Authorized);
    }

    #[tokio::test]
    async fn paying_after_closing_is_owed_back() {
        let repo = Arc::new(FakeRepo::default());
        let (id, _) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: "order-open".into(),
            payment_ref: "pay-late".into(),
        }));
        let (svc, events) = observed(repo.clone(), gateway);

        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Closed);
        deliver(&svc).await;

        let stored = repo.get(id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert!(stored.refund_requested_at.is_some());
        assert_eq!(published(&events), Vec::<String>::new());
        // Money on its way back does not count as paid.
        assert_eq!(svc.close_unpaid(id).await.unwrap(), CloseOutcome::Closed);
    }

    #[tokio::test]
    async fn a_refund_by_order_is_recorded_before_the_bank_is_asked() {
        let repo = Arc::new(FakeRepo::default());
        let (id, order) = open_intent(&repo);
        let mut paid = repo.get(id);
        paid.capture("pay-1".into()).unwrap();
        repo.seed(paid);
        let gateway = Arc::new(FakeGateway::new().with_refund_failure());

        let owed = service(repo.clone(), gateway.clone())
            .refund_by_reference("shipping_fee", "shipment", order)
            .await
            .unwrap();

        assert!(owed);
        assert_eq!(gateway.refund_calls(), 1);
        assert!(repo.get(id).refund_requested_at.is_some());
    }

    #[tokio::test]
    async fn a_refund_by_order_is_made_once() {
        let repo = Arc::new(FakeRepo::default());
        let (id, order) = open_intent(&repo);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let mut paid = repo.get(id);
        paid.capture("pay-1".into()).unwrap();
        repo.seed(paid);
        assert!(svc.refund_by_reference("shipping_fee", "shipment", order).await.unwrap());
        assert!(svc.refund_by_reference("shipping_fee", "shipment", order).await.unwrap());

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        assert_eq!(gateway.refund_calls(), 1);

        for status in [PaymentIntentStatus::Refunding, PaymentIntentStatus::Captured] {
            let mut stored = repo.get(id);
            stored.status = status;
            stored.refund_requested_at = Some(Utc::now());
            repo.seed(stored);
            assert!(svc.refund_by_reference("shipping_fee", "shipment", order).await.unwrap());
        }
        assert_eq!(gateway.refund_calls(), 1);
    }

    #[tokio::test]
    async fn a_refund_by_order_closes_the_open_page_of_an_unpaid_order() {
        let repo = Arc::new(FakeRepo::default());
        let (id, order) = open_intent(&repo);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        assert!(!svc.refund_by_reference("shipping_fee", "shipment", order).await.unwrap());

        assert_eq!(repo.get(id).status, PaymentIntentStatus::Expired);
    }

    #[tokio::test]
    async fn every_payment_of_an_order_is_refunded() {
        let repo = Arc::new(FakeRepo::default());
        let order = Uuid::new_v4();
        let ids: Vec<Uuid> = ["pay-1", "pay-2"]
            .into_iter()
            .map(|payment| {
                let mut intent = make_intent(Uuid::new_v4());
                intent.reference_id = order;
                intent.capture(payment.into()).unwrap();
                let id = intent.id;
                repo.seed(intent);
                id
            })
            .collect();
        let gateway = Arc::new(FakeGateway::new());

        assert!(service(repo.clone(), gateway.clone())
            .refund_by_reference("shipping_fee", "shipment", order)
            .await
            .unwrap());

        assert_eq!(gateway.refund_calls(), 2);
        for id in ids {
            assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        }
    }

    #[tokio::test]
    async fn a_known_payment_is_refunded_even_when_an_open_page_cannot_be_checked() {
        let repo = Arc::new(FakeRepo::default());
        let (_, order) = open_intent(&repo);
        let mut paid = make_intent(Uuid::new_v4());
        paid.reference_id = order;
        paid.capture("pay-1".into()).unwrap();
        let paid_id = paid.id;
        repo.seed(paid);
        let gateway = Arc::new(FakeGateway::new().with_outcome(Err("gateway unreachable".into())));

        let err = service(repo.clone(), gateway)
            .refund_by_reference("shipping_fee", "shipment", order)
            .await
            .unwrap_err();

        assert!(err.downcast_ref::<BankUnreachable>().is_some());
        assert!(repo.get(paid_id).refund_requested_at.is_some());
    }

    #[tokio::test]
    async fn a_close_that_loses_the_race_reads_the_row_again() {
        for turned_paid in [true, false] {
            let repo = Arc::new(FakeRepo::default());
            let (id, _) = open_intent(&repo);
            let mut changed = repo.get(id);
            if turned_paid {
                changed.capture("pay-raced".into()).unwrap();
            } else {
                changed.expire().unwrap();
            }
            *repo.before_transition.lock().unwrap() = Some(changed);
            let (svc, events) = observed(repo.clone(), Arc::new(FakeGateway::new()));

            let outcome = svc.close_unpaid(id).await.unwrap();

            if turned_paid {
                assert_eq!(outcome, CloseOutcome::Paid);
                assert_eq!(repo.get(id).status, PaymentIntentStatus::Captured);
                assert_eq!(published(&events), vec![topics::PAYMENT_INTENT_CAPTURED.to_string()]);
            } else {
                assert_eq!(outcome, CloseOutcome::Closed);
                assert_eq!(repo.get(id).status, PaymentIntentStatus::Expired);
                assert_eq!(published(&events), Vec::<String>::new());
            }
        }
    }

    // ── create_intent ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn create_intent_creates_a_session_and_saves_twice_returning_the_checkout_url() {
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let tenant_id = Uuid::new_v4();
        let reference_id = Uuid::new_v4();
        let created = svc.create_intent(CreateIntentCommand {
            tenant_id,
            purpose: "shipping_fee".into(),
            reference_type: "shipment".into(),
            reference_id,
            amount_cents: 12_345,
            currency: "AED".into(),
            return_url: "https://merchant.example/return".into(),
            action: PaymentAction::Sale,
        }).await.expect("create_intent must succeed");

        assert_eq!(created.checkout_url, "https://pay.example/checkout/abc");

        // Saved once pre-session (Created) and once post-session (Pending) —
        // both writes hit the same row (id-keyed upsert in the fake repo), so
        // the observable save COUNT is what proves the two-phase save, not
        // the map size.
        assert_eq!(repo.save_count(), 2, "must save before AND after with_gateway_order_ref");

        let stored = repo.get(created.intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Pending, "post-session save must be Pending");
        assert_eq!(stored.gateway_order_ref.as_deref(), Some(created.intent_id.to_string().as_str()));
        assert_eq!(stored.amount_cents, 12_345);
        assert_eq!(stored.reference_id, reference_id);
        assert_eq!(stored.tenant_id, tenant_id);
    }

    // ── handle_webhook: Captured ─────────────────────────────────────────────

    #[tokio::test]
    async fn handle_webhook_captured_transitions_the_found_intent_to_captured() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-1".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-txn-1".into(),
        }));
        let svc = service(repo.clone(), gateway);

        let headers = reqwest::header::HeaderMap::new();
        svc.handle_webhook(&headers, b"{}").await.expect("captured webhook must apply");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert_eq!(stored.gateway_payment_ref.as_deref(), Some("ni-txn-1"));
    }

    // ── handle_webhook: Captured is idempotent on replay ────────────────────

    #[tokio::test]
    async fn handle_webhook_captured_replay_of_the_same_payment_ref_is_a_no_op() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-2".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-txn-2".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await.expect("first delivery must apply");
        let saves_after_first = repo.save_count();

        // Redeliver the exact same webhook — must not error, and must not
        // attempt a second capture transition (find_by_gateway_payment_ref
        // short-circuits in apply_captured before find_by_order_ref/capture()).
        svc.handle_webhook(&headers, b"{}").await.expect("replay must be a no-op, not an error");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert_eq!(
            repo.save_count(), saves_after_first,
            "idempotent replay must short-circuit before any further repo.save"
        );
    }

    // ── handle_webhook: Failed ───────────────────────────────────────────────

    /// One order can take several attempts, so a declined one decides nothing:
    /// the expiry sweep closes the intent if none of them succeeds.
    #[tokio::test]
    async fn a_declined_attempt_leaves_an_open_intent_open_and_a_later_success_is_paid() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_intent(Uuid::new_v4()).with_gateway_order_ref("order-retry".into());
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Failed { order_ref: "order-retry".into() }));
        let svc = service(repo.clone(), gateway.clone());

        deliver(&svc).await;
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Pending);

        *gateway.webhook.lock().unwrap() =
            Some(FakeWebhook::Captured { order_ref: "order-retry".into(), payment_ref: "pay-2".into() });
        deliver(&svc).await;
        let stored = repo.get(id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert_eq!(stored.refund_requested_at, None, "a paid retry is kept, not refunded");
    }

    #[tokio::test]
    async fn a_declined_attempt_on_a_closed_or_paid_intent_changes_nothing() {
        for status in [
            PaymentIntentStatus::Expired,
            PaymentIntentStatus::Failed,
            PaymentIntentStatus::Captured,
            PaymentIntentStatus::Authorized,
        ] {
            let repo = Arc::new(FakeRepo::default());
            let mut intent = make_intent(Uuid::new_v4()).with_gateway_order_ref("order-ref-4".into());
            intent.status = status;
            let id = intent.id;
            repo.seed(intent);
            let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Failed { order_ref: "order-ref-4".into() }));

            deliver(&service(repo.clone(), gateway)).await;

            assert_eq!(repo.get(id).status, status);
            assert_eq!(repo.save_count(), 0);
        }
    }

    // ── handle_webhook: error classification (Rejected vs Internal) ────────
    //
    // This is the crux of the fix: NI's retry policy depends on the HTTP
    // status the handler maps each variant to, so it matters which variant
    // each failure mode produces, not just that `handle_webhook` errors.

    #[tokio::test]
    async fn handle_webhook_with_a_bad_signature_is_rejected_not_internal() {
        // FakeGateway::verify_webhook errors when no webhook was configured —
        // stands in for a real signature-verification failure (bad/missing
        // HMAC). This must classify as Rejected: a bad signature is a
        // permanent condition, and 4xx tells NI to stop retrying.
        let repo = Arc::new(FakeRepo::default());
        let gateway = Arc::new(FakeGateway::new()); // no .with_webhook(...)
        let svc = service(repo, gateway);
        let headers = reqwest::header::HeaderMap::new();

        let err = svc.handle_webhook(&headers, b"{}").await
            .expect_err("unconfigured/unverifiable webhook must error");

        assert!(
            matches!(err, WebhookError::Rejected(_)),
            "signature verification failure must be Rejected (permanent), got {err:?}"
        );
    }

    #[tokio::test]
    async fn handle_webhook_for_an_unknown_intent_is_rejected_not_internal() {
        // Signature verifies fine, but the order_ref doesn't match any
        // payment_intent this service has ever seen (nothing was seeded).
        // Judgment call documented on `UnknownIntentError`: this service has
        // a single Postgres primary with no read replica, so `find_by_id`
        // returning `None` means the row genuinely doesn't exist, not a
        // lagging read — retrying the same webhook can never manufacture a
        // row that will never exist, so this must be Rejected (permanent),
        // not Internal (retry).
        let repo = Arc::new(FakeRepo::default());
        let unknown_intent_id = Uuid::new_v4();
        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: unknown_intent_id.to_string(),
            payment_ref: "ni-txn-unknown".into(),
        }));
        let svc = service(repo, gateway);
        let headers = reqwest::header::HeaderMap::new();

        let err = svc.handle_webhook(&headers, b"{}").await
            .expect_err("webhook for an intent id we have no record of must error");

        assert!(
            matches!(err, WebhookError::Rejected(_)),
            "unknown intent must be Rejected (permanent), got {err:?}"
        );
    }

    // ── find_by_order_ref: two-way lookup (highest-consequence unverified
    // assumption in the NI integration) ─────────────────────────────────────
    //
    // `find_by_order_ref` used to assume unconditionally that NI's webhook
    // `orderReference` echoes back our own `merchant_order_reference` (our
    // intent id, passed to `create_session`). That's never been verified
    // against a live NI sandbox. If NI instead echoes its own `reference`
    // (the value `create_session` stores as `gateway_order_ref` on the
    // intent), every capture webhook would fail permanently while the
    // customer had genuinely been charged. These three tests prove both
    // conventions now resolve, and that "matches neither" still correctly
    // classifies as Rejected, not Internal.

    #[tokio::test]
    async fn handle_webhook_resolves_when_order_ref_is_our_intent_id() {
        // The convention this code assumed before the fix — must keep
        // working. Stored gateway_order_ref deliberately differs from the
        // intent id so this only passes via the id lookup, not the fallback.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("ni-ref-not-the-intent-id".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-txn-by-intent-id".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await.expect("must resolve via the intent-id convention");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert_eq!(stored.gateway_payment_ref.as_deref(), Some("ni-txn-by-intent-id"));
    }

    #[tokio::test]
    async fn handle_webhook_resolves_when_order_ref_is_nis_own_reference_not_our_intent_id() {
        // THE test that proves the risk is closed: NI's webhook
        // `orderReference` is a non-UUID string matching only the stored
        // `gateway_order_ref` — never the intent's own UUID. Before this
        // fix, `gateway_order_ref.parse::<Uuid>()` would fail and the
        // webhook would be rejected as an unknown intent (`UnknownIntentError`)
        // even though the intent genuinely exists and was genuinely captured
        // — i.e. every real NI capture webhook would have failed and no
        // payment would ever have been recorded, silently, forever.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("ni-order-ref-xyz-789".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: "ni-order-ref-xyz-789".into(), // NOT the intent id — NI's own reference
            payment_ref: "ni-txn-by-gateway-ref".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await
            .expect("must resolve via the gateway_order_ref fallback, not just the intent-id convention");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert_eq!(stored.gateway_payment_ref.as_deref(), Some("ni-txn-by-gateway-ref"));
    }

    #[tokio::test]
    async fn handle_webhook_order_ref_matching_neither_convention_is_rejected_not_internal() {
        // A seeded intent exists, but the webhook's reference matches
        // neither its id nor its stored gateway_order_ref — must still be a
        // permanent Rejected (4xx, NI stops retrying), not Internal (5xx, NI
        // retries forever against a reference that will never resolve).
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("ni-order-ref-real".into());
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: "totally-unrelated-reference".into(),
            payment_ref: "ni-txn-orphan".into(),
        }));
        let svc = service(repo, gateway);
        let headers = reqwest::header::HeaderMap::new();

        let err = svc.handle_webhook(&headers, b"{}").await
            .expect_err("a reference matching neither convention must error");

        assert!(
            matches!(err, WebhookError::Rejected(_)),
            "must be Rejected (permanent), got {err:?}"
        );
    }

    #[tokio::test]
    async fn handle_webhook_when_the_post_verification_save_fails_is_internal_not_rejected() {
        // Signature verifies, the intent is found — but persisting the
        // Captured transition fails (simulated transient DB failure). This
        // is exactly the scenario the fix exists for: NI has already
        // genuinely captured the money, so this must be Internal (retry),
        // never Rejected (which would tell NI to stop retrying and let the
        // capture go unrecorded).
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-save-fail".into());
        let intent_id = intent.id;
        repo.seed(intent);
        repo.set_fail_save_for(intent_id);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-txn-save-fail".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        let err = svc.handle_webhook(&headers, b"{}").await
            .expect_err("a save failure after signature verification must error");

        assert!(
            matches!(err, WebhookError::Internal(_)),
            "post-verification DB save failure must be Internal (retry), got {err:?}"
        );

        let stored = repo.get(intent_id);
        assert_eq!(
            stored.status, PaymentIntentStatus::Pending,
            "the failed save must not have persisted the Captured transition"
        );
    }

    // ── sweep_expired ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn sweep_expired_expires_created_and_pending_intents_past_ttl() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        // Force the fake repo to hand back exactly this intent as "expired",
        // matching what production `list_expired` would return for a
        // created/pending row whose TTL has passed.
        repo.set_expired_override(vec![repo.get(intent_id)]);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway);

        let count = svc.sweep_expired().await.expect("sweep must succeed");
        assert_eq!(count, 1);

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Expired);
    }

    #[tokio::test]
    async fn sweep_expired_leaves_an_already_captured_intent_alone() {
        // Defensive test: production `list_expired` filters to created/pending,
        // so a captured intent should never actually appear here — but if it
        // somehow did (a race, a bug elsewhere), the service's own
        // `intent.expire().is_err() { continue }` guard must protect it.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut captured = make_intent(tenant_id);
        captured.capture("ni-txn-already-captured".into()).unwrap();
        let captured_id = captured.id;
        repo.seed(captured.clone());

        repo.set_expired_override(vec![captured]);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway);

        let count = svc.sweep_expired().await.expect("sweep must succeed even with a non-expirable row");
        assert_eq!(count, 0, "count reflects how many intents were actually expired, not list_expired's length");

        let stored = repo.get(captured_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured, "must be left untouched");
    }

    #[tokio::test]
    async fn sweep_expired_continues_past_a_save_failure_for_one_intent() {
        // The crux of the fix: a repo.save() failure for one row must not
        // abort the loop and skip every OTHER stale intent in the same tick.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();

        let ok_intent = make_intent(tenant_id);
        let ok_id = ok_intent.id;
        repo.seed(ok_intent);

        let fail_intent = make_intent(tenant_id);
        let fail_id = fail_intent.id;
        repo.seed(fail_intent);

        repo.set_expired_override(vec![repo.get(ok_id), repo.get(fail_id)]);
        repo.set_fail_save_for(fail_id);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway);

        let count = svc.sweep_expired().await
            .expect("sweep must not abort the whole batch when one intent's save fails");
        assert_eq!(count, 1, "count must reflect only the successfully-expired intent, not both");

        let ok_stored = repo.get(ok_id);
        assert_eq!(ok_stored.status, PaymentIntentStatus::Expired, "the other intent must still be expired and saved");

        let fail_stored = repo.get(fail_id);
        assert_eq!(
            fail_stored.status, PaymentIntentStatus::Created,
            "a failed save must leave the persisted row untouched — expire() only mutated the in-memory copy, which was never written"
        );
    }

    // ── refund ───────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn refund_requires_a_captured_payment_reference() {
        // Never-captured intent (status == Created) is rejected by the
        // status guard in `refund()` before the gateway_payment_ref check
        // (or the gateway) is ever reached — capture() is the only path
        // that sets gateway_payment_ref, and it always sets it together
        // with the Captured status, so a Captured-but-no-ref state cannot
        // arise here. Error message therefore matches the domain-level
        // `PaymentIntent::refund()` guard, not the Option check below it.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id); // never captured — no gateway_payment_ref
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.refund(intent_id).await.expect_err("must reject refund of a never-captured intent");
        assert!(err.to_string().contains("Only a captured intent can be refunded"));
        assert_eq!(gateway.refund_calls(), 0, "gateway must never be called for an uncapturable refund");
    }

    #[tokio::test]
    async fn refund_of_an_already_refunded_intent_is_rejected_before_touching_the_gateway() {
        // The crux of the fix: PaymentIntent::refund() does not clear
        // gateway_payment_ref on transition to Refunded, so before this fix
        // a second refund() call against an already-refunded intent would
        // pass the old `gateway_payment_ref.is_some()` check and hit the
        // real gateway a second time before the domain guard rejected it.
        // The status check must now run first, so the gateway is called
        // zero times.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-already-refunded".into()).unwrap();
        intent.refund().unwrap();
        assert_eq!(intent.status, PaymentIntentStatus::Refunded);
        assert!(intent.gateway_payment_ref.is_some(), "refund() does not clear gateway_payment_ref");
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.refund(intent_id).await.expect_err("must reject a second refund of an already-refunded intent");
        assert!(err.to_string().contains("Only a captured intent can be refunded"));
        assert_eq!(gateway.refund_calls(), 0, "gateway must never be called for a non-captured intent, even a double refund");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Refunded, "must remain unchanged");
    }

    #[tokio::test]
    async fn refund_transitions_a_captured_intent_to_refunded() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-refundable".into()).unwrap();
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.refund(intent_id).await.expect("refund of a captured intent must succeed");

        assert_eq!(gateway.refund_calls(), 1);
        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Refunded);
    }

    // ── refund_intent (the internal refund route's entry point) ─────────────

    #[tokio::test]
    async fn refund_intent_refunds_the_whole_capture_by_default() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-full".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let out = svc.refund_intent(id, None, "failed_delivery").await.unwrap();

        assert_eq!(out.refunded_cents, 5_000);
        assert_eq!(out.total_refunded_cents, 5_000);
        assert_eq!(out.gateway_ref.as_deref(), Some("ni-txn-full"));
        assert_eq!(gateway.refund_calls(), 1);
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        assert_eq!(repo.get(id).refunded_cents, Some(5_000));
    }

    /// The route's idempotency contract: asking again is a 200 with the same
    /// answer and the gateway is not touched a second time.
    #[tokio::test]
    async fn a_repeated_refund_is_a_success_and_never_reaches_the_gateway_twice() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-twice".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let first = svc.refund_intent(id, None, "failed_delivery").await.unwrap();
        let second = svc.refund_intent(id, None, "failed_delivery").await.unwrap();

        assert_eq!(first, second);
        assert_eq!(gateway.refund_calls(), 1, "the gateway must be called exactly once");
    }

    #[tokio::test]
    async fn a_requested_amount_above_what_is_left_is_clamped() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-clamp".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        let out = svc.refund_intent(id, Some(999_999), "x").await.unwrap();

        assert_eq!(out.refunded_cents, 5_000, "never more than was captured");
    }

    #[tokio::test]
    async fn a_partial_refund_returns_only_that_amount() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-partial".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        let out = svc.refund_intent(id, Some(1_200), "x").await.unwrap();

        assert_eq!(out.refunded_cents, 1_200);
        assert_eq!(repo.get(id).refunded_cents, Some(1_200));
    }

    #[tokio::test]
    async fn a_non_positive_amount_is_refused_before_any_gateway_call() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-zero".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        assert!(svc.refund_intent(id, Some(0), "x").await.is_err());
        assert_eq!(gateway.refund_calls(), 0);
    }

    /// 409, not 500, for an intent that was never captured — and no gateway call.
    #[tokio::test]
    async fn refunding_a_non_captured_intent_is_a_conflict() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_intent(Uuid::new_v4()); // Created, never captured
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.refund_intent(id, None, "x").await.expect_err("must be refused");

        assert!(is_conflict(&err), "must be an IntentConflict so the route answers 409: {err}");
        assert_eq!(gateway.refund_calls(), 0);
    }

    /// A voided hold was never money; refunding it is a conflict too.
    #[tokio::test]
    async fn refunding_a_voided_intent_is_a_conflict() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.status = PaymentIntentStatus::Voided;
        let id = intent.id;
        repo.seed(intent);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        let err = svc.refund_intent(id, None, "x").await.expect_err("must be refused");
        assert!(is_conflict(&err));
    }

    /// A gateway failure is not a conflict (the route answers 5xx so the caller
    /// retries) and leaves the obligation recorded for the sweep.
    #[tokio::test]
    async fn a_gateway_failure_is_retryable_and_leaves_the_obligation_for_the_sweep() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture("ni-txn-down".into()).unwrap();
        let id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new().with_refund_failure().rejecting());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.refund_intent(id, None, "x").await.expect_err("gateway is down");
        assert!(!is_conflict(&err));

        let stored = repo.get(id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        assert!(stored.refund_requested_at.is_some());
        assert_eq!(stored.refund_requested_cents, Some(5_000));

        // The sweep picks it up once the gateway recovers.
        let healthy = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), healthy.clone());
        assert_eq!(svc.sweep_pending_refunds().await.unwrap(), 1);
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
    }

    // Gap 1 + Gap 2 (money-safety review): before this fix, a gateway
    // failure just propagated the error and left the DB untouched — no
    // atomic claim existed to revert. Now `refund()` claims (captured ->
    // refunding) before calling the gateway, and reverts (refunding ->
    // captured) on failure, so `repo.save` IS called once here (the revert)
    // — this replaces the old "must not persist a state change" assertion,
    // which described the pre-claim behavior. `refund_requested_at` is
    // asserted to survive the round trip: it's what makes the intent
    // discoverable by `sweep_pending_refunds` afterwards (see the next test).
    #[tokio::test]
    async fn refund_leaves_the_intent_captured_when_the_gateway_call_fails() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-gateway-down".into()).unwrap();
        intent.refund_requested_at = Some(Utc::now()); // as ShipmentCancelledConsumer would have set via mark_refund_requested
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_refund_failure().rejecting());
        let svc = service(repo.clone(), gateway.clone());

        let saves_before = repo.save_count();
        let err = svc.refund(intent_id).await.expect_err("gateway failure must propagate as an error");
        assert!(err.to_string().contains("gateway refund failed"));

        assert_eq!(gateway.refund_calls(), 1);
        assert_eq!(
            repo.save_count(), saves_before + 1,
            "exactly one save: the revert of the 'refunding' claim back to 'captured'"
        );
        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured, "must remain captured, not stuck in refunding, not silently refunded");
        assert!(stored.refund_requested_at.is_some(), "the refund obligation must survive the revert so the sweep can retry it");
    }

    fn refund_owed(repo: &FakeRepo) -> Uuid {
        let mut intent = make_intent(Uuid::new_v4());
        intent.capture(format!("ni-txn-{}", intent.id)).unwrap();
        let id = intent.id;
        repo.seed(intent);
        id
    }

    #[tokio::test]
    async fn a_refused_refund_gives_the_claim_back_and_can_be_retried_at_once() {
        let repo = Arc::new(FakeRepo::default());
        let id = refund_owed(&repo);
        let refusing = Arc::new(FakeGateway::new().with_refund_failure().rejecting());
        service(repo.clone(), refusing).refund_intent(id, None, "x").await.expect_err("refused");
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Captured);

        let healthy = Arc::new(FakeGateway::new());
        service(repo.clone(), healthy.clone()).refund_intent(id, None, "x").await.expect("retry");
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        assert_eq!(healthy.refund_calls(), 1);
    }

    #[tokio::test]
    async fn an_unclear_refund_is_not_sent_again_until_the_lease_ends() {
        let repo = Arc::new(FakeRepo::default());
        let id = refund_owed(&repo);
        let unclear = Arc::new(FakeGateway::new().with_refund_failure());
        let svc = service(repo.clone(), unclear.clone());
        svc.refund_intent(id, None, "x").await.expect_err("no clear answer");

        let held = repo.get(id);
        assert_eq!(held.status, PaymentIntentStatus::Refunding);
        assert_eq!(held.refund_requested_cents, Some(5_000), "the obligation stays");
        assert!(held.refund_requested_at.is_some());

        let healthy = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), healthy.clone());
        assert!(is_conflict(&svc.refund_intent(id, None, "x").await.unwrap_err()));
        assert!(is_conflict(&svc.refund(id).await.unwrap_err()));
        assert_eq!(svc.sweep_pending_refunds().await.unwrap(), 0);
        assert_eq!(healthy.refund_calls(), 0);

        repo.intents.lock().unwrap().get_mut(&id).unwrap().updated_at =
            Utc::now() - chrono::Duration::minutes(LEASE_MINUTES + 1);
        assert_eq!(svc.sweep_pending_refunds().await.unwrap(), 1);
        assert_eq!(svc.sweep_pending_refunds().await.unwrap(), 0);
        assert_eq!(repo.get(id).status, PaymentIntentStatus::Refunded);
        assert_eq!(healthy.refund_calls(), 1);
    }

    // ── refund: atomic claim (Gap 2) ────────────────────────────────────────

    /// A process that dies between claiming a refund and completing it must
    /// not strand the customer's money. The claim is a lease, so the retry
    /// sweep reclaims it; without that, the row sits in `refunding` forever,
    /// invisible to the sweep, with the customer still charged.
    #[tokio::test]
    async fn an_abandoned_refund_claim_is_reclaimed_once_its_lease_expires() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-abandoned".into()).unwrap();
        intent.status = PaymentIntentStatus::Refunding;
        intent.refund_requested_at = Some(Utc::now() - chrono::Duration::hours(1));
        intent.updated_at = Utc::now() - chrono::Duration::minutes(LEASE_MINUTES + 5);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let refunded = svc.sweep_pending_refunds().await.expect("sweep must not error");

        assert_eq!(refunded, 1, "an abandoned claim must be retried, not stranded forever");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Refunded);
        assert_eq!(gateway.refund_calls(), 1, "the reclaimed refund must actually reach the gateway");
    }

    /// The other half: a claim still inside its lease is a refund genuinely in
    /// flight, and must not be duplicated.
    #[tokio::test]
    async fn a_fresh_refund_claim_is_not_reclaimed() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-inflight".into()).unwrap();
        intent.status = PaymentIntentStatus::Refunding;
        intent.refund_requested_at = Some(Utc::now());
        intent.updated_at = Utc::now();
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let refunded = svc.sweep_pending_refunds().await.expect("sweep must not error");

        assert_eq!(refunded, 0, "a refund still in flight must not be retried");
        assert_eq!(gateway.refund_calls(), 0, "the gateway must not be called twice for one refund");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Refunding);
    }


    #[tokio::test]
    async fn claim_for_refund_only_lets_one_caller_win_the_race() {
        // Unit-level proof of the primitive itself: two calls against the
        // same captured row — only the first may claim it.
        let repo = FakeRepo::default();
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-claim-race".into()).unwrap();
        let intent_id = intent.id;
        repo.seed(intent);

        let first = repo.claim_for_refund(intent_id).await.unwrap();
        let second = repo.claim_for_refund(intent_id).await.unwrap();

        assert!(first, "first claim must win");
        assert!(!second, "second claim on an already-refunding row must lose");
    }

    #[tokio::test]
    async fn refund_does_not_call_the_gateway_when_another_caller_already_holds_the_claim() {
        // Simulates the real race Gap 2 closes: the cancellation consumer and
        // the pending-refund sweep can both reach `refund()` for the same
        // intent. Here "the other caller" is simulated by claiming the
        // intent directly against the repo before `svc.refund()` runs, as
        // the losing caller.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-race".into()).unwrap();
        let intent_id = intent.id;
        repo.seed(intent);

        assert!(repo.claim_for_refund(intent_id).await.unwrap(), "setup: the other (winning) caller's claim must succeed");

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.refund(intent_id).await.expect_err("a caller that lost the claim race must not proceed");
        assert_eq!(gateway.refund_calls(), 0, "the gateway must never be called by the caller that lost the claim race");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Refunding, "still owned by the winning caller — untouched by the loser");
    }

    // ── sweep_pending_refunds ────────────────────────────────────────────────

    #[tokio::test]
    async fn sweep_pending_refunds_retries_a_previously_failed_refund_and_succeeds() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id);
        intent.capture("ni-txn-retry-me".into()).unwrap();
        intent.refund_requested_at = Some(Utc::now());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new()); // succeeds this time
        let svc = service(repo.clone(), gateway.clone());

        let count = svc.sweep_pending_refunds().await.expect("sweep must succeed");
        assert_eq!(count, 1);
        assert_eq!(gateway.refund_calls(), 1);

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Refunded);
    }

    #[tokio::test]
    async fn sweep_pending_refunds_returns_the_actually_refunded_count_and_continues_past_a_failure() {
        // Seed two intents with an outstanding refund obligation: one whose
        // gateway call will succeed, one whose gateway call will keep
        // failing (a single shared FakeGateway can only be configured to
        // always-fail or always-succeed, so the "failing" row uses an
        // intent id the FakeGateway is never asked to know about — instead
        // we drive the failure via a per-intent gateway wrapper).
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();

        let mut ok_intent = make_intent(tenant_id);
        ok_intent.capture("ni-txn-sweep-ok".into()).unwrap();
        ok_intent.refund_requested_at = Some(Utc::now());
        let ok_id = ok_intent.id;
        repo.seed(ok_intent);

        let mut fail_intent = make_intent(tenant_id);
        fail_intent.capture("ni-txn-sweep-fail".into()).unwrap();
        fail_intent.refund_requested_at = Some(Utc::now());
        let fail_id = fail_intent.id;
        repo.seed(fail_intent);

        let gateway = Arc::new(SelectiveFailGateway::new("ni-txn-sweep-fail"));
        let svc = PaymentIntentService::new(repo.clone(), gateway.clone(), test_kafka_producer());

        let count = svc.sweep_pending_refunds().await
            .expect("sweep must not abort the whole batch when one intent's refund fails");
        assert_eq!(count, 1, "count must reflect only the successfully-refunded intent");

        let ok_stored = repo.get(ok_id);
        assert_eq!(ok_stored.status, PaymentIntentStatus::Refunded);

        let fail_stored = repo.get(fail_id);
        assert_eq!(fail_stored.status, PaymentIntentStatus::Captured, "left retryable, not stuck in refunding");
        assert!(fail_stored.refund_requested_at.is_some(), "obligation preserved for the next sweep tick");
    }

    // ── authorize-then-capture, with void ───────────────────────────────────
    //
    // OmniDeliv's prepaid-checkout foundation: ring-fence funds on order
    // placement (Authorize), then either capture once a courier accepts or
    // void if none does. The highest-risk item here is the CAPTURED/AUTHORISED
    // webhook split (previously conflated into one WebhookEvent::Captured) —
    // see the dedicated tests below and in network_international.rs.

    fn make_authorized_intent(tenant_id: Uuid) -> PaymentIntent {
        let mut intent = make_intent(tenant_id).with_gateway_order_ref("ord-auth-ref".into());
        intent.authorize("ni-auth-ref".into()).expect("authorize from Pending must succeed");
        intent
    }

    #[tokio::test]
    async fn handle_webhook_authorised_transitions_to_authorized_not_captured() {
        // THE regression test for the CAPTURED/AUTHORISED split at the
        // service layer (network_international.rs has the adapter-layer
        // proof). An AUTHORISED webhook must land the intent at Authorized
        // — money is only ring-fenced — never at Captured.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-auth".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Authorized {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-auth-1".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await.expect("authorised webhook must apply");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Authorized, "must be Authorized, NOT Captured");
        assert_eq!(stored.gateway_payment_ref.as_deref(), Some("ni-auth-1"));
    }

    #[tokio::test]
    async fn handle_webhook_captured_still_transitions_to_captured_not_authorized() {
        // Regression guard on the split, from the other direction: a real
        // SALE-path CAPTURED webhook must be entirely unaffected by adding
        // the AUTHORISED branch.
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-cap".into());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Captured {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-cap-1".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await.expect("captured webhook must apply");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured, "must remain Captured, not Authorized");
    }

    #[tokio::test]
    async fn handle_webhook_authorised_replay_after_capture_intent_already_ran_is_a_no_op() {
        // Out-of-order redelivery: capture_intent already advanced the
        // intent to Captured (same gateway_payment_ref, since
        // capture_authorized() never changes it — see that method's doc
        // comment) by the time a late AUTHORISED webhook arrives. Must be a
        // silent no-op, not an error (falling through to intent.authorize()
        // on an already-Captured intent would otherwise reject it).
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let mut intent = make_intent(tenant_id).with_gateway_order_ref("order-ref-late".into());
        intent.authorize("ni-late-1".into()).unwrap();
        let amt = intent.amount_cents;
        intent.capture_authorized(amt).unwrap();
        assert_eq!(intent.status, PaymentIntentStatus::Captured);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_webhook(FakeWebhook::Authorized {
            order_ref: intent_id.to_string(),
            payment_ref: "ni-late-1".into(),
        }));
        let svc = service(repo.clone(), gateway);
        let headers = reqwest::header::HeaderMap::new();

        svc.handle_webhook(&headers, b"{}").await.expect("late redelivery must be a no-op, not an error");

        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured, "must remain Captured");
    }

    // ── capture_intent ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_partial_capture_takes_only_what_was_asked_for() {
        // ADR-0017's acceptance barrier: the table authorized the whole basket,
        // one stall refused, and only the accepted subtotal may be taken.
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        let authorized = intent.amount_cents;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let partial = authorized - 1;
        svc.capture_intent(intent_id, Some(partial)).await.expect("a partial capture must succeed");

        assert_eq!(
            gateway.capture_amounts(), vec![partial],
            "the gateway must be asked for the partial amount, not the authorization",
        );
        let stored = repo.get(intent_id);
        assert_eq!(stored.captured_amount_cents, Some(partial), "what was taken is recorded");
        assert_eq!(stored.amount_cents, authorized, "what was authorized is never rewritten");
        assert_eq!(stored.uncaptured_remainder_cents(), 1, "the untaken remainder is answerable");
    }

    #[tokio::test]
    async fn capturing_more_than_was_authorized_never_reaches_the_gateway() {
        // Validated before the call: a rejected amount must cost a round trip
        // to nobody, and must never leave a gateway capture the domain then
        // refuses to record.
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        let over = intent.amount_cents + 1;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, Some(over)).await.expect_err("must refuse to over-capture");

        assert_eq!(gateway.capture_calls(), 0, "the gateway must not have been called");
        assert_eq!(
            repo.get(intent_id).status, PaymentIntentStatus::Authorized,
            "the hold must be left intact for a later, valid capture",
        );
    }

    #[tokio::test]
    async fn capturing_zero_is_refused_rather_than_treated_as_a_void() {
        // They are different events downstream and different things to a
        // customer, so the caller has to say which one they meant.
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, Some(0)).await.expect_err("a zero capture must be refused");
        assert_eq!(gateway.capture_calls(), 0);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Authorized);
    }

    #[tokio::test]
    async fn a_full_capture_is_still_the_default_for_a_caller_that_names_no_amount() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        let authorized = intent.amount_cents;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect("a full capture must succeed");

        assert_eq!(gateway.capture_amounts(), vec![authorized]);
        assert_eq!(repo.get(intent_id).uncaptured_remainder_cents(), 0, "nothing left holding");
    }

    #[tokio::test]
    async fn capture_intent_on_an_authorized_intent_captures_and_publishes_the_captured_event() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect("capture of an authorized intent must succeed");

        assert_eq!(gateway.capture_calls(), 1, "gateway must be called exactly once");
        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Captured);
        // The authorization's payment reference must survive capture unchanged.
        assert_eq!(stored.gateway_payment_ref.as_deref(), Some("ni-auth-ref"));
    }

    #[tokio::test]
    async fn capture_intent_on_a_non_authorized_intent_is_rejected_without_calling_the_gateway() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id); // still Created — never authorized
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.capture_intent(intent_id, None).await.expect_err("must reject a non-authorized intent");
        assert!(err.to_string().contains("Only an authorized intent can be captured"));
        assert_eq!(gateway.capture_calls(), 0, "gateway must never be called for a non-authorized intent");
    }

    #[tokio::test]
    async fn capture_intent_reverts_to_authorized_when_the_gateway_call_fails() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_capture_failure().rejecting());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.capture_intent(intent_id, None).await.expect_err("gateway failure must propagate");
        assert!(err.to_string().contains("gateway capture failed"));

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Authorized, "must revert to Authorized, not stay stuck at captured");
    }

    #[tokio::test]
    async fn concurrent_capture_the_second_caller_loses_the_claim_and_never_reaches_the_gateway() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        // Simulate the other (winning) caller claiming first, directly
        // against the repo — same technique
        // `refund_does_not_call_the_gateway_when_another_caller_already_holds_the_claim`
        // uses above.
        assert!(repo.claim_for_capture(intent_id, 5_000).await.unwrap(), "setup: the winning claim must succeed");

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect_err("the loser of the claim race must not proceed");
        assert_eq!(gateway.capture_calls(), 0, "gateway must never be called by the caller that lost the claim race");

        let stored = repo.get(intent_id);
        assert_eq!(stored.status, PaymentIntentStatus::Capturing, "still owned by the winning (simulated) caller");
    }

    // ── void_intent ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn void_intent_on_an_authorized_intent_releases_the_hold() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.void_intent(intent_id).await.expect("void of an authorized intent must succeed");

        assert_eq!(gateway.void_calls(), 1, "gateway must be called exactly once");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided);
    }

    #[tokio::test]
    async fn void_intent_on_a_non_authorized_intent_is_rejected_without_calling_the_gateway() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_intent(tenant_id); // still Created
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.void_intent(intent_id).await.expect_err("must reject a non-authorized intent");
        assert!(err.to_string().contains("Only an authorized intent can be voided"));
        assert_eq!(gateway.void_calls(), 0);
    }

    // Money-safety regression: a failed void must be LOUD (the error
    // propagates, never swallowed) and RECOVERABLE (the claim reverts back
    // to Authorized so a retry is safe) — see `void_intent`'s doc comment.
    // An auth we failed to release is money still ring-fenced on a
    // customer's card.
    #[tokio::test]
    async fn void_intent_reverts_to_authorized_and_propagates_the_error_when_the_gateway_call_fails() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new().with_void_failure().rejecting());
        let svc = service(repo.clone(), gateway.clone());

        let err = svc.void_intent(intent_id).await.expect_err("gateway void failure must propagate, never be swallowed");
        assert!(err.to_string().contains("gateway void failed"));

        let stored = repo.get(intent_id);
        assert_eq!(
            stored.status, PaymentIntentStatus::Authorized,
            "must revert to Authorized (recoverable — a retry can safely call void_intent again), \
             not be left stuck claiming a void that never actually happened"
        );
    }

    // ── idempotency / mutual exclusion (retry-safe money path) ──────────────

    #[tokio::test]
    async fn double_capture_reaches_the_gateway_once_and_both_calls_succeed() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect("first capture");
        svc.capture_intent(intent_id, None).await.expect("a retried capture must succeed, not error");

        assert_eq!(gateway.capture_calls(), 1, "a retry must never hit the gateway again");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured);
    }

    #[tokio::test]
    async fn double_void_reaches_the_gateway_once_and_both_calls_succeed() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.void_intent(intent_id).await.expect("first void");
        svc.void_intent(intent_id).await.expect("a retried void must succeed, not error");

        assert_eq!(gateway.void_calls(), 1, "a retry must never hit the gateway again");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided);
    }

    #[tokio::test]
    async fn void_after_capture_is_refused_and_never_reaches_the_gateway() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect("capture");
        svc.void_intent(intent_id).await.expect_err("a captured intent must not be voidable");

        assert_eq!(gateway.void_calls(), 0);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured);
    }

    #[tokio::test]
    async fn capture_after_void_is_refused_and_never_reaches_the_gateway() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.void_intent(intent_id).await.expect("void");
        svc.capture_intent(intent_id, None).await.expect_err("a voided intent must not be capturable");

        assert_eq!(gateway.capture_calls(), 0);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided);
    }

    #[tokio::test]
    async fn a_capture_and_a_void_racing_reach_the_gateway_exactly_once_between_them() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = Arc::new(service(repo.clone(), gateway.clone()));

        let a = { let s = svc.clone(); tokio::spawn(async move { s.capture_intent(intent_id, None).await }) };
        let b = { let s = svc.clone(); tokio::spawn(async move { s.void_intent(intent_id).await }) };
        let (ra, rb) = (a.await.unwrap(), b.await.unwrap());

        assert_eq!(gateway.capture_calls() + gateway.void_calls(), 1, "only one side may reach the gateway");
        assert!(ra.is_ok() != rb.is_ok(), "exactly one side wins");
    }

    fn is_conflict(e: &anyhow::Error) -> bool {
        e.downcast_ref::<IntentConflict>().is_some()
    }

    #[tokio::test]
    async fn the_exclusion_errors_are_409_conflicts() {
        let repo = Arc::new(FakeRepo::default());
        let a = make_authorized_intent(Uuid::new_v4());
        let b = make_authorized_intent(Uuid::new_v4());
        let (a_id, b_id) = (a.id, b.id);
        repo.seed(a);
        repo.seed(b);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        svc.capture_intent(a_id, None).await.expect("capture");
        assert!(is_conflict(&svc.void_intent(a_id).await.unwrap_err()), "void after capture");
        svc.void_intent(b_id).await.expect("void");
        assert!(is_conflict(&svc.capture_intent(b_id, None).await.unwrap_err()), "capture after void");
    }

    #[tokio::test]
    async fn a_retried_capture_returns_the_original_capture_reference() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let svc = service(repo.clone(), Arc::new(FakeGateway::new()));

        let first = svc.capture_intent(intent_id, None).await.expect("capture");
        let second = svc.capture_intent(intent_id, None).await.expect("replay");
        assert_eq!(first, "ni-capture-ref");
        assert_eq!(second, first);
    }

    #[tokio::test]
    async fn a_replayed_capture_for_a_different_amount_is_a_conflict_not_a_silent_success() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, Some(1_000)).await.expect("partial capture");
        let err = svc.capture_intent(intent_id, Some(2_000)).await.unwrap_err();
        assert!(is_conflict(&err));
        assert_eq!(gateway.capture_calls(), 1);
    }

    #[tokio::test]
    async fn a_live_capturing_claim_is_a_409_in_progress_with_no_gateway_call() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        assert!(repo.claim_for_capture(intent_id, 5_000).await.unwrap());
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        assert!(is_conflict(&svc.capture_intent(intent_id, None).await.unwrap_err()));
        assert!(is_conflict(&svc.void_intent(intent_id).await.unwrap_err()));
        assert_eq!(gateway.capture_calls() + gateway.void_calls(), 0);
    }

    fn age_claim(repo: &FakeRepo, id: Uuid) {
        repo.intents.lock().unwrap().get_mut(&id).unwrap().updated_at =
            Utc::now() - chrono::Duration::minutes(CLAIM_LEASE_MINUTES + 1);
    }

    #[tokio::test]
    async fn an_ambiguous_capture_error_keeps_the_claim_and_blocks_a_void() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        // Plain failure = Ambiguous (e.g. a timeout: NI may have captured).
        let ambiguous = Arc::new(FakeGateway::new().with_capture_failure());
        service(repo.clone(), ambiguous.clone())
            .capture_intent(intent_id, None).await.expect_err("error is surfaced");

        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Capturing, "claim must be KEPT");
        assert!(repo.claim_errors.lock().unwrap().contains_key(&intent_id), "error recorded");

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());
        // Void is a 409 with no gateway call — even after the lease expires.
        assert!(is_conflict(&svc.void_intent(intent_id).await.unwrap_err()));
        age_claim(&repo, intent_id);
        assert!(is_conflict(&svc.void_intent(intent_id).await.unwrap_err()));
        assert_eq!(gateway.void_calls(), 0);
    }

    #[tokio::test]
    async fn an_ambiguous_capture_is_redriven_by_a_capture_retry_only_after_the_lease() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        service(repo.clone(), Arc::new(FakeGateway::new().with_capture_failure()))
            .capture_intent(intent_id, None).await.expect_err("ambiguous");

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());
        assert!(is_conflict(&svc.capture_intent(intent_id, None).await.unwrap_err()), "fresh claim");
        assert_eq!(gateway.capture_calls(), 0);

        age_claim(&repo, intent_id);
        svc.capture_intent(intent_id, None).await.expect("stale claim is re-driven");
        assert_eq!(gateway.capture_calls(), 1);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured);
    }

    #[tokio::test]
    async fn an_ambiguous_void_error_keeps_the_claim_and_blocks_a_capture() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        service(repo.clone(), Arc::new(FakeGateway::new().with_void_failure()))
            .void_intent(intent_id).await.expect_err("ambiguous");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voiding);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());
        age_claim(&repo, intent_id);
        assert!(is_conflict(&svc.capture_intent(intent_id, None).await.unwrap_err()));
        assert_eq!(gateway.capture_calls(), 0);
        svc.void_intent(intent_id).await.expect("void retry after the lease re-drives it");
        assert_eq!(gateway.void_calls(), 1);
    }

    #[tokio::test]
    async fn a_rejected_capture_releases_the_claim_and_records_nothing() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        service(repo.clone(), Arc::new(FakeGateway::new().with_capture_failure().rejecting()))
            .capture_intent(intent_id, None).await.expect_err("rejected");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Authorized);
        assert!(repo.claim_errors.lock().unwrap().is_empty());
    }

    #[test]
    fn event_ids_are_deterministic_per_intent_and_kind() {
        let id = Uuid::new_v4();
        assert_eq!(PaymentIntentService::event_id(id, "captured"), PaymentIntentService::event_id(id, "captured"));
        assert_ne!(PaymentIntentService::event_id(id, "captured"), PaymentIntentService::event_id(id, "voided"));
        assert_ne!(PaymentIntentService::event_id(id, "captured"), PaymentIntentService::event_id(Uuid::new_v4(), "captured"));
    }

    #[tokio::test]
    async fn a_capture_claim_abandoned_by_a_crash_is_reclaimed_after_its_lease() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_authorized_intent(Uuid::new_v4());
        // The crashed attempt: claimed `capturing` for the full amount, never answered.
        intent.status = PaymentIntentStatus::Capturing;
        intent.captured_amount_cents = Some(intent.amount_cents);
        intent.updated_at = Utc::now() - chrono::Duration::minutes(CLAIM_LEASE_MINUTES + 1);
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.capture_intent(intent_id, None).await.expect("a retry must recover a stale claim");

        assert_eq!(gateway.capture_calls(), 1);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured);
    }

    #[tokio::test]
    async fn a_void_claim_abandoned_by_a_crash_is_reclaimed_after_its_lease() {
        let repo = Arc::new(FakeRepo::default());
        let mut intent = make_authorized_intent(Uuid::new_v4());
        intent.status = PaymentIntentStatus::Voiding;
        intent.updated_at = Utc::now() - chrono::Duration::minutes(CLAIM_LEASE_MINUTES + 1);
        let intent_id = intent.id;
        repo.seed(intent);
        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.void_intent(intent_id).await.expect("a retry must recover a stale void claim");

        assert_eq!(gateway.void_calls(), 1);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided);
    }

    #[tokio::test]
    async fn gateway_failure_leaves_the_intent_retryable_and_a_retry_succeeds() {
        let repo = Arc::new(FakeRepo::default());
        let intent = make_authorized_intent(Uuid::new_v4());
        let intent_id = intent.id;
        repo.seed(intent);
        let failing = Arc::new(FakeGateway::new().with_capture_failure().rejecting());
        service(repo.clone(), failing.clone())
            .capture_intent(intent_id, None).await.expect_err("gateway failure is surfaced");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Authorized);

        let healthy = Arc::new(FakeGateway::new());
        service(repo.clone(), healthy.clone())
            .capture_intent(intent_id, None).await.expect("retry after a gateway failure must work");
        assert_eq!(healthy.capture_calls(), 1);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Captured);
    }

    #[tokio::test]
    async fn a_voided_intent_can_never_be_captured_or_refunded() {
        let repo = Arc::new(FakeRepo::default());
        let tenant_id = Uuid::new_v4();
        let intent = make_authorized_intent(tenant_id);
        let intent_id = intent.id;
        repo.seed(intent);

        let gateway = Arc::new(FakeGateway::new());
        let svc = service(repo.clone(), gateway.clone());

        svc.void_intent(intent_id).await.expect("void must succeed");
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided);

        let capture_err = svc.capture_intent(intent_id, None).await.expect_err("a voided intent must never be capturable");
        assert!(capture_err.downcast_ref::<IntentConflict>().is_some(), "must be a 409-class conflict");

        let refund_err = svc.refund(intent_id).await.expect_err("a voided intent must never be refundable");
        assert!(refund_err.to_string().contains("Only a captured intent can be refunded"));

        assert_eq!(gateway.capture_calls(), 0);
        assert_eq!(gateway.refund_calls(), 0);
        assert_eq!(repo.get(intent_id).status, PaymentIntentStatus::Voided, "must remain Voided throughout");
    }
}
