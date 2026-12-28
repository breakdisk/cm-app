//! Kafka consumer for `logisticos.pod.captured`.
//!
//! A packing delivery's cash goes on the driver only, and its receipt follows
//! the booking. Otherwise, on each event:
//!  1. If COD was collected (`cod_amount_cents > 0`), calls `CodService::reconcile_cod`.
//!  2. If the shipment was booked by a customer (`booked_by_customer == true`),
//!     calls `InvoiceService::issue_payment_receipt` to issue and capture a
//!     per-shipment payment receipt (Draft → Issued → Paid in one step).
//!
//! With no COD, an order paid by card to a partner is booked first
//! (`MarketplaceSaleService`), which issues the receipt itself.

use std::sync::Arc;
use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    payloads::PodCaptured,
    retry::RetryPolicy,
    topics::POD_CAPTURED,
};
use logisticos_types::TenantId;

use crate::application::{
    commands::{IssuePaymentReceiptCommand, ReconcileCodCommand},
    services::{CodService, InvoiceService, MarketplaceSaleService},
};

pub struct PodConsumer {
    inner:           KafkaConsumer,
    cod_service:     Arc<CodService>,
    invoice_service: Arc<InvoiceService>,
    sales:           Arc<MarketplaceSaleService>,
}

impl PodConsumer {
    pub fn new(
        brokers:         &str,
        group_id:        &str,
        cod_service:     Arc<CodService>,
        invoice_service: Arc<InvoiceService>,
        sales:           Arc<MarketplaceSaleService>,
    ) -> anyhow::Result<Self> {
        // Safe to retry (ADR-0020): the COD row and its debit are written once,
        // the receipt id is derived, and both events are republished until
        // marked announced; each step of a card sale is written once.
        let inner = KafkaConsumer::new(brokers, group_id, &[POD_CAPTURED])
            .context("Failed to create PodConsumer Kafka client")?
            .with_retry(RetryPolicy::idempotent());
        Ok(Self { inner, cod_service, invoice_service, sales })
    }

    pub async fn run(self) {
        let cod_service     = self.cod_service;
        let invoice_service = self.invoice_service;
        let sales           = self.sales;

        let result = self.inner.run(move |_topic, json| {
            let cod = Arc::clone(&cod_service);
            let inv = Arc::clone(&invoice_service);
            let sales = Arc::clone(&sales);
            async move { handle_pod_captured(cod, inv, sales, json).await }
        }).await;

        if let Err(e) = result {
            tracing::error!("PodConsumer loop exited with error: {e}");
        }
    }
}

pub(crate) async fn handle_pod_captured(
    cod_service:     Arc<CodService>,
    invoice_service: Arc<InvoiceService>,
    sales:           Arc<MarketplaceSaleService>,
    json:            serde_json::Value,
) -> anyhow::Result<()> {
    // Deserialise from envelope: payload lives under "data" key.
    let payload: PodCaptured = serde_json::from_value(
        json.get("data").cloned().unwrap_or(json.clone()),
    )
    .context("Failed to deserialise PodCaptured payload")?;

    let tenant_id_raw = json.get("tenant_id").and_then(|v| v.as_str())
        .or_else(|| {
            json.get("data")
                .and_then(|d| d.get("tenant_id"))
                .and_then(|v| v.as_str())
        });

    // ── COD reconciliation ────────────────────────────────────────────────────
    if payload.cod_amount_cents > 0 {
        let tenant_id = parse_tenant_id(tenant_id_raw, payload.pod_id)?;
        tracing::info!(
            pod_id      = %payload.pod_id,
            shipment_id = %payload.shipment_id,
            cod_cents   = payload.cod_amount_cents,
            "Reconciling COD from pod.captured"
        );
        let packing = cod_service
            .reconcile_cod(
                &tenant_id,
                ReconcileCodCommand {
                    shipment_id:    payload.shipment_id,
                    pod_id:         payload.pod_id,
                    driver_id:      payload.driver_id,
                    amount_cents:   payload.cod_amount_cents,
                    // Denormalized from the driver's task screen — enables engagement's
                    // "cod_receipt" WhatsApp without a cross-service customer lookup.
                    customer_phone: payload.customer_phone.clone(),
                    customer_name:  payload.customer_name.clone(),
                    manual:         false,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("COD reconciliation failed: {e:?}"))?;

        // Who booked and pays is the booking's answer, not the driver's phone's.
        if packing {
            let paid_at = chrono::DateTime::parse_from_rfc3339(&payload.captured_at)
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or_else(|_| chrono::Utc::now());
            let tenant_code = Some(payload.tenant_code.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "PH1".to_owned());
            invoice_service
                .issue_pickup_receipt(&tenant_id, payload.shipment_id, tenant_code, paid_at)
                .await
                .map_err(|e| anyhow::anyhow!("Payment receipt for packing failed: {e:?}"))?;
            return Ok(());
        }
    } else {
        tracing::debug!(pod_id = %payload.pod_id, "POD captured — no COD");
        // A card order always names its tenant; a settled sale has its receipt.
        if let Some(Ok(tenant)) = tenant_id_raw.map(str::parse::<uuid::Uuid>) {
            let delivered_at = chrono::DateTime::parse_from_rfc3339(&payload.captured_at)
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or_else(|_| chrono::Utc::now());
            let tenant_code = Some(payload.tenant_code.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "PH1".to_owned());
            // A box's cash was taken at pickup, so this event cannot say it.
            if sales.settle(tenant, payload.shipment_id, tenant_code, delivered_at, None).await? {
                return Ok(());
            }
        }
    }

    // ── Payment receipt for customer-booked shipments ─────────────────────────
    if payload.booked_by_customer {
        let tenant_id = parse_tenant_id(tenant_id_raw, payload.pod_id)?;

        let customer_id = payload.customer_id
            .context("pod.captured missing customer_id for customer-booked shipment")?;

        let delivered_on = chrono::DateTime::parse_from_rfc3339(&payload.captured_at)
            .map(|dt| dt.date_naive())
            .unwrap_or_else(|_| chrono::Utc::now().date_naive());

        let tenant_code = if payload.tenant_code.is_empty() {
            "PH1".to_owned()
        } else {
            payload.tenant_code.clone()
        };

        tracing::info!(
            pod_id      = %payload.pod_id,
            shipment_id = %payload.shipment_id,
            customer_id = %customer_id,
            "Issuing payment receipt for customer-booked delivery"
        );

        invoice_service
            .issue_payment_receipt(
                &tenant_id,
                IssuePaymentReceiptCommand {
                    shipment_id:    payload.shipment_id,
                    tenant_code,
                    customer_id,
                    customer_email: payload.customer_email.clone(),
                    delivered_on,
                    // recipient_name = confirmed name on POD signature / customer_name
                    // from canonical PodCaptured (alias of local "recipient_name" field).
                    customer_name:  payload.customer_name.clone(),
                    customer_phone: payload.customer_phone.clone(),
                    paid_at: None,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("Payment receipt issuance failed: {e:?}"))?;
    }

    Ok(())
}

fn parse_tenant_id(raw: Option<&str>, pod_id: uuid::Uuid) -> anyhow::Result<TenantId> {
    match raw {
        Some(id) => id.parse::<uuid::Uuid>()
            .context("Invalid tenant_id UUID in pod.captured")
            .map(TenantId::from_uuid),
        None => {
            tracing::warn!(pod_id = %pod_id, "pod.captured missing tenant_id");
            anyhow::bail!("pod.captured missing tenant_id")
        }
    }
}
