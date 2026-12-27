use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_types::{CustomerId, InvoiceId, MerchantId, TenantId};
use uuid::Uuid;
use crate::domain::entities::{Invoice, InvoiceAdjustment, CodCollection, CodRemittanceBatch, Wallet, WalletTransaction, DriverLedger, PaymentIntent, PaymentIntentStatus};
use crate::domain::entities::{BillingInterval, Subscription, SubscriptionPlan};

pub mod payment_gateway;
pub use payment_gateway::{PaymentGateway, CreateSessionRequest, GatewaySession, WebhookEvent, PaymentAction};

#[async_trait]
pub trait InvoiceRepository: Send + Sync {
    async fn find_by_id(&self, id: &InvoiceId) -> anyhow::Result<Option<Invoice>>;
    async fn list_by_merchant(&self, merchant_id: &MerchantId) -> anyhow::Result<Vec<Invoice>>;
    /// Lists PaymentReceipt invoices for a B2C customer (customer app inbox).
    async fn list_by_customer(&self, tenant_id: &TenantId, customer_id: &CustomerId) -> anyhow::Result<Vec<Invoice>>;
    /// Lists all invoices for a tenant — admin/ops oversight across every merchant.
    /// Excludes PaymentReceipt (customer-facing) invoices so the admin console
    /// only shows B2B billing state.
    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<Invoice>>;
    async fn save(&self, invoice: &Invoice) -> anyhow::Result<()>;
    /// Returns the most recently issued (status = 'issued' or 'overdue') ShipmentCharges invoice
    /// for a merchant. Used by the weight-discrepancy consumer to find which invoice
    /// to append the surcharge adjustment to.
    async fn find_latest_issued_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: &MerchantId,
    ) -> anyhow::Result<Option<Invoice>>;

    /// Returns all invoices that:
    ///   - Have their `shipment_id` in the provided list, AND
    ///   - Are in `draft`, `issued` or `overdue` status (i.e., not yet paid/voided).
    ///
    /// Used by the billing clearance gate at container departure to identify
    /// per-shipment invoices that are still outstanding.
    async fn find_unpaid_by_shipments(
        &self,
        shipment_ids: &[Uuid],
    ) -> anyhow::Result<Vec<(Uuid, Uuid)>>;  // (shipment_id, invoice_id)

    /// Appends one adjustment to an open invoice, unless an adjustment with the
    /// same id is already on any of the tenant's invoices.
    async fn append_adjustment(
        &self,
        tenant_id:  &TenantId,
        adjustment: &InvoiceAdjustment,
    ) -> anyhow::Result<AdjustmentWrite>;

    /// Inserts the invoice; `false` if one with this id already exists, which
    /// is left as it is.
    async fn insert_if_absent(&self, invoice: &Invoice) -> anyhow::Result<bool>;
    /// Whether `invoice.generated` has gone out for this invoice.
    async fn is_announced(&self, id: &InvoiceId) -> anyhow::Result<bool>;
    async fn mark_announced(&self, id: &InvoiceId) -> anyhow::Result<()>;
}

/// What became of [`InvoiceRepository::append_adjustment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdjustmentWrite {
    Applied,
    Duplicate,
    /// The invoice is no longer issued or overdue.
    NotOpen,
}

#[async_trait]
pub trait CodRepository: Send + Sync {
    /// A new collection and the driver's debit for it, together. `false` when
    /// the shipment already has a collection, and nothing is written.
    async fn record_collected(&self, cod: &CodCollection) -> anyhow::Result<bool>;
    /// Cash no merchant is owed: the driver's debit alone, once per shipment.
    async fn debit_cash(
        &self,
        tenant_id:    &TenantId,
        driver_id:    Uuid,
        amount_cents: i64,
        shipment_id:  Uuid,
        pod_id:       Uuid,
    ) -> anyhow::Result<bool>;
    /// Whether `cod.collected` has been published for the collection.
    async fn is_announced(&self, id: Uuid) -> anyhow::Result<bool>;
    async fn mark_announced(&self, id: Uuid) -> anyhow::Result<()>;
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<CodCollection>>;
    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<CodCollection>>;
    async fn list_pending_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<CodCollection>>;
    async fn save(&self, cod: &CodCollection) -> anyhow::Result<()>;

    /// All COD rows the given driver collected on a specific UTC calendar date.
    /// Powers the driver-app end-of-shift cash summary — so status is not filtered
    /// (a row that has already been handed in is still part of today's activity).
    async fn list_for_driver_on_day(
        &self,
        tenant_id: &TenantId,
        driver_id: Uuid,
        day:       chrono::NaiveDate,
    ) -> anyhow::Result<Vec<CodCollection>>;

    /// Collected-but-unbatched rows for a merchant up to `cutoff` (inclusive).
    /// Status must be `collected`, `batch_id IS NULL`, `collected_at <= cutoff`.
    async fn list_unbatched_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: &MerchantId,
        cutoff:      chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<CodCollection>>;

    /// Returns distinct (tenant_id, merchant_id) pairs that have at least one
    /// unbatched COD collection with collected_at <= cutoff.
    /// Used by the nightly COD batching cron to discover which merchants to sweep.
    async fn distinct_merchants_with_unbatched_cod(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<(uuid::Uuid, uuid::Uuid)>>;


    /// Bulk-transition all rows in a batch to `remitted`.
    /// Only affects rows currently `in_batch`.
    async fn mark_batch_remitted(
        &self,
        tenant_id: &TenantId,
        batch_id:  Uuid,
    ) -> anyhow::Result<u64>;

    /// Aggregate COD balance for a merchant across all statuses.
    async fn cod_balance_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: Uuid,
    ) -> anyhow::Result<CodBalanceSummary>;
}

/// Aggregated COD balance breakdown for a merchant.
#[derive(Debug, Clone)]
pub struct CodBalanceSummary {
    /// Total COD collected but not yet remitted (status: collected or in_batch).
    pub pending_cents:  i64,
    /// Total COD already remitted to the merchant.
    pub remitted_cents: i64,
    /// Grand total across all statuses.
    pub total_cents:    i64,
    /// Count of individual COD shipments still pending remittance.
    pub pending_count:  i64,
}

#[async_trait]
pub trait CodRemittanceBatchRepository: Send + Sync {
    /// Newest first, optionally only `created`, `paid` or `failed`.
    async fn list_by_tenant(
        &self,
        tenant_id: &TenantId,
        status:    Option<&str>,
    ) -> anyhow::Result<Vec<CodRemittanceBatch>>;
    /// In one transaction: marks the batch paid, its collections remitted and
    /// credits the wallet. `false` when it was already paid.
    async fn confirm(
        &self,
        tenant_id: &TenantId,
        batch_id:  Uuid,
        actor:     Option<Uuid>,
    ) -> logisticos_errors::AppResult<(CodRemittanceBatch, bool)>;
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<CodRemittanceBatch>>;
    /// The batch and the assignment of its collections, together. `Conflict`,
    /// and nothing written, when any of them can no longer be taken.
    async fn create(&self, batch: &CodRemittanceBatch, cod_ids: &[Uuid]) -> logisticos_errors::AppResult<()>;
    async fn list_by_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: Uuid,
        limit:       u32,
    ) -> anyhow::Result<Vec<CodRemittanceBatch>>;
}

#[async_trait]
pub trait WalletRepository: Send + Sync {
    async fn find_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Option<Wallet>>;
    async fn find_by_id(&self, id: uuid::Uuid) -> anyhow::Result<Option<Wallet>>;
    async fn save_wallet(&self, wallet: &Wallet) -> anyhow::Result<()>;
    async fn record_transaction(&self, tx: &WalletTransaction) -> anyhow::Result<()>;
    async fn list_transactions(&self, wallet_id: Uuid, limit: u32) -> anyhow::Result<Vec<WalletTransaction>>;
}

/// Pre-computed billing breakdown for a single shipment.
/// Owned by order-intake; payments only consumes it.
#[derive(Debug, Clone)]
pub struct ShipmentBillingDto {
    pub shipment_id:          Uuid,
    pub awb:                  String,
    pub merchant_id:          Uuid,
    pub currency:             String,
    pub base_freight_cents:   i64,
    pub fuel_surcharge_cents: i64,
    pub insurance_cents:      i64,
    pub total_cents:          i64,
    /// The price fixed at booking; `total_cents` is it, everything included.
    pub fee_cents:            Option<i64>,
    /// The booking's service; `None` from an order-intake that does not say.
    pub service_code:         Option<String>,
    /// The booking's own flag; `None` from an order-intake that does not say.
    pub booked_by_customer:   Option<bool>,
    /// Who booked, and so pays -- not the recipient. `None` where not stored.
    pub booker_name:          Option<String>,
    pub booker_phone:         Option<String>,
    pub booker_email:         Option<String>,
    /// The partner whose rate the order was booked at, if any.
    pub partner_carrier_id:   Option<Uuid>,
    /// Taken by card, while the booking counts it as paid.
    pub paid_online_cents:    Option<i64>,
    /// Taken off the price in points. The company pays it, so the partner's
    /// commission is counted before it.
    pub points_off_cents:     i64,
}

/// Driven port — fetches per-shipment billing breakdown from order-intake.
/// Implemented in `infrastructure/http/order_intake_client.rs`.
#[async_trait]
pub trait ShipmentBillingSource: Send + Sync {
    async fn fetch(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingDto>;
}

/// Billing-ready breakdown for a single delivered shipment in a billing period.
#[derive(Debug, Clone)]
pub struct BillingShipmentDto {
    pub shipment_id:          Uuid,
    pub awb:                  String,
    pub merchant_id:          Uuid,
    pub currency:             String,
    pub base_freight_cents:   i64,
    pub fuel_surcharge_cents: i64,
    pub insurance_cents:      i64,
    pub total_cents:          i64,
    pub delivered_at:         chrono::DateTime<chrono::Utc>,
}

/// Driven port — enumerates delivered shipments for a merchant in a billing window.
/// Implemented by `OrderIntakeClient` against `/v1/internal/billing/shipments`.
#[async_trait]
pub trait MerchantBillingSource: Send + Sync {
    async fn list_delivered(
        &self,
        tenant_id:   Uuid,
        merchant_id: Uuid,
        from:        chrono::DateTime<chrono::Utc>,
        to:          chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<BillingShipmentDto>>;
}

#[async_trait]
pub trait BillingRunRepository: Send + Sync {
    /// Returns the existing run for (tenant, merchant, period_start, period_end) if any.
    async fn find_for_period(
        &self,
        tenant_id:     &TenantId,
        merchant_id:   &MerchantId,
        period_start:  chrono::NaiveDate,
        period_end:    chrono::NaiveDate,
    ) -> anyhow::Result<Option<BillingRunRecord>>;

    async fn save(&self, run: &BillingRunRecord) -> anyhow::Result<()>;
}

/// Audit + idempotency record for an invoice-generating billing run.
#[derive(Debug, Clone)]
pub struct BillingRunRecord {
    pub id:             Uuid,
    pub tenant_id:      TenantId,
    pub merchant_id:    MerchantId,
    pub period_start:   chrono::NaiveDate,
    pub period_end:     chrono::NaiveDate,
    pub invoice_id:     Option<InvoiceId>,
    pub shipment_count: i32,
    pub total_cents:    i64,
    pub created_at:     chrono::DateTime<chrono::Utc>,
}

#[async_trait]
pub trait MerchantBillingAccountRepository: Send + Sync {
    async fn find_by_merchant(&self, merchant_id: Uuid) -> anyhow::Result<Option<crate::domain::entities::MerchantBillingAccount>>;
    async fn upsert(&self, account: &crate::domain::entities::MerchantBillingAccount) -> anyhow::Result<bool>;
}

/// Repository for the driver cash-flow ledger.
///
/// Invariants the implementation must enforce:
/// - `find_or_create_for_shift` is idempotent — concurrent Kafka events for
///   the same driver/shift must converge to the same ledger row.
/// - `save` increments `version` and enforces optimistic locking to prevent
///   lost updates when two events arrive simultaneously.
#[async_trait]
pub trait DriverLedgerRepository: Send + Sync {
    /// Returns the most recent open (non-reconciled) ledger for a driver,
    /// or `None` if no ledger is currently open.
    async fn find_active_for_driver(
        &self,
        tenant_id: &TenantId,
        driver_id: Uuid,
    ) -> anyhow::Result<Option<DriverLedger>>;

    /// Returns the ledger for (tenant, driver, shift), creating a fresh one
    /// if none exists. Idempotent — duplicate Kafka replays must not fork ledgers.
    async fn find_or_create_for_shift(
        &self,
        tenant_id: &TenantId,
        driver_id: Uuid,
        shift_id:  Option<Uuid>,
    ) -> anyhow::Result<DriverLedger>;

    /// Persists the ledger header and all unsaved entries atomically.
    /// Must increment `version` and enforce optimistic locking.
    async fn save(&self, ledger: &DriverLedger) -> anyhow::Result<()>;

    /// Recent ledgers (open + reconciled, entries included), newest first —
    /// the driver app's "Cash" history view. Default impl returns empty so
    /// in-memory test repositories keep compiling without stubbing it.
    async fn list_recent_for_driver(
        &self,
        _tenant_id: &TenantId,
        _driver_id: Uuid,
        _limit: i64,
    ) -> anyhow::Result<Vec<DriverLedger>> {
        Ok(Vec::new())
    }
}

#[async_trait]
pub trait PaymentIntentRepository: Send + Sync {
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<PaymentIntent>>;
    /// Idempotent capture lookup — used by the webhook handler to avoid
    /// creating a second record when NI redelivers the same transaction.
    async fn find_by_gateway_payment_ref(&self, gateway_payment_ref: &str) -> anyhow::Result<Option<PaymentIntent>>;
    /// Looks an intent up by the gateway's own order reference — the value
    /// `create_session` stored in `gateway_order_ref` (NI's `reference` from
    /// `CreateOrderResponse`, NOT our `merchant_order_reference`/intent id).
    ///
    /// Exists because it is unverified against a live NI sandbox which value
    /// NI actually echoes back as `orderReference` on the capture webhook —
    /// our own intent id (`merchant_order_reference`, the convention
    /// `PaymentIntentService::find_by_order_ref` used to assume
    /// unconditionally) or NI's own `reference`. This is the fallback path
    /// for the latter so the webhook resolves correctly either way. See
    /// `PaymentIntentService::find_by_order_ref` for the two-way lookup.
    async fn find_by_gateway_order_ref(&self, gateway_order_ref: &str) -> anyhow::Result<Option<PaymentIntent>>;
    async fn save(&self, intent: &PaymentIntent) -> anyhow::Result<()>;
    /// Writes `intent`'s payment state in one statement, only while the stored
    /// row is still `from`. Returns whether it wrote. This is what lets a
    /// webhook and the expiry sweep race: one of them moves the row, the other
    /// reads it again.
    async fn save_transition(&self, intent: &PaymentIntent, from: PaymentIntentStatus) -> anyhow::Result<bool>;
    /// Intents past `expires_at` still in `created`/`pending` — the sweep target.
    async fn list_expired(&self, before: DateTime<Utc>) -> anyhow::Result<Vec<PaymentIntent>>;

    /// The captured intent for a given (purpose, reference), if one exists —
    /// used by the shipment-cancellation consumer to decide whether a refund
    /// is owed. Returns `None` for a shipment that was never paid online
    /// (cash-at-pickup) — cancelling those must not attempt a refund call.
    async fn find_captured_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Option<PaymentIntent>>;

    /// The intent for a (purpose, reference) whose hosted page may still be
    /// paid (`created`/`pending`), newest first.
    async fn find_open_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Option<PaymentIntent>>;

    /// Every intent for a (purpose, reference) on which money was taken:
    /// `captured`, `refunding` or `refunded`. Empty means nothing was ever
    /// paid. One query, so a refund in progress cannot slip between two.
    async fn list_money_taken_by_reference(
        &self,
        purpose: &str,
        reference_type: &str,
        reference_id: Uuid,
    ) -> anyhow::Result<Vec<PaymentIntent>>;

    /// Durably records that a refund is owed for this intent — written
    /// BEFORE the gateway call is attempted (`ShipmentCancelledConsumer`
    /// calls this first, then `PaymentIntentService::refund`), so the
    /// obligation survives a crash between the two. A narrow single-column
    /// `UPDATE`, not a blind `save()`: this must never clobber a concurrent
    /// status change made by another in-flight caller (the atomic claim in
    /// `claim_for_refund`, or a previous sweep pass already mid-retry) — it
    /// only ever touches `refund_requested_at`, unconditionally on status.
    /// Idempotent: does not overwrite an already-recorded timestamp, so a
    /// redelivered cancellation event doesn't reset the sweep's clock.
    ///
    /// `amount_cents` is what is owed: `None` for the whole capture, `Some` for
    /// a partial refund. It is recorded with the timestamp and, like it, only
    /// the first obligation counts, so the sweep retries exactly that amount.
    async fn mark_refund_requested(&self, id: Uuid, amount_cents: Option<i64>) -> anyhow::Result<()>;

    /// Atomically claims exclusive ownership of refunding this intent:
    /// `captured` -> `refunding` in one `UPDATE ... WHERE status =
    /// 'captured'`. Returns whether THIS call won the claim. `false` means
    /// either the intent was not `captured` to begin with, or another
    /// caller (a concurrent `refund()`, or the pending-refund sweep) already
    /// claimed it — either way, the caller must not proceed to call the
    /// gateway. This is the actual concurrency guard; any in-memory
    /// `status == Captured` check elsewhere is a cheap local pre-filter, not
    /// the source of truth.
    async fn claim_for_refund(&self, id: Uuid) -> anyhow::Result<bool>;

    /// Intents still `captured` with a recorded, unfulfilled refund
    /// obligation (`refund_requested_at IS NOT NULL`) — the pending-refund
    /// sweep's retry target (`PaymentIntentService::sweep_pending_refunds`).
    /// An intent currently `refunding` (claimed by an in-flight attempt) is
    /// deliberately excluded — it belongs to whichever caller holds that
    /// claim, not to a new sweep pass.
    async fn list_pending_refunds(&self) -> anyhow::Result<Vec<PaymentIntent>>;

    /// Atomically claims exclusive ownership of capturing this intent
    /// (a claim lease of 5 minutes applies to `capturing`/`voiding`: far above
    /// the 30s gateway client timeout so a reclaim cannot race a live call,
    /// short enough to stay inside NI's same-day void window):
    /// `authorized` -> `capturing` (recording the amount being taken in
    /// `captured_amount_cents`) in one conditional `UPDATE`. A `capturing` row
    /// whose lease expired is reclaimable (crash recovery). Returns whether
    /// THIS call won the claim; `false` means the caller must not touch the
    /// gateway. Because capture and void claim from the same `authorized`
    /// state, whichever wins first forecloses the other.
    async fn claim_for_capture(&self, id: Uuid, amount_cents: i64) -> anyhow::Result<bool>;

    /// Atomically claims exclusive ownership of voiding: `authorized` ->
    /// `voiding`, or an expired `voiding` lease. See `claim_for_capture`.
    async fn claim_for_void(&self, id: Uuid) -> anyhow::Result<bool>;

    /// Completes a capture the caller claimed: `capturing` -> `captured`,
    /// recording the gateway's capture reference. Conditional on
    /// `status = 'capturing'`; returns whether a row changed.
    async fn complete_capture(&self, id: Uuid, capture_ref: &str) -> anyhow::Result<bool>;

    /// Completes a void the caller claimed: `voiding` -> `voided`.
    async fn complete_void(&self, id: Uuid) -> anyhow::Result<bool>;

    /// Gives up a claim after a gateway failure: `capturing`/`voiding` ->
    /// `authorized` (clearing the claimed capture amount), so the call is
    /// retryable. Conditional on the claim state; returns whether a row changed.
    async fn release_claim(&self, id: Uuid) -> anyhow::Result<bool>;

    /// Records an AMBIGUOUS gateway error against a held claim
    /// (`last_gateway_error`) without releasing it or touching `updated_at`
    /// (the lease clock keeps running from the claim). Conditional on the row
    /// still being `capturing`/`voiding`.
    async fn record_claim_error(&self, id: Uuid, error: &str) -> anyhow::Result<bool>;
}

/// Plans, subscriptions, and the two work lists the sweeps run off.
#[async_trait]
pub trait SubscriptionRepository: Send + Sync {
    async fn find_plan(
        &self,
        tier: &str,
        interval: BillingInterval,
        currency: &str,
    ) -> anyhow::Result<Option<SubscriptionPlan>>;
    async fn find_plan_by_id(&self, id: Uuid) -> anyhow::Result<Option<SubscriptionPlan>>;
    async fn list_plans(&self, currency: &str) -> anyhow::Result<Vec<SubscriptionPlan>>;

    /// The tenant's one live subscription. Excludes `lapsed`, which is history.
    async fn find_live_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Option<Subscription>>;
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<Subscription>>;

    /// Candidates for the renewal / dunning sweep. Must exclude rows with no
    /// period: a never-paid subscription is not overdue, and treating it as
    /// such would lapse every abandoned checkout.
    async fn list_due_for_sweep(&self, limit: i64) -> anyhow::Result<Vec<Subscription>>;

    /// Paid subscriptions identity has not been told about.
    async fn list_unsynced_tiers(&self, limit: i64) -> anyhow::Result<Vec<Subscription>>;

    async fn save(&self, subscription: &Subscription) -> anyhow::Result<()>;

    /// Records that identity received the tier. Targeted rather than a full
    /// save, so a sweep holding a stale snapshot cannot overwrite a renewal
    /// that landed while it was working.
    async fn mark_tier_synced(&self, id: Uuid, at: DateTime<Utc>) -> anyhow::Result<()>;
}
