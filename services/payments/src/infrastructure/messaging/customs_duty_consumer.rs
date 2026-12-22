//! Consumes `hub.container.customs_cleared` from hub-ops.
//!
//! When a container clears customs with duties owed, hub-ops attaches a
//! per-shipment `details` list (the "enrich from request" data) carrying the
//! payer merchant and the duty amount for each shipment. For every billable
//! detail we generate a customs-duty invoice for the merchant via
//! `InvoiceService::generate` (charge type `customs_duty`).
//!
//! Details with no merchant or a non-positive duty are skipped — duties are only
//! billed when both a payer and a positive amount are present.
//!
//! A failed event is retried, then dead-lettered (ADR-0020). The invoice id is
//! derived from the container and shipment, so a repeat bills nothing twice.

use std::sync::Arc;

use logisticos_errors::AppError;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{ContainerCustomsCleared, ShipmentMilestoneDetail},
    retry::{Permanent, RetryPolicy},
    topics,
};
use logisticos_types::{InvoiceId, TenantId};
use tokio::sync::watch;
use uuid::Uuid;

use crate::application::commands::{AwbChargeInput, GenerateInvoiceCommand};
use crate::application::services::InvoiceService;

/// A detail is billable for duties only when a payer merchant and a positive
/// duty amount are both present.
fn is_billable(detail: &ShipmentMilestoneDetail) -> bool {
    detail.merchant_id.is_some() && detail.duty_cents > 0
}

/// The same duty on the same clearance always gets the same invoice id.
fn duty_invoice_id(tenant: Uuid, container: Uuid, shipment: Uuid, awb: &str) -> InvoiceId {
    let name = format!("customs_duty:{tenant}:{container}:{shipment}:{awb}");
    InvoiceId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes()))
}

pub struct CustomsDutyConsumer {
    consumer:        KafkaConsumer,
    invoice_service: Arc<InvoiceService>,
}

impl CustomsDutyConsumer {
    pub fn new(
        brokers:         &str,
        group_id:        &str,
        invoice_service: Arc<InvoiceService>,
    ) -> anyhow::Result<Self> {
        let consumer = KafkaConsumer::new(
            brokers,
            &format!("{}-customs-duty", group_id),
            &[topics::CONTAINER_CUSTOMS_CLEARED],
        )?
        .with_retry(RetryPolicy::idempotent());
        Ok(Self { consumer, invoice_service })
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
                    tracing::error!("Customs-duty consumer exited with error: {e}");
                }
            }
            _ = shutdown.wait_for(|stop| *stop) => {
                tracing::info!("Customs-duty consumer shutting down");
            }
        }
    }

    async fn handle(&self, payload: &[u8]) -> anyhow::Result<()> {
        use chrono::Datelike;

        let event: Event<ContainerCustomsCleared> =
            serde_json::from_slice(payload).map_err(|e| Permanent(e.into()))?;
        let d = event.data;

        if d.tenant_code.is_empty() && d.details.iter().any(is_billable) {
            return Err(Permanent(anyhow::anyhow!(
                "container {} owes duties but has no tenant_code to number the invoice", d.container_id
            ))
            .into());
        }

        let tenant_id = TenantId::from_uuid(d.tenant_id);
        let now       = chrono::Utc::now();
        let mut billed = 0usize;
        // One shipment's failure must not stop the others being billed.
        let (mut transient, mut rejected) = (Vec::new(), Vec::new());

        for detail in d.details.iter().filter(|x| is_billable(x)) {
            // is_billable guarantees merchant_id is Some; skip defensively otherwise.
            let Some(merchant_id) = detail.merchant_id else { continue };
            let awb = if detail.master_awb.is_empty() {
                detail.tracking_number.clone()
            } else {
                detail.master_awb.clone()
            };

            let invoice_id = duty_invoice_id(d.tenant_id, d.container_id, detail.shipment_id, &awb);
            let cmd = GenerateInvoiceCommand {
                merchant_id,
                merchant_email:       if detail.merchant_email.is_empty() { None } else { Some(detail.merchant_email.clone()) },
                tenant_code:          d.tenant_code.clone(),
                billing_period_year:  now.year(),
                billing_period_month: now.month(),
                charges: vec![AwbChargeInput {
                    awb,
                    charge_type:      "customs_duty".to_string(),
                    description:      "Customs duties".to_string(),
                    quantity:         1,
                    unit_price_cents: detail.duty_cents,
                    discount_cents:   None,
                }],
            };

            match self.invoice_service.generate_once(&tenant_id, invoice_id, cmd).await {
                Ok(None) => {}
                Ok(Some(invoice)) => {
                    billed += 1;
                    tracing::info!(
                        shipment_id    = %detail.shipment_id,
                        merchant_id    = %merchant_id,
                        duty_cents     = detail.duty_cents,
                        invoice_number = %invoice.invoice_number,
                        "Customs duties invoice generated"
                    );
                }
                Err(e @ (AppError::Validation(_) | AppError::BusinessRule(_))) => {
                    rejected.push(format!("shipment {}: {e}", detail.shipment_id));
                }
                Err(e) => transient.push(format!("shipment {}: {e}", detail.shipment_id)),
            }
        }

        tracing::info!(
            container_id = %d.container_id,
            payers       = d.details.len(),
            billed,
            "Customs-cleared duties processed"
        );
        if !transient.is_empty() {
            transient.append(&mut rejected);
            anyhow::bail!("customs duties not billed: {}", transient.join("; "));
        }
        if !rejected.is_empty() {
            return Err(Permanent(anyhow::anyhow!("customs duties refused: {}", rejected.join("; "))).into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn detail(merchant: Option<Uuid>, duty: i64) -> ShipmentMilestoneDetail {
        ShipmentMilestoneDetail {
            shipment_id: Uuid::new_v4(),
            merchant_id: merchant,
            duty_cents: duty,
            ..Default::default()
        }
    }

    #[test]
    fn billable_requires_merchant_and_positive_duty() {
        assert!(is_billable(&detail(Some(Uuid::new_v4()), 15_000)));
    }

    #[test]
    fn not_billable_without_merchant() {
        assert!(!is_billable(&detail(None, 15_000)));
    }

    #[test]
    fn not_billable_with_zero_duty() {
        assert!(!is_billable(&detail(Some(Uuid::new_v4()), 0)));
    }

    use crate::infrastructure::messaging::test_support::*;
    use sqlx::PgPool;

    const TOPIC: &str = topics::CONTAINER_CUSTOMS_CLEARED;

    fn broker() -> Broker {
        Broker::start(&[TOPIC, topics::INVOICE_GENERATED])
    }

    fn consumer(pool: &PgPool, broker: &Broker) -> CustomsDutyConsumer {
        CustomsDutyConsumer::new(&broker.addr, "t", invoice_service(pool, &broker.addr)).expect("consumer")
    }

    fn cleared(tenant_code: &str, payers: &[(Uuid, String)]) -> Vec<u8> {
        let tenant = Uuid::new_v4();
        let details: Vec<_> = payers
            .iter()
            .map(|(merchant, awb)| serde_json::json!({
                "shipment_id": Uuid::new_v4(), "master_awb": awb,
                "merchant_id": merchant, "duty_cents": 15_000,
            }))
            .collect();
        let data = serde_json::json!({
            "container_id": Uuid::new_v4(), "tenant_id": tenant, "master_awbs": [],
            "cleared_by": Uuid::new_v4(), "tenant_code": tenant_code, "details": details,
            "cleared_at": "2026-12-22T00:00:00Z",
        });
        serde_json::to_vec(&Event::new("hub-ops", "hub.container.customs_cleared", tenant, data)).expect("payload")
    }

    async fn invoices(pool: &PgPool, merchant: Uuid) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM payments.invoices WHERE merchant_id = $1")
            .bind(merchant)
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    async fn the_same_event_applied_twice_bills_once() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let merchant = Uuid::new_v4();
        let consumer = consumer(&pool, &broker);
        let event = cleared("TST", &[(merchant, awb())]);

        consumer.handle(&event).await.expect("first");
        consumer.handle(&event).await.expect("second");

        assert_eq!(invoices(&pool, merchant).await, 1);
    }

    #[tokio::test]
    async fn an_unbillable_shipment_is_reported_after_the_others_are_billed() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (bad, good) = (Uuid::new_v4(), Uuid::new_v4());
        let err = consumer(&pool, &broker)
            .handle(&cleared("TST", &[(bad, "not-an-awb".into()), (good, awb())]))
            .await
            .expect_err("the bad AWB must be on record");
        assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
        assert_eq!((invoices(&pool, bad).await, invoices(&pool, good).await), (0, 1));
    }

    #[tokio::test]
    async fn duties_that_cannot_be_numbered_are_not_dropped() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let err = consumer(&pool, &broker)
            .handle(&cleared("", &[(Uuid::new_v4(), awb())]))
            .await
            .expect_err("no tenant code");
        assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
    }

    #[tokio::test]
    async fn an_invoice_that_fails_once_is_raised_on_retry() {
        let Some(pool) = pool().await else { return };
        let broker = broker();
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        // The second payer fails, so the retry also passes over the first again.
        let failure = FailOnce::on_invoice(&pool, "INSERT", second).await;
        broker.publish(TOPIC, &cleared("TST", &[(first, awb()), (second, awb())])).await;

        let (_stop, shutdown) = watch::channel(false);
        let run = tokio::spawn(consumer(&pool, &broker).run(shutdown));
        for _ in 0..200 {
            if invoices(&pool, second).await > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        run.abort();
        failure.remove(&pool).await;
        assert_eq!((invoices(&pool, first).await, invoices(&pool, second).await), (1, 1));
    }
}
