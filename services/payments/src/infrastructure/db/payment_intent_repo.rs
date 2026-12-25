//! Postgres implementation of `PaymentIntentRepository`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::entities::{PaymentIntent, PaymentIntentStatus};
use crate::domain::repositories::PaymentIntentRepository;

pub struct PgPaymentIntentRepository {
    pool: PgPool,
}

impl PgPaymentIntentRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(sqlx::FromRow)]
struct PaymentIntentRow {
    id: Uuid,
    tenant_id: Uuid,
    purpose: String,
    reference_type: String,
    reference_id: Uuid,
    amount_cents: i64,
    currency: String,
    status: String,
    gateway: String,
    gateway_order_ref: Option<String>,
    gateway_payment_ref: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    refund_requested_at: Option<DateTime<Utc>>,
    captured_amount_cents: Option<i64>,
    refund_requested_cents: Option<i64>,
    refunded_cents: Option<i64>,
    gateway_capture_ref: Option<String>,
}

impl TryFrom<PaymentIntentRow> for PaymentIntent {
    type Error = anyhow::Error;

    fn try_from(row: PaymentIntentRow) -> Result<Self, Self::Error> {
        let status = PaymentIntentStatus::parse(&row.status)
            .ok_or_else(|| anyhow::anyhow!("unknown payment_intents.status: {}", row.status))?;
        Ok(PaymentIntent {
            id: row.id,
            tenant_id: row.tenant_id,
            purpose: row.purpose,
            reference_type: row.reference_type,
            reference_id: row.reference_id,
            amount_cents: row.amount_cents,
            currency: row.currency,
            status,
            gateway: row.gateway,
            gateway_order_ref: row.gateway_order_ref,
            gateway_payment_ref: row.gateway_payment_ref,
            created_at: row.created_at,
            updated_at: row.updated_at,
            expires_at: row.expires_at,
            refund_requested_at: row.refund_requested_at,
            captured_amount_cents: row.captured_amount_cents,
            refund_requested_cents: row.refund_requested_cents,
            refunded_cents: row.refunded_cents,
            gateway_capture_ref: row.gateway_capture_ref,
        })
    }
}

const INTENT_COLS: &str = "id, tenant_id, purpose, reference_type, reference_id, \
    amount_cents, currency, status, gateway, gateway_order_ref, gateway_payment_ref, \
    created_at, updated_at, expires_at, refund_requested_at, captured_amount_cents, \
    refund_requested_cents, refunded_cents, gateway_capture_ref";

#[async_trait]
impl PaymentIntentRepository for PgPaymentIntentRepository {
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!("SELECT {INTENT_COLS} FROM payments.payment_intents WHERE id = $1");
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn find_by_gateway_payment_ref(&self, gateway_payment_ref: &str) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!("SELECT {INTENT_COLS} FROM payments.payment_intents WHERE gateway_payment_ref = $1");
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(gateway_payment_ref)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn find_by_gateway_order_ref(&self, gateway_order_ref: &str) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!("SELECT {INTENT_COLS} FROM payments.payment_intents WHERE gateway_order_ref = $1");
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(gateway_order_ref)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn save(&self, intent: &PaymentIntent) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO payments.payment_intents (
                id, tenant_id, purpose, reference_type, reference_id,
                amount_cents, currency, status, gateway, gateway_order_ref, gateway_payment_ref,
                created_at, updated_at, expires_at, refund_requested_at, captured_amount_cents,
                refund_requested_cents, refunded_cents, gateway_capture_ref
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
            ON CONFLICT (id) DO UPDATE SET
                status               = EXCLUDED.status,
                gateway_order_ref    = EXCLUDED.gateway_order_ref,
                gateway_payment_ref  = EXCLUDED.gateway_payment_ref,
                updated_at           = EXCLUDED.updated_at,
                refund_requested_at  = EXCLUDED.refund_requested_at,
                captured_amount_cents = EXCLUDED.captured_amount_cents,
                refund_requested_cents = EXCLUDED.refund_requested_cents,
                refunded_cents       = EXCLUDED.refunded_cents,
                gateway_capture_ref  = EXCLUDED.gateway_capture_ref"#,
        )
        .bind(intent.id)
        .bind(intent.tenant_id)
        .bind(&intent.purpose)
        .bind(&intent.reference_type)
        .bind(intent.reference_id)
        .bind(intent.amount_cents)
        .bind(&intent.currency)
        .bind(intent.status.as_str())
        .bind(&intent.gateway)
        .bind(intent.gateway_order_ref.as_deref())
        .bind(intent.gateway_payment_ref.as_deref())
        .bind(intent.created_at)
        .bind(intent.updated_at)
        .bind(intent.expires_at)
        .bind(intent.refund_requested_at)
        .bind(intent.captured_amount_cents)
        .bind(intent.refund_requested_cents)
        .bind(intent.refunded_cents)
        .bind(intent.gateway_capture_ref.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn save_transition(&self, intent: &PaymentIntent, from: PaymentIntentStatus) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = $3, gateway_payment_ref = $4, updated_at = $5, \
                 refund_requested_at = $6, refund_requested_cents = $7 \
             WHERE id = $1 AND status = $2",
        )
        .bind(intent.id)
        .bind(from.as_str())
        .bind(intent.status.as_str())
        .bind(intent.gateway_payment_ref.as_deref())
        .bind(intent.updated_at)
        .bind(intent.refund_requested_at)
        .bind(intent.refund_requested_cents)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_expired(&self, before: DateTime<Utc>) -> anyhow::Result<Vec<PaymentIntent>> {
        let query = format!(
            "SELECT {INTENT_COLS} FROM payments.payment_intents \
             WHERE status IN ('created','pending') AND expires_at < $1"
        );
        let rows = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(before)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(PaymentIntent::try_from).collect()
    }

    async fn find_captured_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!(
            "SELECT {INTENT_COLS} FROM payments.payment_intents \
             WHERE purpose = $1 AND reference_type = $2 AND reference_id = $3 AND status = 'captured'"
        );
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(purpose)
            .bind(reference_type)
            .bind(reference_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn find_open_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!(
            "SELECT {INTENT_COLS} FROM payments.payment_intents \
             WHERE purpose = $1 AND reference_type = $2 AND reference_id = $3 \
               AND status IN ('created','pending') \
             ORDER BY created_at DESC LIMIT 1"
        );
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(purpose)
            .bind(reference_type)
            .bind(reference_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn find_money_taken_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Option<PaymentIntent>> {
        let query = format!(
            "SELECT {INTENT_COLS} FROM payments.payment_intents \
             WHERE purpose = $1 AND reference_type = $2 AND reference_id = $3 \
               AND status IN ('captured','refunding','refunded') \
             ORDER BY (status = 'captured' AND refund_requested_at IS NULL) DESC, created_at DESC \
             LIMIT 1"
        );
        let row = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .bind(purpose)
            .bind(reference_type)
            .bind(reference_id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(PaymentIntent::try_from).transpose()
    }

    async fn mark_refund_requested(&self, id: Uuid, amount_cents: Option<i64>) -> anyhow::Result<()> {
        // COALESCE keeps this idempotent — a redelivered cancellation event
        // (or a duplicate call) must not push the clock forward and reset
        // how long the obligation has been outstanding.
        //
        // The amount follows the timestamp: it is written only when this call
        // is the one recording the obligation. Every SET expression reads the
        // pre-update row, so both check the same `refund_requested_at`.
        sqlx::query(
            "UPDATE payments.payment_intents \
             SET refund_requested_at = COALESCE(refund_requested_at, NOW()), \
                 refund_requested_cents = CASE WHEN refund_requested_at IS NULL \
                                               THEN $2 ELSE refund_requested_cents END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(amount_cents)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn claim_for_refund(&self, id: Uuid) -> anyhow::Result<bool> {
        // A claim expires. If the process holding it died between the claim
        // and the gateway call, or failed to revert it, the row would sit in
        // `refunding` forever -- invisible to the sweep, customer still
        // charged. The lease far exceeds any in-flight gateway call (the NI
        // client times out at 30s), so reclaiming cannot race a live call.
        // The whole race is decided by Postgres as part of this single
        // write: a concurrent claim on the same row makes the WHERE match
        // zero rows for everyone but the first UPDATE to commit, rather than
        // two callers both reading `status = 'captured'` and both proceeding.
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'refunding', updated_at = NOW() \
             WHERE id = $1 \n               AND (status = 'captured' \n                    OR (status = 'refunding' AND updated_at < NOW() - INTERVAL '15 minutes'))",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_pending_refunds(&self) -> anyhow::Result<Vec<PaymentIntent>> {
        let query = format!(
            "SELECT {INTENT_COLS} FROM payments.payment_intents \
             WHERE refund_requested_at IS NOT NULL \n               AND (status = 'captured' \n                    OR (status = 'refunding' AND updated_at < NOW() - INTERVAL '15 minutes'))"
        );
        let rows = sqlx::query_as::<_, PaymentIntentRow>(&query)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(PaymentIntent::try_from).collect()
    }

    async fn claim_for_capture(&self, id: Uuid, amount_cents: i64) -> anyhow::Result<bool> {
        // The conditional UPDATE is the concurrency guard: capture and void
        // both claim from `authorized`, so at most one UPDATE across both ever
        // matches. The claim lands in an intermediate `capturing` state (not
        // the terminal one) so a crash before the gateway answers leaves a row
        // that is visibly in-flight and reclaimable after the lease, instead of
        // one that claims money was taken. The amount is recorded now so a
        // reclaiming retry can be checked against what the first attempt asked
        // the gateway to take.
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'capturing', captured_amount_cents = $2, updated_at = NOW() \
             WHERE id = $1 \
               AND (status = 'authorized' \
                    OR (status = 'capturing' AND updated_at < NOW() - INTERVAL '5 minutes'))",
        )
        .bind(id)
        .bind(amount_cents)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn claim_for_void(&self, id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'voiding', updated_at = NOW() \
             WHERE id = $1 \
               AND (status = 'authorized' \
                    OR (status = 'voiding' AND updated_at < NOW() - INTERVAL '5 minutes'))",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn complete_capture(&self, id: Uuid, capture_ref: &str) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'captured', gateway_capture_ref = $2, updated_at = NOW() \
             WHERE id = $1 AND status = 'capturing'",
        )
        .bind(id)
        .bind(capture_ref)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn complete_void(&self, id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'voided', updated_at = NOW() \
             WHERE id = $1 AND status = 'voiding'",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn release_claim(&self, id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET status = 'authorized', captured_amount_cents = NULL, \
                 last_gateway_error = NULL, updated_at = NOW() \
             WHERE id = $1 AND status IN ('capturing', 'voiding')",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn record_claim_error(&self, id: Uuid, error: &str) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE payments.payment_intents \
             SET last_gateway_error = $2 \
             WHERE id = $1 AND status IN ('capturing', 'voiding')",
        )
        .bind(id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod db_tests {
    //! Needs Postgres with the payments migrations applied. Skipped locally when
    //! DATABASE_URL is unset; fatal in CI.
    use super::*;

    async fn repo() -> Option<PgPaymentIntentRepository> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        };
        Some(PgPaymentIntentRepository::new(PgPool::connect(&url).await.expect("connect")))
    }

    async fn expired_intent(repo: &PgPaymentIntentRepository) -> PaymentIntent {
        let mut intent = PaymentIntent::new(
            Uuid::new_v4(), "shipping_fee", "shipment", Uuid::new_v4(), 5_000, "AED",
            "network_international", chrono::Duration::minutes(30),
        )
        .with_gateway_order_ref(Uuid::new_v4().to_string());
        intent.expire().expect("pending");
        repo.save(&intent).await.expect("save");
        intent
    }

    #[tokio::test]
    async fn a_transition_is_written_only_from_the_status_it_read() {
        let Some(repo) = repo().await else { return };
        let stored = expired_intent(&repo).await;
        let mut late = stored.clone();
        late.capture_after_close(format!("pay-{}", stored.id)).expect("closed");

        let stale = repo.save_transition(&late, PaymentIntentStatus::Pending).await.expect("query");
        assert!(!stale);
        let row = repo.find_by_id(stored.id).await.expect("find").expect("row");
        assert_eq!(row.status, PaymentIntentStatus::Expired);
        assert_eq!(row.gateway_payment_ref, None);

        let (a, b) = tokio::join!(
            repo.save_transition(&late, PaymentIntentStatus::Expired),
            repo.save_transition(&late, PaymentIntentStatus::Expired),
        );
        assert!(a.expect("query") != b.expect("query"), "exactly one of two writers wins");
    }

    #[tokio::test]
    async fn an_order_is_found_open_until_money_is_taken_on_it() {
        let Some(repo) = repo().await else { return };
        let intent = PaymentIntent::new(
            Uuid::new_v4(), "shipping_fee", "shipment", Uuid::new_v4(), 5_000, "AED",
            "network_international", chrono::Duration::minutes(30),
        )
        .with_gateway_order_ref(Uuid::new_v4().to_string());
        repo.save(&intent).await.expect("save");
        let order = intent.reference_id;

        let open = repo.find_open_by_reference("shipping_fee", "shipment", order).await.expect("query");
        assert_eq!(open.map(|i| i.id), Some(intent.id));
        let taken = repo.find_money_taken_by_reference("shipping_fee", "shipment", order).await.expect("query");
        assert!(taken.is_none());

        let mut paid = intent.clone();
        paid.capture(format!("pay-{}", intent.id)).expect("open");
        repo.save(&paid).await.expect("save");
        let open = repo.find_open_by_reference("shipping_fee", "shipment", order).await.expect("query");
        assert!(open.is_none());
        let taken = repo.find_money_taken_by_reference("shipping_fee", "shipment", order).await.expect("query");
        assert_eq!(taken.map(|i| i.id), Some(intent.id));
    }

    #[tokio::test]
    async fn a_late_capture_is_picked_up_by_the_pending_refund_sweep() {
        let Some(repo) = repo().await else { return };
        let mut intent = expired_intent(&repo).await;
        intent.capture_after_close(format!("pay-{}", intent.id)).expect("closed");
        assert!(repo.save_transition(&intent, PaymentIntentStatus::Expired).await.expect("write"));

        let pending = repo.list_pending_refunds().await.expect("list");
        let found = pending.iter().find(|p| p.id == intent.id).expect("owed back");
        assert_eq!(found.gateway_payment_ref, intent.gateway_payment_ref);
        assert!(repo.claim_for_refund(intent.id).await.expect("claim"));
    }
}
