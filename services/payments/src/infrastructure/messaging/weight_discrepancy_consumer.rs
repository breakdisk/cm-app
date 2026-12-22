//! Consumes WEIGHT_DISCREPANCY_FOUND events from hub-ops.
//!
//! When a hub scale finds that actual weight > declared weight, hub-ops emits
//! this event. We look up the merchant's most recently issued ShipmentCharges
//! invoice and append a weight surcharge adjustment via InvoiceService.
//!
//! If no issued invoice exists yet (merchant is pre-billing), the adjustment
//! is deferred — it will be applied during the next billing run.
//!
//! A failed event is retried, then dead-lettered (ADR-0020). The adjustment
//! takes the event's id, so a repeat charges nothing.
//!
//! Surcharge calculation:
//!   surcharge_cents = delta_grams * WEIGHT_SURCHARGE_CENTS_PER_KG / 1000
//! Configurable via WEIGHT_SURCHARGE_CENTS_PER_KG env var (default: 5000 = PHP 50/kg).

use std::sync::Arc;
use logisticos_errors::AppError;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::WeightDiscrepancyFound,
    retry::{Permanent, RetryPolicy},
    topics,
};
use logisticos_types::{MerchantId, TenantId};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    application::commands::ApplyWeightAdjustmentCommand,
    application::services::InvoiceService,
    domain::repositories::InvoiceRepository,
};

pub struct WeightDiscrepancyConsumer {
    consumer:        KafkaConsumer,
    invoice_service: Arc<InvoiceService>,
    invoice_repo:    Arc<dyn InvoiceRepository>,
    /// PHP cents per kg of excess weight. Default 5000 = PHP 50/kg.
    surcharge_rate_cents_per_kg: i64,
}

impl WeightDiscrepancyConsumer {
    pub fn new(
        brokers:         &str,
        group_id:        &str,
        invoice_service: Arc<InvoiceService>,
        invoice_repo:    Arc<dyn InvoiceRepository>,
    ) -> anyhow::Result<Self> {
        let consumer = KafkaConsumer::new(
            brokers,
            &format!("{}-weight-discrepancy", group_id),
            &[topics::WEIGHT_DISCREPANCY_FOUND],
        )?
        .with_retry(RetryPolicy::idempotent());

        let surcharge_rate_cents_per_kg = std::env::var("WEIGHT_SURCHARGE_CENTS_PER_KG")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(5_000); // PHP 50 per kg default

        Ok(Self { consumer, invoice_service, invoice_repo, surcharge_rate_cents_per_kg })
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let consumer = &self.consumer;
        let this = &self;
        let run = consumer.run(move |_topic, json| async move {
            this.handle(&serde_json::to_vec(&json)?).await
        });

        // An event cut off here is uncommitted, and safe to run again.
        tokio::select! {
            r = run => {
                if let Err(e) = r {
                    tracing::error!("Weight-discrepancy consumer exited with error: {e}");
                }
            }
            _ = shutdown.wait_for(|stop| *stop) => {
                tracing::info!("Weight-discrepancy consumer shutting down");
            }
        }
    }

    async fn handle(&self, payload: &[u8]) -> anyhow::Result<()> {
        let event: Event<WeightDiscrepancyFound> =
            serde_json::from_slice(payload).map_err(|e| Permanent(e.into()))?;
        let d = &event.data;

        // Only process if there is actual excess weight
        if d.delta_grams <= 0 {
            tracing::debug!(
                awb = %d.master_awb,
                delta_grams = d.delta_grams,
                "Weight discrepancy not positive — skipping surcharge"
            );
            return Ok(());
        }

        // Apply 5 % tolerance band — only surcharge when overage exceeds 5 % of declared weight.
        // A minor discrepancy from hub scales (calibration drift, packaging rounding) should not
        // trigger a merchant invoice. The 5 % band matches Track B billing spec.
        if d.declared_grams > 0 {
            let overage_ratio = (d.delta_grams as f64) / (d.declared_grams as f64);
            if overage_ratio <= 0.05 {
                tracing::debug!(
                    awb            = %d.master_awb,
                    delta_grams    = d.delta_grams,
                    declared_grams = d.declared_grams,
                    "Weight overage within 5 % tolerance band — skipping surcharge"
                );
                return Ok(());
            }
        }

        let tenant_id   = TenantId::from_uuid(d.tenant_id);
        let merchant_id = MerchantId::from_uuid(d.merchant_id);

        // Surcharge = delta_grams * rate_per_kg / 1000
        let surcharge_cents = (d.delta_grams as i64)
            .saturating_mul(self.surcharge_rate_cents_per_kg)
            / 1_000;

        // Find the merchant's current issued invoice to append the surcharge to
        let invoice = self.invoice_repo
            .find_latest_issued_for_merchant(&tenant_id, &merchant_id)
            .await
            .map_err(|e| anyhow::anyhow!("DB error finding invoice: {e}"))?;

        let Some(invoice) = invoice else {
            tracing::info!(
                awb         = %d.master_awb,
                merchant_id = %d.merchant_id,
                delta_grams = d.delta_grams,
                "No issued invoice found — weight surcharge deferred to next billing run"
            );
            return Ok(());
        };

        let cmd = ApplyWeightAdjustmentCommand {
            adjustment_id:   event.id,
            invoice_id:      invoice.id.inner(),
            awb:             d.master_awb.clone(),
            declared_grams:  d.declared_grams,
            actual_grams:    d.actual_grams,
            surcharge_cents,
            applied_by:      Uuid::nil(), // system actor
        };

        match self.invoice_service.apply_weight_adjustment(&tenant_id, cmd).await {
            Ok(Some(_)) => tracing::info!(
                awb             = %d.master_awb,
                invoice_id      = %invoice.id,
                surcharge_cents = surcharge_cents,
                delta_grams     = d.delta_grams,
                "Weight surcharge applied to invoice"
            ),
            Ok(None) => tracing::warn!(
                awb        = %d.master_awb,
                invoice_id = %invoice.id,
                "Weight surcharge not added — already applied, or the invoice is gone"
            ),
            Err(AppError::Validation(msg)) => {
                // AWB format issue from hub-ops: retrying cannot help.
                return Err(Permanent(anyhow::anyhow!("invalid AWB {}: {msg}", d.master_awb)).into());
            }
            Err(e) => {
                return Err(anyhow::anyhow!("apply_weight_adjustment failed: {e}"));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::commands::{AwbChargeInput, GenerateInvoiceCommand};
    use crate::infrastructure::db::PgInvoiceRepository;
    use crate::infrastructure::messaging::test_support::*;
    use sqlx::PgPool;

    const TOPIC: &str = topics::WEIGHT_DISCREPANCY_FOUND;

    fn broker() -> Broker {
        Broker::start(&[TOPIC, topics::INVOICE_GENERATED])
    }

    fn consumer(pool: &PgPool, broker: &Broker) -> WeightDiscrepancyConsumer {
        WeightDiscrepancyConsumer::new(
            &broker.addr,
            "t",
            invoice_service(pool, &broker.addr),
            Arc::new(PgInvoiceRepository::new(pool.clone())),
        )
        .expect("consumer")
    }

    /// An issued invoice for the merchant, to carry the surcharge.
    async fn issued(pool: &PgPool, broker: &Broker, tenant: Uuid, merchant: Uuid) -> Uuid {
        let cmd = GenerateInvoiceCommand {
            merchant_id: merchant,
            merchant_email: None,
            tenant_code: "TST".into(),
            billing_period_year: 2026,
            billing_period_month: 12,
            charges: vec![AwbChargeInput {
                awb: awb(),
                charge_type: "base_freight".into(),
                description: "Freight".into(),
                quantity: 1,
                unit_price_cents: 10_000,
                discount_cents: None,
            }],
        };
        invoice_service(pool, &broker.addr)
            .generate(&TenantId::from_uuid(tenant), cmd)
            .await
            .expect("invoice")
            .id
            .inner()
    }

    fn found(tenant: Uuid, merchant: Uuid, master_awb: &str) -> Vec<u8> {
        let data = serde_json::json!({
            "piece_awb": format!("{master_awb}-001"), "master_awb": master_awb,
            "shipment_id": Uuid::new_v4(), "tenant_id": tenant, "merchant_id": merchant,
            "hub_id": Uuid::new_v4(), "declared_grams": 1000, "actual_grams": 2000,
            "delta_grams": 1000, "found_at": "2026-12-22T00:00:00Z", "found_by": Uuid::new_v4(),
        });
        serde_json::to_vec(&Event::new("hub-ops", "piece.weight_discrepancy", tenant, data)).expect("payload")
    }

    async fn surcharges(pool: &PgPool, invoice: Uuid) -> i32 {
        sqlx::query_scalar("SELECT jsonb_array_length(adjustments) FROM payments.invoices WHERE id = $1")
            .bind(invoice)
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    async fn the_same_event_applied_twice_adds_one_surcharge() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (tenant, merchant) = (Uuid::new_v4(), Uuid::new_v4());
        let invoice = issued(&pool, &broker, tenant, merchant).await;
        let consumer = consumer(&pool, &broker);
        let event = found(tenant, merchant, &awb());

        consumer.handle(&event).await.expect("first");
        consumer.handle(&event).await.expect("second");

        assert_eq!(surcharges(&pool, invoice).await, 1);
    }

    #[tokio::test]
    async fn an_event_replayed_after_a_newer_invoice_does_not_charge_that_one() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (tenant, merchant) = (Uuid::new_v4(), Uuid::new_v4());
        let first = issued(&pool, &broker, tenant, merchant).await;
        let consumer = consumer(&pool, &broker);
        let event = found(tenant, merchant, &awb());

        consumer.handle(&event).await.expect("first");
        let second = issued(&pool, &broker, tenant, merchant).await;
        consumer.handle(&event).await.expect("replay");

        assert_eq!(surcharges(&pool, first).await, 1);
        assert_eq!(surcharges(&pool, second).await, 0);
    }

    #[tokio::test]
    async fn an_unreadable_awb_is_marked_as_not_worth_retrying() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (tenant, merchant) = (Uuid::new_v4(), Uuid::new_v4());
        issued(&pool, &broker, tenant, merchant).await;
        let err = consumer(&pool, &broker)
            .handle(&found(tenant, merchant, "not-an-awb"))
            .await
            .expect_err("bad AWB");
        assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
    }

    #[tokio::test]
    async fn a_surcharge_that_fails_once_is_applied_on_retry() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (tenant, merchant) = (Uuid::new_v4(), Uuid::new_v4());
        let invoice = issued(&pool, &broker, tenant, merchant).await;
        let failure = FailOnce::on_invoice(&pool, "UPDATE", merchant).await;
        broker.publish(TOPIC, &found(tenant, merchant, &awb())).await;

        let (_stop, shutdown) = watch::channel(false);
        let run = tokio::spawn(consumer(&pool, &broker).run(shutdown));
        for _ in 0..200 {
            if surcharges(&pool, invoice).await > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        run.abort();
        failure.remove(&pool).await;
        assert_eq!(surcharges(&pool, invoice).await, 1);
    }
}
