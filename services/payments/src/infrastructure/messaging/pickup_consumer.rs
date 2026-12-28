//! Kafka consumer for `logisticos.pod.pickup.captured`.
//!
//! # What this consumer does
//!
//! On every `pickup.captured` event:
//!
//! 1. Cash reported (`cash_collected_cents > 0`, any service code): debits it to
//!    the driver's ledger. The declared value of the goods is never charged.
//! 2. That cash equals `due_cents`, the booked price of a box: issues the
//!    customer's receipt now instead of at delivery.
//! 3. A box paid by card to a partner: books the sale (`MarketplaceSaleService`).
//!
//! # Idempotency
//!
//! The ledger's `ON CONFLICT (id) DO NOTHING` on entries means replaying the same
//! Kafka event is always safe — the debit will already exist for `pop_id`, so the
//! entry insert does nothing and the balance remains correct.
//!
//! The top-level guard checks whether an entry for `pop_id` already exists before
//! calling `debit_pickup` to avoid double-incrementing `balance_cents`.

use std::sync::Arc;
use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    payloads::PickupCaptured,
    retry::{Permanent, RetryPolicy},
    topics::PICKUP_CAPTURED,
};
use logisticos_types::TenantId;

use crate::{
    application::services::{InvoiceService, MarketplaceSaleService},
    domain::repositories::DriverLedgerRepository,
};

pub struct PickupCapturedConsumer {
    inner:          KafkaConsumer,
    ledger_repo:    Arc<dyn DriverLedgerRepository>,
    invoices:       Arc<InvoiceService>,
    sales:          Arc<MarketplaceSaleService>,
}

impl PickupCapturedConsumer {
    pub fn new(
        brokers:      &str,
        group_id:     &str,
        ledger_repo:  Arc<dyn DriverLedgerRepository>,
        invoices:     Arc<InvoiceService>,
        sales:        Arc<MarketplaceSaleService>,
    ) -> anyhow::Result<Self> {
        let inner = KafkaConsumer::new(brokers, group_id, &[PICKUP_CAPTURED])
            .context("Failed to create PickupCapturedConsumer Kafka client")?
            // Safe to run again: the debit is one transaction, version-guarded,
            // and skipped when an entry for the pop_id exists; the receipt id is
            // derived and republished until marked announced; each step of a
            // card sale is written once.
            .with_retry(RetryPolicy::idempotent());
        Ok(Self { inner, ledger_repo, invoices, sales })
    }

    pub async fn run(self) {
        let ledger_repo = self.ledger_repo;
        let invoices = self.invoices;
        let sales = self.sales;

        let result = self.inner.run(move |_topic, json| {
            let repo = Arc::clone(&ledger_repo);
            let invoices = Arc::clone(&invoices);
            let sales = Arc::clone(&sales);
            async move { handle_pickup_captured(repo, invoices, sales, json).await }
        }).await;

        if let Err(e) = result {
            tracing::error!("PickupCapturedConsumer loop exited with error: {e}");
        }
    }
}

pub(crate) async fn handle_pickup_captured(
    ledger_repo: Arc<dyn DriverLedgerRepository>,
    invoices:    Arc<InvoiceService>,
    sales:       Arc<MarketplaceSaleService>,
    json:        serde_json::Value,
) -> anyhow::Result<()> {
    let payload: PickupCaptured = serde_json::from_value(
        json.get("data").cloned().unwrap_or(json.clone()),
    )
    .context("Failed to deserialise PickupCaptured payload")
    .map_err(Permanent)?;

    let paid_at = paid_at(payload.device_timestamp.as_deref(), &payload.captured_at);
    let tenant_code = Some(payload.tenant_code.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "PH1".to_owned());

    // The cash the driver reported is what the driver owes, whatever the
    // service: pod has checked it (an air box is booked as express).
    if let Some(cash) = payload.cash_collected_cents.filter(|c| *c > 0) {
        // Debit first: a receipt that fails is retried and must not cost the debit.
        debit_driver(ledger_repo, &payload, cash).await?;

        // Cash equal to the price due pays for the box: the receipt is issued
        // now, under the id delivery would use, so delivery raises no second one.
        if payload.due_cents == Some(cash) {
            invoices
                .issue_pickup_receipt(&TenantId::from_uuid(payload.tenant_id), payload.shipment_id, tenant_code.clone(), paid_at)
                .await
                .map_err(|e| anyhow::anyhow!("Payment receipt at pickup failed: {e:?}"))?;
        }
    } else {
        tracing::debug!(pop_id = %payload.pop_id, "pickup.captured — no cash reported");
    }

    let cash = payload.cash_collected_cents.unwrap_or(0).max(0);
    sales.settle(payload.tenant_id, payload.shipment_id, tenant_code, paid_at, Some(cash)).await?;
    Ok(())
}

/// The phone's clock at the scan, unless it disagrees with the server's: later
/// than receipt by over five minutes, or over 30 days before it.
fn paid_at(device: Option<&str>, captured: &str) -> chrono::DateTime<chrono::Utc> {
    let parse = |t: &str| {
        chrono::DateTime::parse_from_rfc3339(t).ok().map(|t| t.with_timezone(&chrono::Utc))
    };
    let captured = parse(captured).unwrap_or_else(chrono::Utc::now);
    device
        .and_then(parse)
        .filter(|d| {
            *d <= captured + chrono::Duration::minutes(5)
                && *d >= captured - chrono::Duration::days(30)
        })
        .unwrap_or(captured)
}

async fn debit_driver(
    ledger_repo: Arc<dyn DriverLedgerRepository>,
    payload:     &PickupCaptured,
    debit_cents: i64,
) -> anyhow::Result<()> {
    let tenant_id = TenantId::from_uuid(payload.tenant_id);

    tracing::info!(
        pop_id       = %payload.pop_id,
        shipment_id  = %payload.shipment_id,
        driver_id    = %payload.driver_id,
        debit_cents  = debit_cents,
        service_code = %payload.service_code,
        "Cash taken at pickup — debiting driver ledger"
    );

    // Find or create the driver's open ledger for this shift.
    // `shift_id` is not carried in PickupCaptured today (no shift management yet);
    // pass `None` so a single open ledger accumulates all Track A pickups.
    let mut ledger = ledger_repo
        .find_or_create_for_shift(&tenant_id, payload.driver_id, None)
        .await
        .context("Failed to find/create driver ledger")?;

    // Idempotency guard — check whether this pop_id already has an entry.
    let already_debited = ledger.entries.iter().any(|e| {
        e.reference.as_deref() == Some(&payload.pop_id.to_string())
            && matches!(e.kind, crate::domain::entities::EntryKind::PickupDebit)
    });

    if already_debited {
        tracing::info!(
            pop_id = %payload.pop_id,
            "Pickup debit already recorded for this pop_id — idempotent skip"
        );
        return Ok(());
    }

    ledger.debit_pickup(debit_cents, payload.shipment_id, payload.pop_id);

    // Retry once on optimistic-lock conflict — a concurrent event on the same
    // driver may have raced the version. One reload-and-retry is sufficient.
    match ledger_repo.save(&ledger).await {
        Ok(()) => {
            tracing::info!(
                pop_id      = %payload.pop_id,
                driver_id   = %payload.driver_id,
                ledger_id   = %ledger.id,
                balance     = ledger.balance_cents,
                "Driver ledger debited for pickup"
            );
        }
        Err(e) if e.to_string().contains("Optimistic lock conflict") => {
            tracing::warn!(
                pop_id    = %payload.pop_id,
                ledger_id = %ledger.id,
                "Optimistic lock conflict — reloading ledger and retrying"
            );
            // Reload, re-apply, re-save.
            let mut fresh = ledger_repo
                .find_or_create_for_shift(&tenant_id, payload.driver_id, None)
                .await
                .context("Failed to reload driver ledger on retry")?;

            // Only debit if still not present after reload.
            let still_absent = !fresh.entries.iter().any(|e| {
                e.reference.as_deref() == Some(&payload.pop_id.to_string())
                    && matches!(e.kind, crate::domain::entities::EntryKind::PickupDebit)
            });
            if still_absent {
                fresh.debit_pickup(debit_cents, payload.shipment_id, payload.pop_id);
                ledger_repo.save(&fresh).await
                    .context("Failed to save driver ledger after optimistic lock retry")?;
            }
        }
        Err(e) => return Err(e.context("Failed to save driver ledger")),
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    //! Against a real ledger table. Needs Postgres with the payments migrations
    //! applied. Skipped locally when DATABASE_URL is unset; fatal in CI.
    use super::*;
    use crate::infrastructure::db::PgDriverLedgerRepository;
    use uuid::Uuid;

    async fn repo() -> Option<Arc<PgDriverLedgerRepository>> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
        Some(Arc::new(PgDriverLedgerRepository::new(pool)))
    }

    fn event(tenant: Uuid, driver: Uuid, service_code: &str, cash: Option<i64>) -> serde_json::Value {
        let mut data = serde_json::json!({
            "pop_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(), "task_id": Uuid::new_v4(),
            "tenant_id": tenant, "driver_id": driver,
            "geofence_verified": true, "barcode_scanned": true,
            "service_code": service_code, "declared_value_cents": 9_000_000,
            "captured_at": "2026-01-01T00:00:00Z",
        });
        if let Some(c) = cash {
            data["cash_collected_cents"] = c.into();
        }
        serde_json::json!({ "data": data })
    }

    /// `(balance, debit amounts)` after handling each event in turn.
    async fn handle(repo: &Arc<PgDriverLedgerRepository>, tenant: Uuid, driver: Uuid,
                    events: &[serde_json::Value]) -> (i64, Vec<i64>) {
        let pool = crate::infrastructure::messaging::test_support::pool().await.expect("pool");
        // No event here names an amount due, so no receipt is asked for.
        let invoices = crate::infrastructure::messaging::test_support::invoice_service(&pool, "127.0.0.1:1");
        let sales = crate::infrastructure::messaging::test_support::no_card_sales(&pool, invoices.clone());
        for e in events {
            handle_pickup_captured(repo.clone(), invoices.clone(), sales.clone(), e.clone()).await.expect("handled");
        }
        match repo
            .find_active_for_driver(&TenantId::from_uuid(tenant), driver)
            .await
            .expect("read")
        {
            Some(l) => (l.balance_cents, l.entries.iter().map(|e| e.amount_cents).collect()),
            None => (0, Vec::new()),
        }
    }

    #[tokio::test]
    async fn without_reported_cash_nothing_is_debited_whatever_the_declared_value() {
        let Some(repo) = repo().await else { return };
        let (t, d) = (Uuid::new_v4(), Uuid::new_v4());
        let events = [event(t, d, "balikbayan", None), event(t, d, "balikbayan", Some(0))];
        assert_eq!(handle(&repo, t, d, &events).await, (0, vec![]));
    }

    #[tokio::test]
    async fn the_cash_collected_is_debited_and_a_replay_debits_once() {
        let Some(repo) = repo().await else { return };
        let (t, d) = (Uuid::new_v4(), Uuid::new_v4());
        let e = event(t, d, "balikbayan", Some(250_000));
        assert_eq!(handle(&repo, t, d, &[e.clone(), e]).await, (250_000, vec![250_000]));
    }

    #[tokio::test]
    async fn cash_reported_on_any_service_is_debited() {
        let Some(repo) = repo().await else { return };
        // An air box is booked as express.
        for service in ["express", "standard"] {
            let (t, d) = (Uuid::new_v4(), Uuid::new_v4());
            let e = event(t, d, service, Some(250_000));
            assert_eq!(handle(&repo, t, d, &[e.clone(), e]).await, (250_000, vec![250_000]), "{service}");
        }
    }
}
