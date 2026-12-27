//! Repository contracts.
//!
//! TENANCY: every method takes `tenant_id` first. There is no database-level
//! policy in this schema (see migration 0001), so the signature is the
//! enforcement point.
//!
//! ONE EXCEPTION, and it is deliberate: `VenueRepository::find_table_by_token`.
//! A diner scanning a printed QR code is unauthenticated and carries no tenant,
//! so the tenant is an *output* of that lookup rather than an input. It is the
//! only method here that resolves across tenants, its key is unique
//! platform-wide to make that unambiguous, and every caller re-scopes on the
//! tenant it returns. If a second such method is ever added, say why in the
//! same breath — an unnoticed second one is how the rule quietly stops being a
//! rule.

use async_trait::async_trait;
use uuid::Uuid;

use chrono::{DateTime, Utc};

use crate::domain::entities::{
    Availability, Basket, BasketConflict, CatalogItem, CatalogSource, LedgerStatus, LegStatus,
    Order, PaymentStatus, Table, TableSession, TableStatus, TelemetryEvent, Vendor, VendorLedger, VendorStatus,
    Venue, Vertical,
};

/// A dine-in order with table money still to settle — see
/// `OrderRepository::find_dine_in_unsettled`. `placed_at` is the page cursor.
#[derive(Debug, Clone, Copy)]
pub struct UnsettledTable {
    pub tenant_id: Uuid,
    pub order_id:  Uuid,
    pub placed_at: DateTime<Utc>,
}

/// One period's headline figures, without its entries.
///
/// A payout has three distinct meanings and the console had been showing one
/// number for all of them: still accruing (`Open`), owed but not yet paid
/// (`Closed`), and paid (`Settled`). Collapsing them tells a vendor money is on
/// its way when the figure is still moving, or that it has arrived when it has
/// not.
#[derive(Debug, Clone)]
pub struct LedgerPeriod {
    pub period:        String,
    pub status:        LedgerStatus,
    pub balance_cents: i64,
    pub updated_at:    chrono::DateTime<chrono::Utc>,
}

#[async_trait]
pub trait VendorRepository: Send + Sync {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Vendor>>;
    async fn save(&self, vendor: &Vendor) -> anyhow::Result<()>;

    /// Turn down an application: `onboarding` -> `offboarded`, with the reason.
    /// False, with nothing written, if this tenant has no such vendor waiting.
    async fn reject(&self, _tenant_id: Uuid, _vendor_id: Uuid, _reason: &str) -> anyhow::Result<bool> {
        anyhow::bail!("reject is not implemented by this repository")
    }

    /// Resolve a public storefront by its slug or its VERIFIED custom domain.
    /// An unverified domain never matches: ownership was not proven.
    ///
    /// **The second method in this file that does not take `tenant_id`, and
    /// like `find_table_by_token` it cannot.** A stranger opening
    /// `/s/kanto-freestyle`, or a browser arriving with `Host: menu.kanto.ph`,
    /// carries no tenant. The tenant is an OUTPUT of this lookup, which is why
    /// `vendors.slug` and `vendors.custom_domain` are UNIQUE platform-wide
    /// rather than per tenant.
    ///
    /// The rule that both exceptions share: a lookup keyed on something the
    /// public types or DNS resolves cannot be tenant-scoped, because there is
    /// no tenant yet. Everything downstream re-scopes on the tenant returned.
    /// A third one needs the same justification or the rule quietly dies.
    ///
    /// Returns `None` unless `public_enabled` is true, so an unpublished
    /// storefront is indistinguishable from one that does not exist.
    async fn find_public_storefront(&self, handle: &str) -> anyhow::Result<Option<Vendor>>;

    /// Persist a vendor's public-handle fields (`slug`, `custom_domain`, the
    /// domain's verification state and token, `tagline`, `public_enabled`) as
    /// they stand on `vendor`. Returns false when the vendor is not this
    /// tenant's, and errors on a slug or domain already taken.
    ///
    /// The verification columns are written together with the domain in one
    /// UPDATE so a changed domain can never keep its predecessor's proof.
    async fn set_public_handle(&self, tenant_id: Uuid, vendor: &Vendor) -> anyhow::Result<bool>;

    /// Switch web ordering on (`Some(tenant_slug)`) or off (`None`). Returns
    /// false when the vendor is not this tenant's.
    ///
    /// Defaulted to an error so a test double that forgets it fails loudly.
    async fn set_web_ordering(
        &self,
        _tenant_id:   Uuid,
        _vendor_id:   Uuid,
        _tenant_slug: Option<&str>,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("set_web_ordering is not implemented by this repository")
    }

    /// Record a successful ownership proof. Conditional on the domain AND token
    /// still being what was checked, so a domain changed while a DNS lookup was
    /// in flight cannot be marked verified by the old answer. Returns whether a
    /// row was updated.
    async fn mark_domain_verified(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        domain:    &str,
        token:     &str,
    ) -> anyhow::Result<bool>;

    /// Set, change or clear (`None`) a vendor's alert phone. `phone` must already
    /// be normalised by `check_contact_phone`. Returns false when the vendor is
    /// not this tenant's.
    ///
    /// A different number drops the verification in the same UPDATE, so a new
    /// number can never keep its predecessor's proof; the same number keeps it.
    /// Deliberately not part of `save`, which writes a whole vendor
    /// last-write-wins and could restore a stale number along with its proof.
    async fn set_contact_phone(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        phone:     Option<&str>,
    ) -> anyhow::Result<bool>;

    /// Record that `phone` was confirmed to reach this vendor. Conditional on it
    /// still being the vendor's number, so one changed while somebody was
    /// checking the old one is not marked verified. Returns whether a row was
    /// updated.
    async fn mark_contact_phone_verified(
        &self,
        tenant_id:   Uuid,
        vendor_id:   Uuid,
        phone:       &str,
        method:      &str,
        verified_by: Uuid,
    ) -> anyhow::Result<bool>;

    /// Every verified, published custom domain, sorted. Feeds the edge's TLS
    /// router list. Platform-wide by nature (see `find_public_storefront`).
    async fn list_verified_domains(&self) -> anyhow::Result<Vec<String>>;

    /// Whether `domain` is a verified, published custom domain (the Caddy
    /// `on_demand_tls ask` question).
    async fn is_verified_domain(&self, domain: &str) -> anyhow::Result<bool>;

    /// The vendor a portal user operates. `None` when the user runs no store —
    /// which is the answer for every customer, so it is not an error.
    async fn find_by_user(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<Vendor>>;

    /// Every vendor in the tenant, newest first. The operator review queue
    /// reads this; `find_near` cannot serve it because it only ever returns
    /// stores that are already active and therefore already past review.
    async fn list_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Vec<Vendor>>;

    /// Orderable vendors of a vertical within `radius_km`, nearest first.
    async fn find_near(
        &self,
        tenant_id: Uuid,
        vertical: Vertical,
        lat: f64,
        lng: f64,
        radius_km: f64,
        limit: i64,
    ) -> anyhow::Result<Vec<Vendor>>;

    /// Several vendors in one round trip.
    ///
    /// One query, not a lookup per leg. An order with four stops would
    /// otherwise issue four queries to draw four dots — the same N+1 that
    /// `CatalogRepository::find_items` was introduced to avoid on the basket.
    async fn find_by_ids(&self, tenant_id: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<Vendor>>;
}

/// An item paired with its current availability declaration. Returned together
/// because an agent needs both to decide anything — an item without its
/// freshness stamp cannot be reasoned about honestly.
#[derive(Debug, Clone)]
pub struct ItemWithAvailability {
    pub item:         CatalogItem,
    pub availability: Availability,
}

#[async_trait]
pub trait CatalogRepository: Send + Sync {
    async fn save_item(&self, item: &CatalogItem) -> anyhow::Result<()>;

    /// One item by id. Needed so a manual add can read the price server-side
    /// rather than trusting the client's.
    async fn find_item(&self, tenant_id: Uuid, item_id: Uuid) -> anyhow::Result<Option<CatalogItem>>;
    /// Several items at once, for callers holding a list of ids.
    ///
    /// One query rather than one per line: a basket view needs a name for every
    /// line, and looping `find_item` would make rendering a basket cost a round
    /// trip per item. Missing ids are simply absent from the result — an item
    /// deleted since it was added to a basket is a real case, not an error.
    async fn find_items(&self, tenant_id: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<CatalogItem>>;

    /// Match by the vendor's own product code. The fallback ingest key, and the
    /// duplicate check for manual entry — two items with one SKU in a store make
    /// every later reconciliation ambiguous.
    async fn find_item_by_sku(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        sku: &str,
    ) -> anyhow::Result<Option<CatalogItem>>;

    /// Match by the id in the source system. The preferred ingest key: a vendor
    /// who renames a SKU in Shopify must not get a duplicate row here.
    async fn find_item_by_external(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        source: CatalogSource,
        external_id: &str,
    ) -> anyhow::Result<Option<CatalogItem>>;

    async fn set_availability(&self, a: &Availability) -> anyhow::Result<()>;

    /// Point an item at a stored photo, or clear it with `None`.
    ///
    /// Its own method rather than a field on `save_item`, because the catalog
    /// upsert is also the ingest path: folding the photo into it would let a
    /// Shopify or CSV re-sync wipe a picture the vendor uploaded by hand.
    async fn set_image_key(
        &self,
        tenant_id: Uuid,
        item_id:   Uuid,
        key:       Option<&str>,
    ) -> anyhow::Result<()>;

    /// Stamp a human confirmation across every listed item in a store, in one
    /// statement. The bulk answer to the console's opening state — a vendor who
    /// has just synced 200 items should confirm them with one deliberate act,
    /// not 200 taps or (worse) a checkbox nobody reads.
    ///
    /// Returns how many rows it confirmed.
    async fn confirm_all_for_vendor(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        user_id: Uuid,
    ) -> anyhow::Result<u64>;

    /// Listed items for a vendor, each with its availability.
    async fn list_for_vendor(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
    ) -> anyhow::Result<Vec<ItemWithAvailability>>;

    /// Text search within a vendor, excluding items that clash with `avoid_allergens`.
    async fn search(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        query: &str,
        avoid_allergens: &[String],
        limit: i64,
    ) -> anyhow::Result<Vec<ItemWithAvailability>>;

    /// The facts reconcile verifies proposed lines against, in one round trip.
    ///
    /// Batched rather than a `find_item` loop because it runs on every mesh run
    /// with one id per proposed line, and it sits between fan-out and the
    /// customer seeing a basket.
    ///
    /// Items that do not exist are simply absent from the result — the caller
    /// treats an unresolved id as unverifiable and drops the line, so a missing
    /// row must not be an error.
    async fn item_facts(
        &self,
        tenant_id: Uuid,
        item_ids: &[Uuid],
    ) -> anyhow::Result<Vec<ItemFacts>>;

    /// Record a vendor's assertion of an item's contents, stamping the time.
    ///
    /// An empty list is a real answer here — "I confirm it contains none of
    /// these" — which is precisely what an undeclared item cannot say.
    async fn declare_allergens(
        &self,
        tenant_id: Uuid,
        item_id: Uuid,
        allergens: &[String],
    ) -> anyhow::Result<bool>;
}

/// Catalog truth about one item: the item's own fields plus the two that live
/// One row of a customer's order list. Query-shaped, like `ItemFacts`.
#[derive(Debug, Clone)]
pub struct OrderSummary {
    pub id:                Uuid,
    /// Lets a client that lost the checkout answer find the order it made.
    pub basket_id:         Uuid,
    pub status:            String,
    /// The breakdown a receipt needs. Already columns on `omnideliv.orders` —
    /// the list simply never selected them, so a customer could see what they
    /// owed and never what for.
    pub goods_total_cents:  i64,
    pub delivery_fee_cents: i64,
    pub tip_cents:          i64,
    pub grand_total_cents: i64,
    /// `"cod"` / `"online"` and `pending` | `authorized` | `captured` |
    /// `voided` | `failed`. Strings rather than the enums because this is a
    /// projection for a list view, mapped straight onto the wire — the
    /// enums are what `Order` itself carries.
    pub payment_method:    String,
    pub payment_status:    String,
    /// Taken online. `0` for COD. The list needs it for the same reason the
    /// tracking screen does: without it a prepaid order in flight is
    /// indistinguishable from one whose full total is still owed in cash.
    pub prepaid_amount_cents: i64,
    /// `Order::cod_amount_cents` for this row.
    pub cod_amount_cents:  i64,
    pub stops_total:       i64,
    /// Comma-joined vendor names, for "Kuya's Silog House, Puregold Ermita".
    /// Empty when an order somehow has no legs — rendered as nothing rather
    /// than as a placeholder that reads like a real shop.
    pub vendor_names:      String,
    pub placed_at:         chrono::DateTime<chrono::Utc>,
    pub delivered_at:      Option<chrono::DateTime<chrono::Utc>>,
}

/// on its vendor. Mirrors `omnideliv_mesh::ItemFacts`, which the mesh crate
/// owns — this is the domain-side shape, converted at the adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemFacts {
    pub item_id:           Uuid,
    pub allergens:         Vec<String>,
    /// NULL `allergens_declared_at` in the database. See migration 0014.
    pub allergens_declared: bool,
    pub vertical:          String,
    pub prep_time_minutes: i32,
    pub price_cents:       i64,
}

#[async_trait]
pub trait BasketRepository: Send + Sync {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Basket>>;

    /// Record what the mesh's verification found, replacing any prior list.
    ///
    /// A targeted UPDATE rather than a field on `save`, and deliberately does
    /// **not** bump `version`. The optimistic lock guards against two callers
    /// losing each other's *customer* edits; this is the run recording its own
    /// findings about lines it just wrote, and making it invalidate a
    /// concurrent edit would turn an observation into a lost update.
    async fn set_conflicts(
        &self,
        tenant_id: Uuid,
        basket_id: Uuid,
        conflicts: &[BasketConflict],
    ) -> anyhow::Result<()>;

    /// Persists the basket and its sub-intents and lines as one unit.
    async fn save(&self, basket: &Basket) -> anyhow::Result<()>;

    /// Take the basket for one checkout: `draft` -> `confirmed`, bumping the
    /// version so any edit already in flight loses its optimistic lock.
    ///
    /// Returns false when it is already confirmed (or abandoned). That is what
    /// stops a retried or double-tapped checkout placing a second order — and
    /// a second charge, and a second kitchen ticket — from one basket, and
    /// what stops a basket changing after its order exists.
    async fn claim_for_checkout(
        &self,
        tenant_id: Uuid,
        basket_id: Uuid,
        expected_version: i64,
    ) -> anyhow::Result<bool>;

    /// Give a claimed basket back (`confirmed` -> `draft`) when checkout
    /// failed before anything irreversible happened, so the customer can fix
    /// the problem and try again.
    async fn release_checkout(&self, tenant_id: Uuid, basket_id: Uuid) -> anyhow::Result<()>;
}

#[async_trait]
pub trait OrderRepository: Send + Sync {
    /// Persists the order and its vendor legs as one unit — an order without
    /// its legs cannot be settled, and legs without an order are orphaned money.
    async fn save(&self, order: &Order) -> anyhow::Result<()>;
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Order>>;

    /// Orders that have taken payment but not yet found a courier.
    ///
    /// Deliberately across all tenants: the recovery sweep is an operator
    /// concern, not a customer request, and scoping it per tenant would mean
    /// the sweep only runs for tenants someone remembered to enumerate.
    async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>>;

    /// This customer's cash deliveries that have not ended.
    async fn count_open_cash(&self, _tenant_id: Uuid, _customer_id: Uuid) -> anyhow::Result<i64> {
        Ok(0)
    }

    /// Failed (or cancelled) orders whose money has not yet been confirmed back
    /// to the customer: `payment_status` is `authorized` on an online order (the
    /// hold was never released), `captured` (the
    /// refund request never succeeded) or `refund_pending` (payments accepted
    /// it but `payment.intent.refunded` was never seen).
    ///
    /// Across all tenants, like `find_awaiting_courier`: it feeds a sweep.
    /// Legs are not loaded. Defaulted to empty so a test double that has no
    /// opinion about refunds need not implement it.
    async fn find_refund_outstanding(&self) -> anyhow::Result<Vec<Order>> {
        Ok(Vec::new())
    }

    /// Records that a landed hold still owes the stores their notice and
    /// couriers their offer (`authorization_followup`).
    async fn set_authorization_owed(&self, _tenant_id: Uuid, _order_id: Uuid) -> anyhow::Result<()> {
        Ok(())
    }

    /// Takes the store notice: `true` to the one caller that must send it.
    async fn claim_store_notice(&self, _tenant_id: Uuid, _order_id: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn offer_owed(&self, _tenant_id: Uuid, _order_id: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// The offer was made. Writes only what the offer changes, and only on an
    /// order still `placed`. `true` if the order has ended meanwhile.
    async fn record_offer(
        &self,
        _tenant_id: Uuid,
        _order_id:  Uuid,
        _task_id:   Option<Uuid>,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Takes the next re-offer of a paid card order that reached no courier.
    /// The stored row is rechecked in the same write: still paid, unclaimed,
    /// open, between `grace_mins` and `window_mins` after the hold, and not
    /// taken by another sweep just now.
    async fn claim_reoffer(
        &self,
        _tenant_id:   Uuid,
        _order_id:    Uuid,
        _grace_mins:  i64,
        _window_mins: i64,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// `(tenant_id, order_id)` of every placed, authorized order still owing
    /// either, oldest first.
    async fn find_authorization_owed(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        Ok(Vec::new())
    }

    /// Flags an ended order whose courier offers still need withdrawing.
    async fn set_offer_withdrawal_pending(
        &self,
        _tenant_id: Uuid,
        _order_id:  Uuid,
        _pending:   bool,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    /// `(tenant_id, order_id)` of every flagged order, oldest first.
    async fn find_offer_withdrawals_pending(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        Ok(Vec::new())
    }

    /// One page of dine-in orders that still have table money to settle: an
    /// online hold not yet captured or voided, or a served leg not yet credited
    /// to its store. Oldest first, strictly after `after` (`placed_at`, `id`).
    ///
    /// Paged rather than capped, because some of these cannot progress without
    /// a person (a stall that never answers, a foodcourt waiting on partial
    /// capture). A fixed oldest-first LIMIT would let enough of those starve
    /// every newer table of settlement.
    ///
    /// Across all tenants, because it feeds a sweep. Defaulted to empty so a
    /// test double with no opinion about tables need not implement it.
    async fn find_dine_in_unsettled(
        &self,
        _after: Option<(DateTime<Utc>, Uuid)>,
        _limit: i64,
    ) -> anyhow::Result<Vec<UnsettledTable>> {
        Ok(Vec::new())
    }

    /// Records the outcome of a dine-in order's authorization hold, and
    /// cancels the order with it when `cancel` is set (every stall refused).
    ///
    /// A dedicated column write, never `save`: `save` rewrites every leg's
    /// status from the copy it was given, and a gateway call sits between the
    /// load and this write. A tablet that moved a leg during that call would
    /// have its move silently reverted.
    ///
    /// Guarded on the hold still being `authorized`, so a second settler that
    /// lost the race changes nothing. Returns whether this call made the change.
    ///
    /// Defaulted to an error so a test double that forgets it fails loudly
    /// rather than pretending money moved.
    async fn settle_table_payment(
        &self,
        _tenant_id: Uuid,
        _order_id:  Uuid,
        _to:        PaymentStatus,
        _cancel:    bool,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("settle_table_payment is not implemented by this repository")
    }

    /// Delivery orders still `placed`/`awaiting_courier` whose every leg was
    /// refused (or failed), as `(tenant_id, order_id)`, oldest first.
    ///
    /// Only orders the refusal path can act on: cash orders, and online orders
    /// whose hold is `authorized`. An online order still `pending` never had a
    /// kitchen told about it, so it is left to payments' own expiry rather than
    /// returned here on every tick.
    ///
    /// Across all tenants, because it feeds a sweep. Defaulted to empty so a
    /// test double with no opinion about refusals need not implement it.
    async fn find_delivery_all_refused(&self, _limit: i64) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        Ok(Vec::new())
    }

    /// Cancels a delivery order every restaurant refused, and when `voided`
    /// also records its hold as voided. Guarded: the order must still be a
    /// delivery order in `placed`/`awaiting_courier`, and for `voided` its hold
    /// must still be `authorized`. Returns whether this call made the change,
    /// so a second resolver that lost the race publishes nothing.
    ///
    /// Defaulted to an error so a test double that forgets it fails loudly
    /// rather than pretending an order was cancelled.
    async fn cancel_refused_delivery(
        &self,
        _tenant_id: Uuid,
        _order_id:  Uuid,
        _voided:    bool,
    ) -> anyhow::Result<bool> {
        anyhow::bail!("cancel_refused_delivery is not implemented by this repository")
    }

    /// A customer's own orders, newest first.
    ///
    /// Returns summaries rather than `Order`, because an `Order` carries its
    /// vendor legs and hydrating those per row is an N+1 for a screen that only
    /// needs a count. The detail view already loads the full order.
    async fn list_summaries_for_customer(
        &self,
        tenant_id:   Uuid,
        customer_id: Uuid,
        limit:       i64,
    ) -> anyhow::Result<Vec<OrderSummary>>;

    /// Stamp `escalated_at = NOW()` iff it is not already set and the order is
    /// still awaiting a courier. Returns whether this call did the stamping --
    /// `false` means someone already had (or the order moved on), which the
    /// sweep treats as "already handled", not as an error.
    ///
    /// A dedicated statement rather than part of `save`: the sweep loads an
    /// order, may take a while, and `save` is last-write-wins. Mirrors
    /// `VendorLegRepository::mark_escalated`.
    async fn mark_escalated(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<bool>;

    /// The ops queue: this tenant's escalated orders that are still waiting for
    /// a courier, oldest first. Tenant-scoped like every other read here.
    async fn list_escalated(&self, tenant_id: Uuid) -> anyhow::Result<Vec<EscalatedOrder>>;

    /// The ops list of this tenant's delivery orders a courier has held for at
    /// least `min_minutes`, longest held first. Defaulted to empty so a test
    /// double with no opinion need not implement it.
    async fn list_held(&self, _tenant_id: Uuid, _min_minutes: i64)
        -> anyhow::Result<Vec<HeldOrder>> {
        Ok(Vec::new())
    }
}

/// One order a courier is holding.
#[derive(Debug, Clone)]
pub struct HeldOrder {
    pub id:                Uuid,
    pub placed_at:         chrono::DateTime<chrono::Utc>,
    pub status:            String,
    pub payment_method:    String,
    pub payment_status:    String,
    pub grand_total_cents: i64,
    pub cod_amount_cents:  i64,
    pub delivery_lat:      Option<f64>,
    pub delivery_lng:      Option<f64>,
    pub stops_total:       i64,
    pub vendor_names:      String,
    pub exception_open:    bool,
    /// When the timeline recorded the courier's claim. That write is best
    /// effort, so `None` means the claim time is not known.
    pub claimed_at:        Option<chrono::DateTime<chrono::Utc>>,
}

/// One row of the ops escalation queue. Query-shaped, like `OrderSummary`.
#[derive(Debug, Clone)]
pub struct EscalatedOrder {
    pub id:                Uuid,
    pub placed_at:         chrono::DateTime<chrono::Utc>,
    pub escalated_at:      chrono::DateTime<chrono::Utc>,
    pub status:            String,
    pub payment_method:    String,
    pub payment_status:    String,
    pub grand_total_cents: i64,
    pub cod_amount_cents:  i64,
    pub delivery_lat:      Option<f64>,
    pub delivery_lng:      Option<f64>,
    pub stops_total:       i64,
    pub vendor_names:      String,
    /// Latest ops/sweep re-offer on the timeline, so ops can see one happened.
    pub last_reoffered_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The outcome of asking a leg to move.
///
/// `NoOp` is not an error. A tablet that retried, or a second member of staff
/// who tapped Accept a moment later, should be told the leg is accepted — which
/// is true — rather than shown a failure for something that did happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegTransition {
    /// Carries the leg's identifying context because the caller publishes an
    /// event immediately afterwards and would otherwise have to read the row
    /// back to learn which order it belonged to. The UPDATE returns it.
    Applied {
        to:                   LegStatus,
        order_id:             Uuid,
        goods_subtotal_cents: i64,
    },
    NoOp { current: LegStatus },
}

/// What a vendor action returns, and what a replayed idempotency key returns
/// verbatim on a retry.
///
/// Lives here rather than in the HTTP module because the repository stores it:
/// the stored response and the live response must be the same shape, or a
/// retried request would answer differently from the original.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransitionResponse {
    pub leg_id: Uuid,
    pub status: String,
    /// False when the leg was already in the target state — a retry from a
    /// tablet that lost its connection, or a second member of staff.
    pub changed: bool,
}

/// A queue row.
///
/// Carries the order context a store needs to cook and nothing about the
/// customer: a stall has no reason to hold a delivery address, and a foodcourt
/// neighbour has no reason to learn what this one is making.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VendorLegRow {
    pub leg_id:               Uuid,
    pub order_id:             Uuid,
    pub status:               String,
    pub goods_subtotal_cents: i64,
    pub ready_in_minutes:     Option<i32>,
    pub accepted_at:          Option<chrono::DateTime<chrono::Utc>>,
    pub created_at:           chrono::DateTime<chrono::Utc>,
    /// `delivery` or `dine_in`. A kitchen hands a table order to a diner and a
    /// delivery order to a courier; the tablet must know which before it
    /// offers "Handed over".
    pub fulfilment:           String,
    /// The table's printed label, for a dine-in order. `None` for delivery, and
    /// for a dine-in order whose table has since been deleted.
    pub table_label:          Option<String>,
    /// What to cook: this store's chargeable lines only. Never another
    /// store's lines — a foodcourt neighbour has no reason to see them.
    pub lines:                Vec<TicketLine>,
}

/// One line of a kitchen ticket.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct TicketLine {
    pub name:      String,
    pub qty:       i32,
    /// Chosen options, already named ("Size: Large"), in the order chosen.
    pub modifiers: Vec<String>,
}

/// A leg the sweep is considering.
///
/// Carries what an alert needs and nothing else. The sweep runs across every
/// tenant, so it must not become proportional to basket size — the same reason
/// `find_awaiting_courier` does not hydrate an order's legs.
#[derive(Debug, Clone)]
pub struct AwaitingLeg {
    pub leg_id:               Uuid,
    pub order_id:             Uuid,
    pub tenant_id:            Uuid,
    pub vendor_id:            Uuid,
    pub goods_subtotal_cents: i64,
    pub created_at:           chrono::DateTime<chrono::Utc>,
    /// Set once the sweep has raised this leg to a human. Present so the sweep
    /// escalates once rather than on every tick — a leg unanswered for an hour
    /// otherwise pages ops sixty times about one order.
    pub escalated_at:         Option<chrono::DateTime<chrono::Utc>>,
}

#[async_trait]
pub trait VendorLegRepository: Send + Sync {
    /// Legs still waiting for their store to answer, oldest first.
    ///
    /// Deliberately across all tenants: an unanswered order is an operator
    /// concern, not a customer request, and scoping it per tenant would mean
    /// the sweep only runs for tenants someone remembered to enumerate. Same
    /// reasoning as `OrderRepository::find_awaiting_courier`.
    async fn find_awaiting_acceptance(&self) -> anyhow::Result<Vec<AwaitingLeg>>;

    /// Stamps a leg as raised, so it is not raised again on the next tick.
    ///
    /// Deliberately not a status change: the collection consumer refuses to
    /// credit a leg that is not awaiting collection, so moving the status here
    /// would stop a store being paid for food it actually cooked.
    async fn mark_escalated(&self, tenant_id: Uuid, leg_id: Uuid) -> anyhow::Result<()>;

    /// Moves one leg to `to`, atomically, from whichever states legally precede
    /// it.
    ///
    /// The caller does not pass a predecessor list. It is derived from
    /// `LegStatus::can_transition_to`, so the transition graph is stated in the
    /// domain exactly once instead of being re-hand-written at every call site
    /// where the two could silently drift apart.
    ///
    /// Scoped by `vendor_id` as well as `tenant_id` so a store cannot transition
    /// another store's leg by guessing an id — the same reason the HTTP surface
    /// resolves the vendor from claims rather than from the path.
    ///
    /// No network I/O happens inside this call. Publishing the event is the
    /// caller's job, after the write has committed — the same rule dispatch's
    /// claim transaction follows.
    async fn transition(
        &self,
        tenant_id:        Uuid,
        vendor_id:        Uuid,
        leg_id:           Uuid,
        to:               LegStatus,
        ready_in_minutes: Option<i32>,
        rejected_reason:  Option<&str>,
    ) -> anyhow::Result<LegTransition>;

    /// This vendor's live legs on orders that have not been cancelled or failed,
    /// oldest first. The queue.
    async fn list_open(&self, tenant_id: Uuid, vendor_id: Uuid)
        -> anyhow::Result<Vec<VendorLegRow>>;

    /// A previously stored response for this key, if the request is a replay.
    async fn find_idempotent_response(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        key:       &str,
    ) -> anyhow::Result<Option<TransitionResponse>>;

    async fn record_idempotent_response(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        key:       &str,
        leg_id:    Uuid,
        action:    &str,
        response:  &TransitionResponse,
    ) -> anyhow::Result<()>;
}

#[async_trait]
pub trait VenueRepository: Send + Sync {
    /// Resolve a printed table code.
    ///
    /// **The one method in this file that does not take `tenant_id`, and it
    /// cannot.** A diner scanning a code is unauthenticated and carries no
    /// tenant; the tenant is an OUTPUT of this lookup, not an input. That is
    /// why `tables.token` is UNIQUE platform-wide rather than per venue — a
    /// per-venue unique would make this query ambiguous.
    ///
    /// Everything downstream re-scopes on the tenant this returns. The token
    /// itself is the only credential, which is why `orderable_now` and the
    /// session cap exist: holding it must not be enough.
    async fn find_table_by_token(&self, token: &str) -> anyhow::Result<Option<(Table, Venue)>>;

    /// How many sessions are live at this table right now.
    ///
    /// Bounds how many parties one printed code can open at once. A four-top
    /// does not need fifty, and without this a photographed code is an
    /// unbounded session factory.
    async fn count_live_sessions(&self, table_id: Uuid, now: DateTime<Utc>) -> anyhow::Result<i64>;

    /// How many sessions this table has STARTED since `since`, live or not.
    ///
    /// What the scan cap counts. Counting live sessions let a busy table fill
    /// up: nothing ends a session but its 120-minute expiry, so eight parties
    /// (or one diner whose phone lost its session eight times) in two hours
    /// locked the code for everyone with the indistinguishable 404. A window
    /// of recent starts still bounds one photographed code as a session
    /// factory, and lets a table turn over on its own.
    async fn count_recent_sessions(&self, table_id: Uuid, since: DateTime<Utc>) -> anyhow::Result<i64>;

    /// End every live session at a table, for staff clearing it between
    /// parties. Returns how many ended. Scoped to the tenant, so a guessed
    /// table id ends nothing. An ended session can still read its orders; it
    /// can no longer add to a basket.
    async fn end_live_sessions(
        &self,
        tenant_id: Uuid,
        table_id: Uuid,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64>;

    async fn create_session(&self, session: &TableSession) -> anyhow::Result<()>;

    /// Every table at a venue, for the operator printing them.
    async fn list_tables(&self, tenant_id: Uuid, venue_id: Uuid) -> anyhow::Result<Vec<Table>>;

    /// The live session behind a diner's token, if it is still live.
    ///
    /// The token's `user_id` IS the session id, so this is a primary-key read.
    /// Returns `None` for an ended or expired session even though the JWT may
    /// still verify — the row is the record, and a token outliving its session
    /// must not still order.
    async fn find_live_session(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<TableSession>>;

    /// Does this vendor sell at this venue?
    ///
    /// The guard that makes a table order a VENUE order. Without it a diner at
    /// one restaurant could add items from a vendor across town, because the
    /// basket takes `vendor_id` from the client.
    async fn vendor_is_at_venue(
        &self,
        tenant_id: Uuid,
        venue_id: Uuid,
        vendor_id: Uuid,
    ) -> anyhow::Result<bool>;

    /// Replace a table's printed code, invalidating the one on the wall.
    ///
    /// The answer to a leaked code: rotation is an operator action taking
    /// minutes, not an incident. Returns false when the table is not this
    /// tenant's, so a caller cannot rotate someone else's code by guessing.
    async fn rotate_token(
        &self,
        tenant_id: Uuid,
        table_id: Uuid,
        new_token: &str,
    ) -> anyhow::Result<bool>;

    // ---- Setup. Without these the whole feature is unreachable: the schema
    // ---- shipped with no way to put a row in it, so every venue and table on
    // ---- the platform had to be inserted by hand in SQL.

    /// Persist a new venue.
    async fn create_venue(&self, venue: &Venue) -> anyhow::Result<()>;

    /// Every venue this tenant runs, newest first.
    async fn list_venues(&self, tenant_id: Uuid) -> anyhow::Result<Vec<Venue>>;

    /// One venue, scoped to the tenant so a guessed id reads as absent.
    async fn find_venue(&self, tenant_id: Uuid, venue_id: Uuid) -> anyhow::Result<Option<Venue>>;

    /// Persist new tables, all or none.
    ///
    /// **In one transaction on purpose.** `tables` has `UNIQUE (venue_id,
    /// label)`, so one clash partway down a batch of twenty would otherwise
    /// leave the earlier rows committed and the operator unable to tell which
    /// of their labels landed.
    ///
    /// The caller must have already confirmed the venue is this tenant's --
    /// `tables.venue_id` has a foreign key but no tenant check of its own, so
    /// nothing at the database layer stops a table being hung off another
    /// tenant's venue.
    async fn create_tables(&self, tables: &[Table]) -> anyhow::Result<()>;

    /// Let a vendor sell at a venue.
    ///
    /// The write side of `vendor_is_at_venue`, which is the guard that makes a
    /// table order a venue order. With no rows here no vendor is orderable from
    /// any table, which is exactly the state the platform shipped in.
    ///
    /// Idempotent: linking twice is not an error, because an operator clicking
    /// twice is not one. Returns false when the venue or vendor is not this
    /// tenant's.
    async fn link_vendor(
        &self,
        tenant_id: Uuid,
        venue_id:  Uuid,
        vendor_id: Uuid,
    ) -> anyhow::Result<bool>;

    /// Stop a vendor selling at a venue. Returns false when no link existed.
    async fn unlink_vendor(
        &self,
        tenant_id: Uuid,
        venue_id:  Uuid,
        vendor_id: Uuid,
    ) -> anyhow::Result<bool>;

    /// The vendors selling at a venue, as (id, name, status). Every status:
    /// the operator sees them all, the diner's scan filters.
    async fn list_venue_vendors(
        &self,
        tenant_id: Uuid,
        venue_id:  Uuid,
    ) -> anyhow::Result<Vec<(Uuid, String, VendorStatus)>>;

    /// Persist an edited venue. Returns false when it is not this tenant's.
    ///
    /// The write side of the kill switch: `status` is what `orderable_now`
    /// checks, so this is how table ordering gets stopped and restarted.
    async fn update_venue(&self, venue: &Venue) -> anyhow::Result<bool>;

    /// Remove a venue. Returns false when it is not this tenant's.
    ///
    /// **The caller must confirm it has no tables first.** The schema cascades
    /// -- tables, venue_vendors and table_sessions all go -- so an unguarded
    /// delete silently destroys every printed code in the building. The guard
    /// lives in the handler so the refusal can say how many.
    async fn delete_venue(&self, tenant_id: Uuid, venue_id: Uuid) -> anyhow::Result<bool>;

    /// How many tables a venue has, for that guard.
    async fn count_tables(&self, tenant_id: Uuid, venue_id: Uuid) -> anyhow::Result<i64>;

    /// Open or close one table.
    ///
    /// Closing stops NEW scans at that table and leaves sessions already open
    /// alone -- `find_live_session` does not consult table status. That split
    /// is the point: a table being cleared, repaired or re-laid should stop
    /// taking orders without cancelling the meal in progress on it.
    async fn set_table_status(
        &self,
        tenant_id: Uuid,
        table_id:  Uuid,
        status:    TableStatus,
    ) -> anyhow::Result<bool>;

    /// Remove a table and its printed code. Returns false when it is not this
    /// tenant's. The caller must check for live sessions first.
    async fn delete_table(&self, tenant_id: Uuid, table_id: Uuid) -> anyhow::Result<bool>;

    /// Stamp `printed_at` once the codes are actually on paper.
    ///
    /// The counterpart to rotation clearing it. Together they answer "is what
    /// is on the wall the current code", which is otherwise unknowable.
    async fn mark_printed(
        &self,
        tenant_id: Uuid,
        table_id:  Uuid,
        now:       DateTime<Utc>,
    ) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait VendorLedgerRepository: Send + Sync {
    /// The open ledger for this vendor and period, if one exists.
    async fn find_open(&self, tenant_id: Uuid, vendor_id: Uuid, period: &str)
        -> anyhow::Result<Option<VendorLedger>>;
    /// Recent periods, newest first, headline figures only.
    ///
    /// Without this a vendor can only ever see the period still accruing —
    /// `find_open` returns nothing once a period closes, so what they are owed
    /// and what has already been paid were both invisible. Entries are left
    /// unloaded on purpose: this feeds a summary, and fetching every entry of
    /// every period to display three totals would be a scan per card render.
    async fn list_recent(&self, tenant_id: Uuid, vendor_id: Uuid, limit: i64)
        -> anyhow::Result<Vec<LedgerPeriod>>;
    /// Persists any entries not yet written, creating the ledger row for a new
    /// period. Entries are only ever inserted — an update would break the
    /// append-only guarantee the whole shape exists for.
    ///
    /// The stored balance is recomputed from the entries under a row lock, never
    /// copied from `ledger.balance_cents`, so two concurrent credits both land.
    /// The status of an existing ledger is not written from here.
    async fn save(&self, ledger: &VendorLedger) -> anyhow::Result<()>;

    /// A courier's collection: marks the leg `picked_up` and writes `ledger`'s
    /// entries in one transaction. `false`, with nothing written, when the leg
    /// is no longer awaiting the courier (refused, or already collected).
    /// Defaulted for test doubles, which keep no leg rows.
    async fn save_collection(&self, ledger: &VendorLedger, _leg_id: Uuid) -> anyhow::Result<bool> {
        self.save(ledger).await?;
        Ok(true)
    }

    /// Whether this leg has already been credited, in any period.
    ///
    /// The guard that makes crediting a served table leg safe to retry. It
    /// looks across every period, not just the open one: a leg served late on
    /// Sunday and retried on Monday lands in a different week, and checking
    /// only the current ledger would credit it twice.
    async fn leg_credited(&self, tenant_id: Uuid, leg_id: Uuid) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait TelemetryRepository: Send + Sync {
    /// Append one event. There is deliberately no update or delete.
    async fn append(&self, event: &TelemetryEvent) -> anyhow::Result<()>;
    async fn timeline(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<Vec<TelemetryEvent>>;
}
