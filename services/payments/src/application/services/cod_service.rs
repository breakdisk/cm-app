//! CodService — records cash-on-delivery collections at POD time.
//!
//! **What this service does:** creates a `CodCollection` row in
//! `collected` status and emits `cod.collected`. That's it.
//!
//! **What this service does NOT do:** credit the merchant wallet.
//! A packing delivery is the exception: that cash is the platform's own, so only
//! the driver's ledger is debited, with no collection row and no event.
//!
//! Wallet credit happens in `CodRemittanceService::confirm_batch` once the
//! physical cash has been handed to finance. Collection and remittance are
//! intentionally decoupled — a driver carrying cash is not yet the platform's
//! cash, and platform cashflow must reflect that.

use std::sync::Arc;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Currency, MerchantId, Money, TenantId};
use logisticos_events::{producer::KafkaProducer, topics, envelope::Event};

use crate::{
    application::commands::ReconcileCodCommand,
    domain::{
        entities::CodCollection,
        events::CodReconciled,
        repositories::{CodBalanceSummary, CodRepository, ShipmentBillingDto, ShipmentBillingSource},
    },
};

pub struct CodService {
    cod_repo:          Arc<dyn CodRepository>,
    shipment_source:   Arc<dyn ShipmentBillingSource>,
    kafka:             Arc<KafkaProducer>,
}

impl CodService {
    pub fn new(
        cod_repo:        Arc<dyn CodRepository>,
        shipment_source: Arc<dyn ShipmentBillingSource>,
        kafka:           Arc<KafkaProducer>,
    ) -> Self {
        Self { cod_repo, shipment_source, kafka }
    }

    /// Called by the POD consumer (or the internal wallet/reconcile route)
    /// when a driver reports COD collection on a delivered shipment.
    ///
    /// Records the collection; does NOT credit the merchant wallet.
    /// `true`: it was a packing delivery, whose receipt the caller issues.
    pub async fn reconcile_cod(
        &self,
        tenant_id: &TenantId,
        cmd: ReconcileCodCommand,
    ) -> AppResult<bool> {
        if cmd.amount_cents <= 0 {
            return Err(AppError::BusinessRule("COD amount must be positive".into()));
        }

        // Idempotency: one COD record per shipment. A record whose event never
        // reached the broker is announced by the next delivery.
        if let Some(saved) = self.cod_repo.find_by_shipment(cmd.shipment_id).await
            .map_err(AppError::Internal)?
        {
            if saved.tenant_id != *tenant_id {
                return Err(AppError::BusinessRule(
                    "Shipment has a COD record under another tenant".into(),
                ));
            }
            if self.cod_repo.is_announced(saved.id).await.map_err(AppError::Internal)? {
                tracing::warn!(
                    shipment_id = %cmd.shipment_id,
                    "COD already recorded for shipment — skipping",
                );
                return Ok(false);
            }
            let awb = self.shipment(cmd.shipment_id).await?.awb;
            self.announce(&saved, awb, &cmd).await?;
            return Ok(false);
        }

        // Resolve merchant owner of the shipment from order-intake.
        let shipment = self.shipment(cmd.shipment_id).await?;
        if shipment.service_code.as_deref() == Some("packing_delivery") {
            // Only the driver's proof says who took this cash and how much.
            if cmd.manual {
                return Err(AppError::BusinessRule(
                    "The cash of this shipment is recorded by its proof of delivery".into(),
                ));
            }
            if let Some(fee) = shipment.fee_cents.filter(|fee| *fee != cmd.amount_cents) {
                // pod refuses this, so the driver's report is what was taken.
                tracing::error!(shipment_id = %cmd.shipment_id, pod_id = %cmd.pod_id, fee_cents = fee,
                    collected_cents = cmd.amount_cents,
                    "packing cash differs from the booked fee — recording what was collected");
            }
            self.cod_repo
                .debit_cash(tenant_id, cmd.driver_id, cmd.amount_cents, cmd.shipment_id, cmd.pod_id)
                .await
                .map_err(AppError::Internal)?;
            return Ok(true);
        }
        let cod = CodCollection::new(
            tenant_id.clone(),
            MerchantId::from_uuid(shipment.merchant_id),
            cmd.shipment_id,
            cmd.driver_id,
            cmd.pod_id,
            Money::new(cmd.amount_cents, Currency::PHP),
        );

        if !self.cod_repo.record_collected(&cod).await.map_err(AppError::Internal)? {
            return Ok(false); // another delivery of this event recorded it
        }
        self.announce(&cod, shipment.awb, &cmd).await?;
        Ok(false)
    }

    /// ShipmentBillingSource is our existing port; reusing it avoids a second
    /// round-trip or a new per-merchant lookup API.
    async fn shipment(&self, shipment_id: uuid::Uuid) -> AppResult<ShipmentBillingDto> {
        self.shipment_source.fetch(shipment_id).await.map_err(AppError::Internal)
    }

    /// cod.collected — the driver has the cash, batch/remit happens later.
    /// The money comes from the saved row; `cmd` only supplies the contact.
    async fn announce(
        &self,
        cod: &CodCollection,
        awb: String,
        cmd: &ReconcileCodCommand,
    ) -> AppResult<()> {
        // The row id, so a repeat is the same event to consumers.
        let event = Event::with_id(
            cod.id,
            "payments",
            "cod.collected",
            cod.tenant_id.inner(),
            CodReconciled {
                cod_id:                cod.id,
                shipment_id:           cod.shipment_id,
                tenant_id:             cod.tenant_id.inner(),
                amount_cents:          cod.amount.amount,
                merchant_credit_cents: cod.merchant_credit().amount,
                platform_fee_cents:    cod.platform_fee().amount,
                tracking_number:       awb,
                // Customer contact — forwarded from SubmitPodCommand via PodCaptured.
                // Enables engagement's "cod_receipt" WhatsApp to reach the customer
                // without a cross-service lookup at notification time.
                customer_phone:        cmd.customer_phone.clone(),
                customer_name:         cmd.customer_name.clone(),
            },
        );
        self.kafka.publish_event(topics::COD_COLLECTED, &event)
            .await.map_err(AppError::Internal)?;
        self.cod_repo.mark_announced(cod.id).await.map_err(AppError::Internal)?;

        tracing::info!(
            cod_id      = %cod.id,
            shipment_id = %cod.shipment_id,
            merchant_id = %cod.merchant_id,
            amount      = cod.amount.amount,
            "COD collection recorded (pending remittance)",
        );
        Ok(())
    }

    /// Aggregate COD balance for a merchant — called by the AI agent via the internal API.
    pub async fn cod_balance(
        &self,
        tenant_id:   &TenantId,
        merchant_id: uuid::Uuid,
    ) -> AppResult<CodBalanceSummary> {
        self.cod_repo
            .cod_balance_for_merchant(tenant_id, merchant_id)
            .await
            .map_err(AppError::Internal)
    }
}
