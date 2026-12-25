use std::sync::Arc;

use uuid::Uuid;

use crate::domain::entities::{
    AssignmentException, AssignmentStatus, Courier, CourierAssignment, CourierEntryKind,
    CourierLocation, CourierStatus, DispatchBlock, ExceptionReason, ExceptionResolution,
    OpenException, ProductKey, ReportedException, ResolveOutcome, ResolvedException,
};
use crate::domain::repositories::CourierRepository;
use crate::domain::entities::CourierLedger;
use crate::infrastructure::db::{
    AssignmentRepository, ClaimOutcome, CourierLedgerRepository, ExceptionRepository,
    LocationRepository,
};
use crate::infrastructure::messaging::{CourierEvent, CourierEvents};
use crate::infrastructure::pickup_check::{Outstanding, PickupCheck, UnconfiguredPickupCheck};

pub struct DispatchService {
    couriers:    Arc<dyn CourierRepository>,
    assignments: Arc<dyn AssignmentRepository>,
    locations:   Arc<dyn LocationRepository>,
    ledgers:     Arc<dyn CourierLedgerRepository>,
    exceptions:  Arc<dyn ExceptionRepository>,
    events:      Arc<dyn CourierEvents>,
    pickups:     Arc<dyn PickupCheck>,
    pay_bounds:  PayBounds,
    compliance:  CompliancePolicy,
}

/// How this deployment treats a courier's compliance verdict.
///
/// A struct rather than a bare `bool` so the two halves cannot drift apart:
/// the repository filters in SQL and this service reports what was filtered,
/// and both have to be told the same thing.
#[derive(Debug, Clone)]
pub struct CompliancePolicy {
    /// Whether a non-assignable verdict actually withholds work. False on
    /// first deploy — see `Config::enforce_compliance`.
    pub enforce: bool,
    /// The jurisdiction a new courier's compliance profile is opened under.
    pub jurisdiction: String,
}

impl Default for CompliancePolicy {
    /// Observe-only, PH. The safe posture: consume verdicts, withhold no work.
    fn default() -> Self {
        Self { enforce: false, jurisdiction: "PH".to_owned() }
    }
}

/// What a payout run will do with one courier's ledger, and why.
///
/// Extracted from the middle of `run_payout` so the ops screen can show the
/// answer *before* anyone presses the button. The rule was previously inline in
/// the loop, which meant a UI could only re-derive it — and a screen that
/// disagrees with the money rail about who is getting paid is worse than a
/// screen that shows nothing at all.
///
/// One definition, two callers: the run and the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutDisposition {
    /// Owed money and holding none of ours.
    Pay(i64),

    /// Owed money, but still holding platform cash. Paid next run, once they
    /// remit — a courier cannot be handed a payout while the till is short.
    HoldingCash(i64),

    /// Zero or negative balance. Nothing to pay.
    NothingOwed,
}

/// `cash_held` is a positive debt: what the courier owes the platform from COD.
pub fn payout_disposition(balance_cents: i64, cash_held_cents: i64) -> PayoutDisposition {
    // Cash first, deliberately. A courier can be owed a large trip balance and
    // still be holding more of the platform's money than that; paying them then
    // settles the smaller debt and leaves the larger one outstanding.
    if cash_held_cents > 0 {
        return PayoutDisposition::HoldingCash(cash_held_cents);
    }
    if balance_cents <= 0 {
        return PayoutDisposition::NothingOwed;
    }
    PayoutDisposition::Pay(balance_cents)
}

/// A no-op exception store for the test modules that are not about exceptions.
///
/// At file scope rather than per-module because nine of the eleven test modules
/// `use super::*` and every one of them constructs a `DispatchService`.
#[cfg(test)]
struct NoExceptions;

#[cfg(test)]
#[async_trait::async_trait]
impl ExceptionRepository for NoExceptions {
    async fn record(&self, _: &AssignmentException) -> anyhow::Result<bool> { Ok(true) }
    async fn list_open(&self, _: Uuid, _: i64) -> anyhow::Result<Vec<OpenException>> {
        Ok(vec![])
    }
    async fn resolve(&self, _: Uuid, _: Uuid, _: ExceptionResolution, _: Option<&str>, _: Uuid)
        -> anyhow::Result<ResolveOutcome> { Ok(ResolveOutcome::NotFound) }
    async fn report(&self, _: Uuid, _: &str, _: Uuid, _: Option<&str>, _: Uuid)
        -> anyhow::Result<Option<ReportedException>> { Ok(None) }
}

#[derive(Debug, Default, Clone)]
/// The outcome of one payout run, in enough detail to reconcile.
pub struct PayoutRun {
    pub period: String,
    pub batch:  String,
    pub paid:   Vec<(Uuid, i64)>,
    pub paid_cents: i64,
    /// Owed money but still holding ours — paid next run, once they remit.
    pub skipped_holding_cash: Vec<(Uuid, i64)>,
    /// Zero or negative balance. Nothing to pay.
    pub skipped_nothing_owed: Vec<Uuid>,
    /// The ledger write failed. These are unpaid and must be retried.
    pub failed: Vec<Uuid>,
}

/// The offer's cash figure, lowered to what the product says is still due. An
/// answer never raises it, and no figure leaves it as it was.
fn cash_due(a: &CourierAssignment, answer: Option<&Outstanding>) -> i64 {
    let offered = a.cod_amount_cents;
    answer
        .and_then(|o| o.cash_due_cents)
        .map_or(offered, |due| due.clamp(0, offered.max(0)))
}

/// What became of a courier reporting a job delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// Completed now, or already completed.
    Accepted,
    /// Not this courier's job, or not one they hold.
    NotFound,
    /// The product still expects these pickups. Nothing was written.
    PickupsOutstanding(Vec<Uuid>),
    /// The product expects no more pickups and none was made, so there is
    /// nothing to deliver. Nothing was written; the job ends through an
    /// exception.
    NothingCollected,
    /// The product could not be asked. Nothing was written.
    CheckUnavailable,
}

impl DeliveryOutcome {
    pub fn accepted(&self) -> bool {
        matches!(self, DeliveryOutcome::Accepted)
    }
}

/// What a product may declare a courier will earn.
///
/// A platform-tier guard, not a tariff: field-ops still never computes pay.
/// It only refuses to store a number that cannot be right.
#[derive(Debug, Clone, Copy)]
pub struct PayBounds {
    pub min_trip_cents: i64,
    pub max_trip_cents: i64,
    pub max_tip_cents:  i64,
}

impl Default for PayBounds {
    fn default() -> Self {
        Self { min_trip_cents: 2_000, max_trip_cents: 200_000, max_tip_cents: 500_000 }
    }
}

impl PayBounds {
    /// Check a declaration.
    ///
    /// Zero trip pay is allowed and unbounded below: a product that settles
    /// courier pay elsewhere declares nothing here, and forcing a floor on it
    /// would make field-ops credit money that product never intended to move.
    /// The floor applies only once a product has said it is paying.
    pub fn check(&self, trip_cents: i64, tip_cents: i64) -> Result<(), String> {
        if trip_cents < 0 || tip_cents < 0 {
            return Err("courier pay cannot be negative".into());
        }
        if trip_cents > 0 && trip_cents < self.min_trip_cents {
            return Err(format!(
                "trip pay {trip_cents} is below the {} floor — probably a units error",
                self.min_trip_cents
            ));
        }
        if trip_cents > self.max_trip_cents {
            return Err(format!("trip pay {trip_cents} exceeds the {} ceiling", self.max_trip_cents));
        }
        if tip_cents > self.max_tip_cents {
            return Err(format!("tip {tip_cents} exceeds the {} ceiling", self.max_tip_cents));
        }
        Ok(())
    }
}

/// Who is asking where a courier is.
///
/// A caller identity, not a permission check: the handler translates the JWT
/// into one of these and this layer decides what it may see. Keeping the
/// decision here rather than in the handler makes it unit-testable without
/// minting tokens.
#[derive(Debug, Clone, Copy)]
pub enum PositionReader {
    /// A courier, by `user_id`. May read only an assignment addressed to them.
    Courier(Uuid),
    /// A product service holding `field-ops:read-position`. May read any
    /// assignment in its own tenant — it needs this to render customer
    /// tracking and has no courier identity of its own.
    Service,
}

impl DispatchService {
    // Five repositories, an event sink and two policies. Every one is a real
    // collaborator this service cannot work without, so the alternative to the
    // count is a params struct that exists only to satisfy the lint.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        couriers: Arc<dyn CourierRepository>,
        assignments: Arc<dyn AssignmentRepository>,
        locations: Arc<dyn LocationRepository>,
        ledgers: Arc<dyn CourierLedgerRepository>,
        events: Arc<dyn CourierEvents>,
        // After `events` rather than beside the other repositories: every test
        // module constructs this positionally, and grouping it with the repos
        // would have meant editing ten call sites to move one argument.
        exceptions: Arc<dyn ExceptionRepository>,
        pay_bounds: PayBounds,
        compliance: CompliancePolicy,
    ) -> Self {
        Self {
            couriers, assignments, locations, ledgers, exceptions, events,
            pay_bounds, compliance,
            pickups: Arc::new(UnconfiguredPickupCheck),
        }
    }

    /// Who to ask about pickups never reported collected.
    #[must_use]
    pub fn with_pickup_check(mut self, pickups: Arc<dyn PickupCheck>) -> Self {
        self.pickups = pickups;
        self
    }

    /// Whether this deployment lets a compliance verdict withhold work.
    ///
    /// Exposed so the ops roster renders the same rule the dispatcher applies.
    /// A screen that reads the flag from its own source is a screen that can
    /// disagree with the dispatcher about who is going to get a job.
    pub fn enforces_compliance(&self) -> bool {
        self.compliance.enforce
    }

    /// Offer a job to the nearest dispatchable couriers. Offering is not
    /// claiming — several couriers may hold an offer for the same job; exactly
    /// one will win the claim.
    #[allow(clippy::too_many_arguments)]
    pub async fn offer_to_nearest(
        &self,
        tenant_id: Uuid,
        product: ProductKey,
        external_ref: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
        fanout: i64,
        trip_cents: i64,
        tip_cents: i64,
        cod_amount_cents: i64,
        // Opaque: stored on each assignment and never inspected here. Cloned per
        // offer because the fan-out gives every candidate their own row, and a
        // courier reading their offer must see the same card as the rest.
        offer_card: Option<serde_json::Value>,
        // Paid only if ops later rules the delivery failed; see `resolve_exception`.
        attempt_fee_cents: i64,
        // Opaque, like `offer_card`: what `mark_delivered` compares collections
        // against.
        pickup_refs: Vec<Uuid>,
    ) -> anyhow::Result<Vec<CourierAssignment>> {
        if attempt_fee_cents < 0 {
            anyhow::bail!("refusing the offer: attempt fee cannot be negative");
        }
        // Checked before anything is offered or stored. Rejecting rather than
        // clamping is deliberate: clamping would credit the courier a different
        // number from the one the product recorded on its order, so the two
        // ledgers would disagree and the settlement identity would silently
        // stop holding. A refused offer leaves both sides consistent.
        if let Err(e) = self.pay_bounds.check(trip_cents, tip_cents) {
            anyhow::bail!("refusing the offer: {e}");
        }

        let candidates = self
            .couriers
            .find_available_near(tenant_id, lat, lng, radius_km, fanout)
            .await?;

        // Observe-only reporting.
        //
        // When enforcement is ON the repository has already dropped these in
        // SQL and this loop sees nothing. When it is OFF — the shipping
        // default — they are still here and still get offered, and this is the
        // only place that says so. Without it "we are not enforcing yet" is
        // indistinguishable from "the consumer is dead and nothing is blocked",
        // which is exactly how this gate stayed unnoticed for a whole service.
        //
        // Asked with `true` deliberately: the question is what enforcement
        // *would* do, not what this deployment is doing.
        if !self.compliance.enforce {
            for c in &candidates {
                if let Some(DispatchBlock::Compliance(status)) = c.dispatch_block(true) {
                    tracing::warn!(
                        courier_id = %c.id,
                        %status,
                        %external_ref,
                        "offering work to a courier compliance would refuse: enforce_compliance is off",
                    );
                }
            }
        }

        let mut offers = Vec::with_capacity(candidates.len());
        for c in candidates {
            // `product` is cloned per offer rather than copied: ProductKey owns
            // a String precisely so the set of products is not fixed at compile
            // time, and that ownership is worth one small allocation per offer
            // in a fan-out that is already doing a database write each turn.
            let a = CourierAssignment::offer_with_card(
                tenant_id, c.id, product.clone(), external_ref, trip_cents, tip_cents,
                cod_amount_cents, offer_card.clone())
                .with_attempt_fee(attempt_fee_cents)
                .with_pickups(pickup_refs.clone());
            self.assignments.save(&a).await?;
            offers.push(a);
        }
        Ok(offers)
    }

    /// A courier signs up.
    ///
    /// Registers as **offline**, not available: a new courier must go on duty
    /// deliberately, and starting them available would put someone who has just
    /// tapped "sign up" into the next proximity search.
    ///
    /// Idempotent on the user — signing up twice returns the existing profile
    /// rather than creating a second one, which the `id = user_id` invariant
    /// (ADR-0015) would reject anyway. Better to return their profile than an
    /// error they cannot act on.
    pub async fn register_courier(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        first_name: String,
        last_name: String,
        phone: String,
    ) -> anyhow::Result<Courier> {
        if let Some(existing) = self.couriers.find_by_user(tenant_id, user_id).await? {
            return Ok(existing);
        }
        // `Courier::new` sets id = user_id (ADR-0015; CHECK couriers_id_is_user_id).
        let c = Courier::new(tenant_id, user_id, first_name, last_name, phone);
        self.couriers.save(&c).await?;

        // Open a compliance profile for them.
        //
        // Published only on a genuine first registration — the early return
        // above means a courier signing up twice does not republish, and
        // compliance's handler is idempotent anyway, so the two guards agree.
        //
        // Best-effort, deliberately. A courier whose profile failed to open is
        // in the same unknown state as every courier alive today, and unknown
        // fails open: they can still work. Failing the registration instead
        // would mean a broker outage stops people signing up, which is a worse
        // trade than a profile that has to be backfilled.
        if let Err(e) = self
            .events
            .publish_registered(tenant_id, user_id, &self.compliance.jurisdiction)
            .await
        {
            tracing::error!(
                %user_id, %tenant_id, err = %e,
                "courier registered but driver.registered was not published: no compliance profile will be opened for them until this is replayed",
            );
        }

        Ok(c)
    }

    /// Pay every courier who is owed money for a period.
    ///
    /// Two rules decide who gets paid, and both exist because getting them
    /// wrong hands out real money:
    ///
    /// 1. **Only a positive balance.** A negative one means the courier owes
    ///    us, and "paying" it would be a second transfer in the wrong
    ///    direction.
    /// 2. **Never while cash is outstanding, from any week.** A courier can be
    ///    in credit overall and still be holding our cash — earn 5000, collect 3000,
    ///    balance 2000. Paying that 2000 before the 3000 comes back means the
    ///    platform is down 3000 with nothing to reconcile against, and the
    ///    courier has been handed money they were already holding.
    ///
    /// Skipped couriers are returned rather than silently omitted: a payout run
    /// that quietly pays fewer people than expected is indistinguishable from
    /// one that worked.
    pub async fn run_payout(
        &self,
        tenant_id: Uuid,
        period: &str,
        batch: &str,
    ) -> anyhow::Result<PayoutRun> {
        let mut run = PayoutRun { period: period.to_string(), batch: batch.to_string(), ..Default::default() };

        let ledgers = self.ledgers.find_all_open(tenant_id, period).await?;
        let held = self.ledgers.cash_held_by_courier(tenant_id).await?;

        for mut ledger in ledgers {
            // The same call the ops preview makes. Two copies of this rule is
            // how a screen ends up promising a payout the run then refuses.
            let cash = held.get(&ledger.courier_id).copied().unwrap_or(0);
            let amount = match payout_disposition(ledger.balance_cents, cash) {
                PayoutDisposition::HoldingCash(held) => {
                    run.skipped_holding_cash.push((ledger.courier_id, held));
                    continue;
                }
                PayoutDisposition::NothingOwed => {
                    run.skipped_nothing_owed.push(ledger.courier_id);
                    continue;
                }
                PayoutDisposition::Pay(amount) => amount,
            };
            ledger.record_payout(amount, Some(batch.to_string()));

            // A failed save must not be reported as paid. Continue rather than
            // abort so one bad row does not stop everyone else being paid.
            match self.ledgers.save_payout(&ledger).await {
                Ok(None) => {}
                Ok(Some(cash)) => {
                    run.skipped_holding_cash.push((ledger.courier_id, cash));
                    continue;
                }
                Err(e) => {
                    tracing::error!(err = %e, courier_id = %ledger.courier_id, "payout write failed");
                    run.failed.push(ledger.courier_id);
                    continue;
                }
            }

            run.paid_cents += amount;
            run.paid.push((ledger.courier_id, amount));
        }

        Ok(run)
    }

    /// This courier's ledger for the current period.
    ///
    /// `None` means they have not earned anything yet this period — a courier
    /// who has just started a shift, not an error. The caller renders a zero.
    pub async fn earnings_for_user(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> anyhow::Result<Option<CourierLedger>> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            return Ok(None);
        };
        self.ledgers
            .find_open(tenant_id, courier.id, &current_period())
            .await
    }

    /// How many couriers could take a job here right now.
    ///
    /// The same query that backs dispatch, so the number a product plans
    /// against is the number it would actually get offered to — a count from a
    /// looser predicate would promise supply that dispatch then cannot find.
    pub async fn supply_near(
        &self,
        tenant_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
    ) -> anyhow::Result<usize> {
        // The limit is a ceiling on the answer, not a page size: a product
        // deciding whether to promise a delivery window does not care whether
        // there are 40 couriers or 400, and an unbounded scan on a busy tenant
        // would be a slow query on a read path an agent calls per run.
        const SUPPLY_CEILING: i64 = 50;
        Ok(self
            .couriers
            .find_available_near(tenant_id, lat, lng, radius_km, SUPPLY_CEILING)
            .await?
            .len())
    }

    /// The open offers waiting for one courier.
    ///
    /// `offer_to_nearest` returns ids to the *dispatching product*, not to the
    /// couriers it fanned out to, so without this a courier has no way to
    /// discover work and a driver app has nothing to render.
    pub async fn offers_for_user(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> anyhow::Result<Vec<CourierAssignment>> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            // Not a courier in this tenant. An empty list, not an error: the
            // caller asked what work they have, and the answer is none.
            return Ok(Vec::new());
        };
        if !courier.is_active {
            return Ok(Vec::new());
        }
        self.assignments
            .find_offered_for_courier(tenant_id, courier.id)
            .await
    }

    /// Whether ops' lever keeps this courier from every offer. Their own duty
    /// toggle and compliance are not reported here.
    pub async fn activation_block(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> anyhow::Result<Option<DispatchBlock>> {
        let courier = self.couriers.find_by_user(tenant_id, user_id).await?;
        Ok(courier
            .and_then(|c| c.dispatch_block(false))
            .filter(|b| matches!(b, DispatchBlock::AwaitingApproval | DispatchBlock::Suspended)))
    }

    /// The job this courier holds, if any. No `is_active` check, unlike offers:
    /// a courier switched off mid-job still holds the goods.
    pub async fn claimed_for_user(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
    ) -> anyhow::Result<Option<CourierAssignment>> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            return Ok(None);
        };
        let held = self
            .assignments
            .find_claimed_for_courier(tenant_id, courier.id)
            .await?;
        if held.len() > 1 {
            tracing::warn!(courier_id = %courier.id, count = held.len(),
                "courier holds more than one claimed job; answering the newest");
        }
        Ok(held.into_iter().next())
    }

    /// What a payout run *would* do, without doing it.
    ///
    /// Same source and same rule as `run_payout` — `find_all_open`,
    /// `cash_held_by_courier` and `payout_disposition` — so the preview cannot promise a payout the run
    /// then refuses. Ops was previously firing a money batch blind.
    pub async fn preview_payout(
        &self,
        tenant_id: Uuid,
        period: &str,
    ) -> anyhow::Result<Vec<(CourierLedger, i64, PayoutDisposition)>> {
        let ledgers = self.ledgers.find_all_open(tenant_id, period).await?;
        let held = self.ledgers.cash_held_by_courier(tenant_id).await?;
        Ok(ledgers
            .into_iter()
            .map(|l| {
                let cash = held.get(&l.courier_id).copied().unwrap_or(0);
                let d = payout_disposition(l.balance_cents, cash);
                (l, cash, d)
            })
            .collect())
    }

    /// The ops roster: every courier in the tenant.
    pub async fn list_couriers(
        &self,
        tenant_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<Courier>> {
        self.couriers.list_for_tenant(tenant_id, limit.clamp(1, 200), offset.max(0)).await
    }

    /// Approve, suspend or reinstate a courier. Ops' lever, not the courier's.
    /// The first activation is the approval and records `actor_user_id`.
    ///
    /// Deliberately separate from [`set_availability`]: `is_dispatchable`
    /// requires **both** flags, so a suspended courier can flip themselves on
    /// duty all day and still never be offered a job — and reinstating them
    /// does not silently clock them on.
    ///
    /// Returns `false` when no such courier exists **in this tenant**. This
    /// service has no row-level security — the tenant bound into each query is
    /// the whole of it — so a foreign id must read as absent rather than
    /// forbidden, matching every other route here.
    pub async fn set_courier_active(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        active: bool,
        actor_user_id: Uuid,
    ) -> anyhow::Result<bool> {
        self.couriers.set_active(tenant_id, courier_id, active, actor_user_id).await
    }

    /// Take back every still-open offer for one job: the offering product says
    /// the job is gone (OmniDeliv: every restaurant refused). Only `offered`
    /// rows move; a courier who already claimed the job is not touched, so the
    /// product must handle a claim that raced the withdrawal.
    ///
    /// Reuses the claim path's expiry with no winner: `Uuid::nil()` is never an
    /// assignment id. Returns how many offers were withdrawn.
    pub async fn withdraw_offers(
        &self,
        tenant_id: Uuid,
        product: &ProductKey,
        external_ref: Uuid,
    ) -> anyhow::Result<u64> {
        self.assignments.expire_other_offers(tenant_id, product, external_ref, Uuid::nil()).await
    }

    /// The job is over for whoever claimed it too (OmniDeliv: the order was
    /// cancelled). See `AssignmentRepository::release_uncollected_claims`.
    pub async fn release_claims(
        &self,
        tenant_id: Uuid,
        product: &ProductKey,
        external_ref: Uuid,
    ) -> anyhow::Result<u64> {
        self.assignments.release_uncollected_claims(tenant_id, product, external_ref).await
    }

    /// A courier starts or ends their shift.
    ///
    /// This is the write that `find_available_near` reads. Without it a courier
    /// stays on the `offline` that `register` gave them, the proximity search
    /// skips them forever, and every order fans out to nobody — which is
    /// exactly what the platform did until this existed.
    ///
    /// Only the flag moves. Nothing here touches a live assignment: going off
    /// duty mid-job must not abandon the parcel a courier is carrying, and the
    /// supply query asks the `claimed` unique index directly rather than
    /// trusting this column, so a courier holding a job is excluded whatever it
    /// says.
    ///
    /// A deactivated courier can still flip their own flag and still will not
    /// be dispatched — `is_dispatchable` requires `is_active`, which belongs to
    /// whoever deactivated them, not to the courier.
    ///
    /// Returns `false` when the caller holds no courier row in this tenant, so
    /// the route can answer 404 without confirming whether an id exists — the
    /// same shape as `claim` and `offers_for_user`.
    pub async fn set_availability(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        available: bool,
    ) -> anyhow::Result<bool> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            return Ok(false);
        };

        let status = if available { CourierStatus::Available } else { CourierStatus::Offline };
        self.couriers.set_status(tenant_id, courier.id, status).await
    }

    /// A courier accepts an offer. Returns `false` when another courier got
    /// there first — the caller should show "already taken", not an error.
    ///
    /// `user_id` is the authenticated caller, and the offer must have been made
    /// to *them*. Without that check any authenticated user in the tenant could
    /// claim any courier's offer just by naming its id — the ids are handed to
    /// the dispatching product, so they are not secret.
    pub async fn claim(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<bool> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            return Ok(false);
        };
        if !courier.is_active {
            return Ok(false);
        }
        match self.assignments.find_by_id(tenant_id, assignment_id).await? {
            // Same answer as losing the race, deliberately: a caller probing
            // ids should not be able to tell "not yours" from "already taken".
            Some(a) if a.courier_id != courier.id => return Ok(false),
            None => return Ok(false),
            Some(_) => {}
        }

        match self.assignments.try_claim(tenant_id, assignment_id).await? {
            ClaimOutcome::Lost => Ok(false),
            ClaimOutcome::Won => {
                if let Some(a) = self.assignments.find_by_id(tenant_id, assignment_id).await? {
                    // Retire the same job's offers to everyone else. Best
                    // effort: the claim has already succeeded and the courier
                    // is on their way, so a failure here must not turn a won
                    // job into an error. The cost of missing it is a stale row
                    // in somebody's inbox, which is what this fixes rather than
                    // something it may create.
                    if let Err(e) = self
                        .assignments
                        .expire_other_offers(tenant_id, &a.product, a.external_ref, a.id)
                        .await
                    {
                        tracing::warn!(err = %e, job = %a.external_ref,
                            "could not expire the losing offers for this job");
                    }

                    self.emit(CourierEvent::Assigned {
                        tenant_id,
                        product: a.product.as_str().to_string(),
                        external_ref: a.external_ref,
                        courier_id: a.courier_id,
                        assignment_id: a.id,
                        // The caller *is* the courier — the ownership check
                        // above refused anyone else before the CAS ran.
                        courier_user_id: Some(user_id),
                    })
                    .await;
                }
                Ok(true)
            }
        }
    }

    /// The courier is at a stop.
    ///
    /// Published, never persisted: it changes no assignment state, and a
    /// milestone that only informs does not need a row. Gated on a live claim
    /// like `mark_collected` — being *offered* a job is not carrying it.
    pub async fn mark_arrived(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
        stop_ref: Uuid,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<bool> {
        let Some(a) = self.assignment_for_courier(tenant_id, user_id, assignment_id).await? else {
            return Ok(false);
        };
        if a.status != AssignmentStatus::Claimed {
            return Ok(false);
        }

        self.emit(CourierEvent::Arrived {
            tenant_id,
            product: a.product.as_str().to_string(),
            external_ref: a.external_ref,
            courier_id: a.courier_id,
            stop_ref,
            device_timestamp,
        })
        .await;
        Ok(true)
    }

    /// A courier reports that this job cannot be completed.
    ///
    /// Records and publishes. Deliberately changes no assignment status and
    /// credits no ledger — see D1/D2/D3, decided 2026-08-30. The goods are
    /// still with the courier and the money question is open; both are settled
    /// when ops resolves the exception, not here. A `raise_exception` that
    /// completed the assignment would pay a courier for a delivery that did not
    /// happen, and strand a prepaid customer's money with no path back.
    ///
    /// Returns false when the job is not this courier's, or is not `Claimed` —
    /// the same shape `mark_arrived` uses, which the handler turns into a 404.
    #[allow(clippy::too_many_arguments)]
    pub async fn raise_exception(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
        reason: ExceptionReason,
        note: Option<String>,
        goods_disposition: Option<String>,
        capture: Option<(f64, f64)>,
        client_ref: Uuid,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<bool> {
        let Some(a) = self.assignment_for_courier(tenant_id, user_id, assignment_id).await? else {
            return Ok(false);
        };
        // Being offered a job is not carrying it, and a completed job has
        // already ended. Only a claimed job can fail.
        if a.status != AssignmentStatus::Claimed {
            return Ok(false);
        }

        let e = AssignmentException::new(
            tenant_id, assignment_id, a.courier_id, reason,
            note, goods_disposition, capture, client_ref, device_timestamp,
        );

        // Persist before publishing. The row is the ops queue and the event is
        // a notification; a published exception with no row is a task nobody
        // can find once the topic's retention window closes.
        let fresh = self.exceptions.record(&e).await?;
        if !fresh {
            // The offline queue replaying a tap that already landed. Not an
            // error, and emphatically not a second event — ops would triage the
            // same failure twice.
            return Ok(true);
        }

        self.emit(CourierEvent::ExceptionRaised {
            tenant_id,
            product: a.product.as_str().to_string(),
            external_ref: a.external_ref,
            courier_id: a.courier_id,
            exception_id: e.id,
            reason: reason.as_str().to_string(),
            device_timestamp,
        })
        .await;
        Ok(true)
    }

    /// Ops raises the report a courier who has gone quiet will not.
    ///
    /// Like `raise_exception` it only records and publishes: the job still ends
    /// through `resolve_exception`. `None` when nobody in this tenant holds it.
    pub async fn report_unresponsive_courier(
        &self,
        tenant_id: Uuid,
        reported_by: Uuid,
        product: &str,
        external_ref: Uuid,
        note: Option<String>,
    ) -> anyhow::Result<Option<ReportedException>> {
        let report = self
            .exceptions
            .report(tenant_id, product, external_ref, note.as_deref(), reported_by)
            .await?;
        if let Some(r) = report.as_ref().filter(|r| r.created) {
            self.emit(CourierEvent::ExceptionRaised {
                tenant_id,
                product: product.to_string(),
                external_ref,
                courier_id: r.courier_id,
                exception_id: r.exception_id,
                reason: r.reason.clone(),
                device_timestamp: None,
            })
            .await;
        }
        Ok(report)
    }

    /// The ops queue: unresolved exceptions, oldest first.
    pub async fn open_exceptions(&self, tenant_id: Uuid, limit: i64)
        -> anyhow::Result<Vec<OpenException>> {
        self.exceptions.list_open(tenant_id, limit).await
    }

    /// Ops rules on a raised exception.
    ///
    /// `retry` closes the exception and nothing else: the assignment stays
    /// `Claimed`, no money moves. `failed` ends the assignment and pays the
    /// courier the attempt fee the product declared on the offer.
    ///
    /// The exception row and the assignment status change commit together in
    /// the repository. Money and the event come after, mirroring
    /// `mark_delivered`: credit first, so the product is never told a job is
    /// settled while the courier is unpaid.
    ///
    /// Replays are safe in both directions. The same resolution again changes
    /// no state; it re-runs the credit, which is idempotent, and publishes the
    /// event again. A publish that fails is retried by `republish_resolutions`.
    pub async fn resolve_exception(
        &self,
        tenant_id: Uuid,
        exception_id: Uuid,
        resolution: ExceptionResolution,
        note: Option<String>,
        resolved_by: Uuid,
    ) -> anyhow::Result<ResolveOutcome> {
        let outcome = self
            .exceptions
            .resolve(tenant_id, exception_id, resolution, note.as_deref(), resolved_by)
            .await?;

        match &outcome {
            ResolveOutcome::Resolved(r) | ResolveOutcome::Replayed(r) => {
                self.settle_resolution(r, resolution).await?;
            }
            ResolveOutcome::NotFound
            | ResolveOutcome::Conflict { .. }
            | ResolveOutcome::AssignmentNotClaimed => {}
        }
        Ok(outcome)
    }

    /// Fee first, then the event. Safe to repeat: the fee is paid once per job
    /// and the consuming product ignores a resolution it has already applied.
    async fn settle_resolution(
        &self,
        r: &ResolvedException,
        resolution: ExceptionResolution,
    ) -> anyhow::Result<bool> {
        let paid = resolution == ExceptionResolution::Failed
            && ExceptionReason::earns_attempt_fee(&r.reason);
        let fee = if paid { r.attempt_fee_cents } else { 0 };
        if fee > 0 {
            self.credit_attempt_fee(r, fee).await?;
        }
        let event = CourierEvent::ExceptionResolved {
            tenant_id: r.tenant_id,
            product: r.product.clone(),
            external_ref: r.external_ref,
            courier_id: r.courier_id,
            exception_id: r.exception_id,
            assignment_id: r.assignment_id,
            resolution: resolution.as_str().to_string(),
            reason: r.reason.clone(),
            attempt_fee_cents: fee,
        };
        if let Err(e) = self.events.publish(&event).await {
            tracing::error!(err = %e, ?event, "resolution publish failed — the republish sweep retries");
            return Ok(false);
        }
        if !self.events.delivers() {
            return Ok(false);
        }
        if let Err(e) = self.exceptions
            .mark_resolution_published(r.tenant_id, r.exception_id)
            .await
        {
            tracing::warn!(err = %e, exception_id = %r.exception_id,
                "resolution published but not marked — it will be sent again");
        }
        Ok(true)
    }

    /// Sends every resolution whose event never reached the broker. Returns how
    /// many were sent.
    pub async fn republish_resolutions(&self) -> anyhow::Result<usize> {
        if !self.events.delivers() {
            return Ok(0);
        }
        let mut sent = 0;
        for (r, resolution) in self.exceptions.list_unpublished_resolutions(100).await? {
            match self.settle_resolution(&r, resolution).await {
                Ok(true) => sent += 1,
                Ok(false) => {}
                Err(e) => tracing::error!(err = %e, exception_id = %r.exception_id,
                    "resolution not settled — the next sweep retries"),
            }
        }
        Ok(sent)
    }

    /// Pay the attempt fee once per job.
    ///
    /// Same shape as `credit_courier`, but asks the store about *this kind*:
    /// the any-kind guard there would let an unrelated entry for the job
    /// suppress the fee, and the unique index it backstops is per kind.
    async fn credit_attempt_fee(&self, r: &ResolvedException, fee_cents: i64) -> anyhow::Result<()> {
        if self
            .ledgers
            .entry_exists_for_job_kind(
                r.tenant_id, r.courier_id, CourierEntryKind::AttemptFee, r.external_ref,
            )
            .await?
        {
            return Ok(());
        }
        let period = current_period();
        let mut ledger = match self.ledgers.find_open(r.tenant_id, r.courier_id, &period).await? {
            Some(l) => l,
            None => CourierLedger::open(r.tenant_id, r.courier_id, period),
        };
        // Credit only. Nothing was collected at the door, so no COD debit.
        ledger.credit_attempt_fee(fee_cents, r.external_ref);
        self.ledgers.save(&ledger).await
    }

    /// A vendor's goods are in the bag.
    ///
    /// `user_id` is the authenticated caller and the assignment must be
    /// **theirs**. Assignment ids are handed to the dispatching product, so
    /// they are not secret; without this check any authenticated user in the
    /// tenant could report milestones against another courier's job. `claim`
    /// has had this since it was hardened — these two had not.
    pub async fn mark_collected(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
        vendor_id: Uuid,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<bool> {
        let Some(a) = self.assignment_for_courier(tenant_id, user_id, assignment_id).await? else {
            return Ok(false);
        };
        // Being offered a job is not carrying it. `offer_to_nearest` addresses
        // one job to several couriers and only the winner's row is claimed;
        // the losers keep a readable assignment id and must not be able to
        // report milestones against it.
        if a.status != AssignmentStatus::Claimed {
            return Ok(false);
        }

        // Only declared refs are stored, so a job that declared none records
        // nothing and is only published.
        if !a.pickup_refs.is_empty() {
            // A pickup the store refused is not one the courier can report. No
            // answer records it all the same: delivery asks again.
            if matches!(self.ask_product(&a).await, Ok(Some(o)) if o.refused_refs.contains(&vendor_id)) {
                return Ok(false);
            }
            if !self.assignments.record_collected(tenant_id, a.id, vendor_id).await? {
                return Ok(false);
            }
        }

        // Not `emit`: the product has to hear of a collection, so a failed
        // publish is an error the app's queue retries. A repeat publishes
        // again and the consumer ignores it.
        self.events
            .publish(&CourierEvent::Collected {
                tenant_id,
                product: a.product.as_str().to_string(),
                external_ref: a.external_ref,
                courier_id: a.courier_id,
                vendor_id,
                device_timestamp,
            })
            .await?;
        Ok(true)
    }

    /// The job is done. Completing the assignment frees the courier for the
    /// next one, which is why it is persisted rather than only published.
    ///
    /// The most consequential call on this service: it completes the
    /// assignment, credits the courier and debits the cash they are holding. So
    /// it is gated twice — `assignment_for_courier` proves the caller is the
    /// courier this job is addressed to, and the status check below proves they
    /// actually claimed it.
    pub async fn mark_delivered(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<DeliveryOutcome> {
        let Some(mut a) = self.assignment_for_courier(tenant_id, user_id, assignment_id).await? else {
            return Ok(DeliveryOutcome::NotFound);
        };

        // An at-least-once client retrying a delivery whose response was lost
        // has not made an error: the milestone already landed. Accept it
        // without re-completing, re-crediting or re-publishing — so the
        // duplicate stops here rather than relying on the consumer to absorb
        // it, and an offline queue is not told to park a milestone that
        // succeeded.
        // The exception is an earlier attempt that completed the job and then
        // failed to credit it: finish that here. The store credits a job once,
        // and `Delivered` is published by whichever attempt wrote the credit.
        if a.status == AssignmentStatus::Completed {
            if (a.trip_cents > 0 || a.tip_cents > 0 || a.cod_amount_cents > 0)
                && !self.ledgers
                    .entry_exists_for_job(a.tenant_id, a.courier_id, a.external_ref)
                    .await?
            {
                // The credit is still to be written, so it is gated as the
                // first attempt was.
                match self.check_delivery(&a).await {
                    Ok(cash) => a.cod_amount_cents = cash,
                    Err(refusal) => return Ok(refusal),
                }
            }
            if self.credit_courier(&a).await? {
                self.emit_delivered(&a, device_timestamp).await;
            }
            return Ok(DeliveryOutcome::Accepted);
        }
        // Being offered a job is not carrying it. `offer_to_nearest` addresses
        // one job to several couriers and only the winner's row is claimed; the
        // losers keep a readable assignment id, and without this they could
        // complete and be paid for a job they never took.
        if a.status != AssignmentStatus::Claimed {
            return Ok(DeliveryOutcome::NotFound);
        }

        // Before anything is written: a refusal here must leave no trace.
        match self.check_delivery(&a).await {
            Ok(cash) => a.cod_amount_cents = cash,
            Err(refusal) => return Ok(refusal),
        }

        // Conditional, not a whole-row save: the status read above may be
        // stale by now, since asking the product takes time.
        a.complete();
        let completed_at = a.completed_at.unwrap_or_else(chrono::Utc::now);
        if !self.assignments.complete_claimed(tenant_id, a.id, completed_at).await? {
            let status = self.assignments.find_by_id(tenant_id, a.id).await?.map(|a| a.status);
            return Ok(match status {
                Some(AssignmentStatus::Completed) => DeliveryOutcome::Accepted,
                _ => DeliveryOutcome::NotFound,
            });
        }

        // Credit before publishing. A failed credit surfaces as an error the
        // caller retries; publishing first would tell OmniDeliv the job is done
        // while the courier is unpaid, and nothing downstream would notice.
        //
        // The COD debit rides in the same call for the same reason: the cash is
        // in the courier's hand the moment the door closes, and a delivery
        // recorded without it would show them in credit for money they are
        // holding — which is what a payout run would then hand them again.
        self.credit_courier(&a).await?;
        self.emit_delivered(&a, device_timestamp).await;
        Ok(DeliveryOutcome::Accepted)
    }

    async fn emit_delivered(
        &self,
        a: &CourierAssignment,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) {
        self.emit(CourierEvent::Delivered {
            tenant_id: a.tenant_id,
            product: a.product.as_str().to_string(),
            external_ref: a.external_ref,
            courier_id: a.courier_id,
            device_timestamp,
        })
        .await;
    }

    /// Refuses a job with a declared pickup never reported collected, or with
    /// none collected that was supplied, and otherwise says how much cash to
    /// debit. The product is asked for any job with declared pickups or cash: a
    /// store may have refused since the offer, whatever the courier reported.
    async fn check_delivery(&self, a: &CourierAssignment) -> Result<i64, DeliveryOutcome> {
        let mut missing = a.missing_pickups();
        if a.pickup_refs.is_empty() && a.cod_amount_cents <= 0 {
            return Ok(a.cod_amount_cents);
        }

        let answer = self.ask_product(a).await?;
        match &answer {
            Some(answer) => missing.retain(|r| answer.pickup_refs.contains(r)),
            None if !missing.is_empty() => {
                tracing::error!(product = %a.product.as_str(), job = %a.external_ref,
                    "no pickup check for this product — treating uncollected pickups as outstanding");
            }
            None => {}
        }

        if !missing.is_empty() {
            return Err(DeliveryOutcome::PickupsOutstanding(missing));
        }
        let refused = answer.as_ref().map_or(&[][..], |o| &o.refused_refs);
        if !a.pickup_refs.is_empty() && a.collected_refs.iter().all(|r| refused.contains(r)) {
            return Err(DeliveryOutcome::NothingCollected);
        }
        Ok(cash_due(a, answer.as_ref()))
    }

    /// `None` for a product nobody can ask.
    async fn ask_product(
        &self,
        a: &CourierAssignment,
    ) -> Result<Option<Outstanding>, DeliveryOutcome> {
        let product = a.product.as_str();
        if !self.pickups.can_ask(product) {
            return Ok(None);
        }
        match self.pickups.outstanding(a.tenant_id, product, a.external_ref).await {
            Ok(answer) => Ok(Some(answer)),
            Err(e) => {
                tracing::error!(err = %e, %product, job = %a.external_ref,
                    "could not ask the product about this job — delivery deferred");
                Err(DeliveryOutcome::CheckUnavailable)
            }
        }
    }

    /// The assignment, if it is *addressed to* this courier — in any status.
    ///
    /// `None` covers all three refusals — not a courier, no such assignment,
    /// someone else's assignment — because the handler turns every one of them
    /// into the same 404. Distinguishing them would let a caller probe which
    /// assignment ids exist.
    ///
    /// Deliberately says nothing about status, and the name says so. Being
    /// *offered* a job is not holding it: `offer_to_nearest` addresses one job
    /// to `fanout` couriers and only the winner's row is ever claimed, so a
    /// check on identity alone passes for all of them. Each caller states the
    /// status it requires.
    async fn assignment_for_courier(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<Option<CourierAssignment>> {
        let Some(courier) = self.couriers.find_by_user(tenant_id, user_id).await? else {
            return Ok(None);
        };
        let Some(a) = self.assignments.find_by_id(tenant_id, assignment_id).await? else {
            return Ok(None);
        };
        if a.courier_id != courier.id {
            return Ok(None);
        }
        Ok(Some(a))
    }

    /// Credit the courier for a completed job.
    ///
    /// The amounts come from the assignment, which is where the offering
    /// product declared them — field-ops never computes pay, because that would
    /// mean a platform tier knowing every product's tariff.
    ///
    /// Returns whether this call wrote the credit: `false` when the job pays
    /// and collects nothing, or was already credited.
    async fn credit_courier(&self, a: &CourierAssignment) -> anyhow::Result<bool> {
        if a.trip_cents <= 0 && a.tip_cents <= 0 && a.cod_amount_cents <= 0 {
            return Ok(false);
        }

        let period = current_period();
        let mut ledger = match self
            .ledgers
            .find_open(a.tenant_id, a.courier_id, &period)
            .await?
        {
            Some(l) => l,
            None => CourierLedger::open(a.tenant_id, a.courier_id, period),
        };

        // Already credited — a retried delivery must not pay twice. Keyed on
        // the job rather than the assignment so a re-offer of the same job
        // cannot double-pay either.
        //
        // Asked of the *store*, not of `ledger.entries`. The ledger in hand is
        // only the current period's, and `current_period()` is the ISO week: an
        // offline queue retrying a lost response across the Sunday→Monday
        // boundary gets a fresh, empty ledger, and a guard that scanned only it
        // would find nothing and pay a second time — crediting the trip again
        // and re-debiting cash the courier already handed over.
        if self
            .ledgers
            .entry_exists_for_job(a.tenant_id, a.courier_id, a.external_ref)
            .await?
        {
            return Ok(false);
        }

        // Guarded rather than unconditional: a cash-only job with no trip pay
        // would otherwise append a zero-value earning, and a ledger full of
        // zero rows is harder to read than one without them.
        if a.trip_cents > 0 {
            ledger.credit_trip(a.trip_cents, 0, a.external_ref);
        }
        if a.tip_cents > 0 {
            ledger.credit_tip(a.tip_cents, a.external_ref);
        }
        // Negative. The courier now holds this much of the platform's money.
        if a.cod_amount_cents > 0 {
            ledger.record_cod_collected(a.cod_amount_cents, a.external_ref);
        }
        self.ledgers.save(&ledger).await?;
        Ok(true)
    }

    /// Fire-and-forget. The state change is already committed; failing it
    /// because the broker hiccupped would hand a claimed job to nobody. A
    /// missed event is recoverable by reconciliation — a lost claim is not.
    async fn emit(&self, event: CourierEvent) {
        if let Err(e) = self.events.publish(&event).await {
            tracing::error!(err = %e, ?event, "courier milestone publish failed");
        }
    }

    pub async fn record_position(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        courier_id: Uuid,
        lat: f64,
        lng: f64,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<bool> {
        // A position steers dispatch and customer tracking, so only its own
        // courier may write it. `false` covers "not a courier" and "not you"
        // alike, so the answer does not reveal which ids exist.
        let Some(courier) = self
            .couriers
            .find_by_user(tenant_id, user_id)
            .await?
            .filter(|c| c.id == courier_id)
        else {
            return Ok(false);
        };

        // The breadcrumb is the authoritative write; it must land first, and a
        // failure here fails the call. What follows is a cache refresh.
        let fix = CourierLocation::new(tenant_id, courier_id, lat, lng, device_timestamp);
        self.locations.record(&fix).await?;

        // Refresh the render cache on the courier row. This is NOT what supply
        // lookup reads — `find_available_near` joins courier_latest_locations,
        // because only the GiST index there can serve ST_DWithin. These columns
        // exist so a courier list renders without touching the time-series
        // table, and nothing dispatch-critical may depend on them.
        self.couriers.record_position(tenant_id, courier.id, lat, lng).await?;
        Ok(true)
    }

    /// `position_for_assignment`, gated on who is asking.
    ///
    /// The unguarded version below is capability-based: any valid tenant JWT
    /// plus the assignment UUID reads a live courier position. That was safe
    /// only while assignment ids never reached a client, and the OmniDeliv
    /// driver app is the first thing to put them in couriers' phones — at which
    /// point one courier who learns an id can follow another around the city.
    ///
    /// `None` for an unauthorized reader, identical to an unknown assignment
    /// and to a courier with no fix yet. All three are a 404, so the response
    /// cannot be used to learn which assignment ids exist.
    pub async fn position_for_assignment_as(
        &self,
        tenant_id: Uuid,
        reader: PositionReader,
        assignment_id: Uuid,
    ) -> anyhow::Result<Option<(Uuid, CourierLocation, Option<f64>)>> {
        if let PositionReader::Courier(user_id) = reader {
            // Addressed-to, not status-gated — unlike the milestone calls. The
            // position returned is the assignment's own courier's, so a courier
            // reading a stale offer of theirs learns only where they already
            // are. Requiring `Claimed` would buy nothing and would break a
            // legitimate read between claiming and the first GPS fix.
            if self
                .assignment_for_courier(tenant_id, user_id, assignment_id)
                .await?
                .is_none()
            {
                return Ok(None);
            }
        }
        self.position_for_assignment(tenant_id, assignment_id).await
    }

    /// Where the courier holding this assignment is, with enough recent history
    /// to smooth a speed.
    ///
    /// Keyed on the assignment rather than the courier so a caller never needs
    /// to hold a courier id. field-ops therefore stays product-agnostic — it is
    /// answering "where is the courier on this job", not "where is this person".
    ///
    /// `None` for an unknown assignment and `None` for a courier with no fix on
    /// record. Both are a 404 to the caller: distinguishing them would confirm
    /// that an assignment id is real to someone who guessed it.
    ///
    /// **Unauthorized.** Everything reaching this must have gone through
    /// `position_for_assignment_as`, which is why this stays private to the
    /// service rather than being called from a handler.
    async fn position_for_assignment(
        &self,
        tenant_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<Option<(Uuid, CourierLocation, Option<f64>)>> {
        const SMOOTHING_WINDOW: i64 = 5;

        let Some(a) = self.assignments.find_by_id(tenant_id, assignment_id).await? else {
            return Ok(None);
        };

        let recent = self
            .locations
            .recent(tenant_id, a.courier_id, SMOOTHING_WINDOW)
            .await?;

        let Some(latest) = recent.first().cloned() else {
            return Ok(None);
        };

        let smoothed = crate::domain::entities::smoothed_speed_kph(&recent);
        Ok(Some((a.courier_id, latest, smoothed)))
    }
}

/// ISO week, matching OmniDeliv's vendor payout period so the two ledgers can
/// be reconciled against the same calendar.
/// The ledger period. Public so callers rendering an empty ledger label it
/// the same way the credit path would have.
pub fn current_period() -> String {
    use chrono::Datelike;
    let iso = chrono::Utc::now().iso_week();
    format!("{}-W{:02}", iso.year(), iso.week())
}

#[cfg(test)]
mod pay_bounds_tests {
    use super::PayBounds;

    fn bounds() -> PayBounds { PayBounds::default() }

    /// The bug this exists for: cents read as pesos. ₱58.00 declared as 58
    /// would pay a courier 58 centavos.
    #[test]
    fn a_units_error_is_refused() {
        assert!(bounds().check(58, 0).is_err());
        assert!(bounds().check(5_800, 0).is_ok());
    }

    /// The other direction: a multiplication that ran twice, or a fat finger.
    #[test]
    fn an_absurd_amount_is_refused() {
        assert!(bounds().check(5_800 * 5_800, 0).is_err());
        assert!(bounds().check(0, 900_000).is_err());
    }

    /// Zero is not "below the floor" — it means the product settles courier pay
    /// somewhere else, and forcing a floor there would have field-ops credit
    /// money nobody intended to move.
    #[test]
    fn declaring_no_pay_is_allowed() {
        assert!(bounds().check(0, 0).is_ok());
    }

    #[test]
    fn negative_pay_is_refused() {
        assert!(bounds().check(-1, 0).is_err());
        assert!(bounds().check(5_800, -1).is_err());
    }

    /// A generous tip on a cheap trip is ordinary and must pass — the ceiling
    /// is there for bugs, not for unusual customers.
    #[test]
    fn a_large_but_plausible_tip_passes() {
        assert!(bounds().check(5_800, 20_000).is_ok());
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Claim authorization
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod claim_authorization {
    use super::*;
    use crate::domain::entities::{AssignmentStatus, Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(1);

    struct Couriers {
        /// user_id -> courier
        by_user: Vec<(Uuid, Courier)>,
    }

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Assignments {
        rows:      Mutex<Vec<CourierAssignment>>,
        /// Every id try_claim was actually asked to swap. The assertion that
        /// matters: an unauthorized caller must not even reach the CAS.
        attempted: Mutex<Vec<Uuid>>,
    }

    #[async_trait::async_trait]
    impl AssignmentRepository for Assignments {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, id: Uuid) -> anyhow::Result<ClaimOutcome> {
            self.attempted.lock().unwrap().push(id);
            let mut rows = self.rows.lock().unwrap();
            match rows.iter_mut().find(|a| a.id == id && a.status == AssignmentStatus::Offered) {
                Some(a) => { a.status = AssignmentStatus::Claimed; Ok(ClaimOutcome::Won) }
                None => Ok(ClaimOutcome::Lost),
            }
        }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(self.rows.lock().unwrap().iter().find(|a| a.id == id).cloned())
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, courier_id: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> {
            Ok(self.rows.lock().unwrap().iter()
                .filter(|a| a.courier_id == courier_id && a.status == AssignmentStatus::Offered)
                .cloned().collect())
        }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl crate::infrastructure::db::CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    fn courier() -> Courier {
        let mut c = Courier::new(TENANT, Uuid::new_v4(), "A".into(), "B".into(), "+63".into());
        c.set_active(true, Uuid::new_v4(), chrono::Utc::now());
        c
    }

    /// (service, assignment_id, owner_user, other_user, assignments)
    fn fixture() -> (DispatchService, Uuid, Uuid, Uuid, Arc<Assignments>) {
        let owner_user = Uuid::new_v4();
        let other_user = Uuid::new_v4();
        let owner = courier();
        let other = courier();

        let a = CourierAssignment::offer_with_earnings(
            TENANT, owner.id, ProductKey::new("omnideliv".to_string()),
            Uuid::new_v4(), 3_500, 0, 0,
        );
        let id = a.id;

        let assignments = Arc::new(Assignments::default());
        assignments.rows.lock().unwrap().push(a);

        let svc = DispatchService::new(
            Arc::new(Couriers { by_user: vec![(owner_user, owner), (other_user, other)] }),
            assignments.clone(),
            Arc::new(NoLocations),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        (svc, id, owner_user, other_user, assignments)
    }

    #[tokio::test]
    async fn the_courier_the_offer_was_made_to_can_claim_it() {
        let (svc, id, owner, _, _) = fixture();
        assert!(svc.claim(TENANT, owner, id).await.unwrap());
    }

    /// The offer ids are handed to the dispatching product, so they are not
    /// secret. Another courier naming one must not be able to take the job.
    #[tokio::test]
    async fn another_courier_cannot_claim_someone_elses_offer() {
        let (svc, id, _, other, assignments) = fixture();

        assert!(!svc.claim(TENANT, other, id).await.unwrap());
        assert!(
            assignments.attempted.lock().unwrap().is_empty(),
            "an unauthorized claim must be refused before the CAS, not by it"
        );
    }

    /// Same answer as losing the race, on purpose: a caller probing ids should
    /// not be able to tell "not yours" from "already taken".
    #[tokio::test]
    async fn a_user_who_is_not_a_courier_is_refused() {
        let (svc, id, _, _, _) = fixture();
        assert!(!svc.claim(TENANT, Uuid::new_v4(), id).await.unwrap());
    }

    /// An offer made before a suspension must not outlive it.
    #[tokio::test]
    async fn an_inactive_courier_can_neither_see_nor_claim_an_open_offer() {
        let owner_user = Uuid::new_v4();
        let mut owner = courier();
        owner.set_active(false, Uuid::new_v4(), chrono::Utc::now());
        let a = CourierAssignment::offer_with_earnings(
            TENANT, owner.id, ProductKey::new("omnideliv".to_string()),
            Uuid::new_v4(), 3_500, 0, 0,
        );
        let id = a.id;
        let assignments = Arc::new(Assignments::default());
        assignments.rows.lock().unwrap().push(a);
        let svc = DispatchService::new(
            Arc::new(Couriers { by_user: vec![(owner_user, owner)] }),
            assignments.clone(),
            Arc::new(NoLocations),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );

        assert!(svc.offers_for_user(TENANT, owner_user).await.unwrap().is_empty());
        assert!(!svc.claim(TENANT, owner_user, id).await.unwrap());
        assert!(assignments.attempted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn offers_are_listed_only_for_the_courier_they_belong_to() {
        let (svc, id, owner, other, _) = fixture();

        let mine = svc.offers_for_user(TENANT, owner).await.unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].id, id);
        assert_eq!(mine[0].trip_cents, 3_500, "pay is on the list so the courier can decide");

        assert!(svc.offers_for_user(TENANT, other).await.unwrap().is_empty());
        assert!(svc.offers_for_user(TENANT, Uuid::new_v4()).await.unwrap().is_empty(),
                "a non-courier gets an empty list, not an error");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Payout rules
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod payout_rules {
    use super::*;
    use crate::domain::entities::{Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const PERIOD: &str = "2026-W32";
    const TENANT: Uuid = Uuid::from_u128(1);

    struct Ledgers(Mutex<Vec<CourierLedger>>);

    #[async_trait::async_trait]
    impl CourierLedgerRepository for Ledgers {
        async fn find_open(&self, _: Uuid, courier_id: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> {
            Ok(self.0.lock().unwrap().iter().find(|l| l.courier_id == courier_id).cloned())
        }
        async fn save(&self, l: &CourierLedger) -> anyhow::Result<()> {
            let mut v = self.0.lock().unwrap();
            if let Some(slot) = v.iter_mut().find(|x| x.id == l.id) { *slot = l.clone(); }
            Ok(())
        }
        async fn cash_held_by_courier(&self, tenant: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> {
            let mut held = std::collections::HashMap::new();
            for l in self.0.lock().unwrap().iter().filter(|l| l.tenant_id == tenant) {
                if l.cash_held_cents() > 0 {
                    *held.entry(l.courier_id).or_insert(0) += l.cash_held_cents();
                }
            }
            Ok(held)
        }
        async fn find_all_open(&self, tenant: Uuid, period: &str) -> anyhow::Result<Vec<CourierLedger>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|l| l.tenant_id == tenant && l.period == period).cloned().collect())
        }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    struct NoCouriers;
    #[async_trait::async_trait]
    impl CourierRepository for NoCouriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<Courier>> { Ok(None) }
        async fn find_by_user(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<Courier>> { Ok(None) }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }
    struct NoLoc;
    #[async_trait::async_trait]
    impl LocationRepository for NoLoc {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }
    struct NoAssign;
    #[async_trait::async_trait]
    impl AssignmentRepository for NoAssign {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> { Ok(ClaimOutcome::Lost) }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierAssignment>> { Ok(None) }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    fn svc(ledgers: Arc<Ledgers>) -> DispatchService {
        DispatchService::new(
            Arc::new(NoCouriers), Arc::new(NoAssign), Arc::new(NoLoc), ledgers,
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        )
    }

    fn ledger_owed(amount: i64) -> CourierLedger {
        let mut l = CourierLedger::open(TENANT, Uuid::new_v4(), PERIOD.into());
        l.credit_trip(amount, 1, Uuid::new_v4());
        l
    }

    #[tokio::test]
    async fn a_courier_who_is_owed_money_gets_paid_and_lands_at_zero() {
        let ledgers = Arc::new(Ledgers(Mutex::new(vec![ledger_owed(3_500)])));
        let run = svc(ledgers.clone()).run_payout(TENANT, PERIOD, "b1").await.unwrap();

        assert_eq!(run.paid.len(), 1);
        assert_eq!(run.paid_cents, 3_500);
        assert_eq!(ledgers.0.lock().unwrap()[0].balance_cents, 0,
                   "a paid ledger is square, not still owing");
    }

    /// The rule that protects real money. A courier can be in credit overall
    /// and still be holding our cash — earn 5000, collect 3000, balance 2000.
    /// Paying that 2000 before the 3000 comes back leaves the platform down
    /// 3000 with nothing to reconcile against.
    #[tokio::test]
    async fn a_courier_still_holding_cash_is_not_paid_even_when_in_credit() {
        let mut l = ledger_owed(5_000);
        l.record_cod_collected(3_000, Uuid::new_v4());
        assert_eq!(l.balance_cents, 2_000, "precondition: in credit overall");

        let ledgers = Arc::new(Ledgers(Mutex::new(vec![l])));
        let run = svc(ledgers.clone()).run_payout(TENANT, PERIOD, "b1").await.unwrap();

        assert!(run.paid.is_empty(), "must not pay while our cash is out");
        assert_eq!(run.skipped_holding_cash, vec![(ledgers.0.lock().unwrap()[0].courier_id, 3_000)]);
        assert_eq!(ledgers.0.lock().unwrap()[0].balance_cents, 2_000, "untouched");
    }

    /// Ledgers are per week; cash held is not.
    #[tokio::test]
    async fn cash_held_from_an_earlier_week_holds_this_weeks_payout() {
        let paying = ledger_owed(5_000);
        let courier = paying.courier_id;
        let mut earlier = CourierLedger::open(TENANT, courier, "2026-W01".into());
        earlier.record_cod_collected(700, Uuid::new_v4());
        let ledgers = Arc::new(Ledgers(Mutex::new(vec![earlier, paying])));
        let s = svc(ledgers.clone());

        let preview = s.preview_payout(TENANT, PERIOD).await.unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].2, PayoutDisposition::HoldingCash(700));
        assert_eq!(preview[0].1, 700);

        let run = s.run_payout(TENANT, PERIOD, "b1").await.unwrap();
        assert!(run.paid.is_empty());
        assert_eq!(run.skipped_holding_cash, vec![(courier, 700)]);

        ledgers.0.lock().unwrap()[0].record_cod_remitted(700, None);
        let after = s.run_payout(TENANT, PERIOD, "b2").await.unwrap();
        assert_eq!(after.paid, vec![(courier, 5_000)], "only the chosen week's balance");
    }

    /// A negative balance means the courier owes us. "Paying" it would be a
    /// second transfer in the wrong direction.
    #[tokio::test]
    async fn a_courier_in_debt_is_never_paid() {
        let mut l = ledger_owed(1_000);
        l.record_cod_collected(9_000, Uuid::new_v4());
        l.record_cod_remitted(9_000, None);
        l.adjust(-5_000, "damages".into());
        assert!(l.balance_cents < 0);

        let ledgers = Arc::new(Ledgers(Mutex::new(vec![l])));
        let run = svc(ledgers).run_payout(TENANT, PERIOD, "b1").await.unwrap();

        assert!(run.paid.is_empty());
        assert_eq!(run.skipped_nothing_owed.len(), 1);
    }

    /// Running twice must not pay twice — the first run leaves a zero balance,
    /// which the second reads as nothing owed.
    #[tokio::test]
    async fn a_second_run_pays_nothing_more() {
        let ledgers = Arc::new(Ledgers(Mutex::new(vec![ledger_owed(3_500)])));
        let s = svc(ledgers.clone());

        let first  = s.run_payout(TENANT, PERIOD, "b1").await.unwrap();
        let second = s.run_payout(TENANT, PERIOD, "b2").await.unwrap();

        assert_eq!(first.paid_cents, 3_500);
        assert_eq!(second.paid_cents, 0, "a repeated run must not pay again");
        assert_eq!(ledgers.0.lock().unwrap()[0].balance_cents, 0);
    }

    /// Once the cash comes back, the same courier is paid on the next run.
    #[tokio::test]
    async fn remitting_unblocks_the_next_payout() {
        let mut l = ledger_owed(5_000);
        l.record_cod_collected(3_000, Uuid::new_v4());
        let ledgers = Arc::new(Ledgers(Mutex::new(vec![l])));
        let s = svc(ledgers.clone());

        assert!(s.run_payout(TENANT, PERIOD, "b1").await.unwrap().paid.is_empty());

        ledgers.0.lock().unwrap()[0].record_cod_remitted(3_000, None);
        let after = s.run_payout(TENANT, PERIOD, "b2").await.unwrap();

        assert_eq!(after.paid_cents, 5_000, "the full earning, once we have our cash back");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Assignment → courier position lookup
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod position_lookup {
    use super::*;

    // ── Reader authorization ─────────────────────────────────────────────
    //
    // The route was capability-based: any valid tenant JWT plus the assignment
    // UUID read a live courier position. Safe only while ids never reached a
    // client, which the driver app ends.

    /// A courier with a fix on record. `position_for_assignment` reads
    /// `recent()` rather than `latest()` — it needs a short history to smooth a
    /// speed — so a mock that only answers `latest` reports "no position" and
    /// makes an authorization test pass for the wrong reason.
    struct HeldFix;
    #[async_trait::async_trait]
    impl LocationRepository for HeldFix {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, tenant_id: Uuid, courier_id: Uuid)
            -> anyhow::Result<Option<CourierLocation>> {
            Ok(Some(CourierLocation::new(tenant_id, courier_id, 14.5547, 121.0244, None)))
        }
        async fn recent(&self, tenant_id: Uuid, courier_id: Uuid, _: i64)
            -> anyhow::Result<Vec<CourierLocation>> {
            Ok(vec![CourierLocation::new(tenant_id, courier_id, 14.5547, 121.0244, None)])
        }
    }

    struct TwoCouriers { by_user: Vec<(Uuid, Courier)> }
    #[async_trait::async_trait]
    impl CourierRepository for TwoCouriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    /// (service, assignment_id, holder_user, other_user)
    fn reader_fixture() -> (DispatchService, Uuid, Uuid, Uuid) {
        let holder_user = Uuid::new_v4();
        let other_user  = Uuid::new_v4();
        let holder = Courier::new(TENANT, holder_user, "A".into(), "B".into(), "+63".into());
        let other  = Courier::new(TENANT, other_user,  "C".into(), "D".into(), "+63".into());

        let mut a = CourierAssignment::offer_with_earnings(
            TENANT, holder.id, ProductKey::new("omnideliv".to_string()),
            Uuid::new_v4(), 3_500, 0, 0,
        );
        a.status = crate::domain::entities::AssignmentStatus::Claimed;
        let id = a.id;

        let assignments = Arc::new(Assignments::default());
        assignments.0.lock().unwrap().push(a);

        let svc = DispatchService::new(
            Arc::new(TwoCouriers { by_user: vec![(holder_user, holder), (other_user, other)] }),
            assignments,
            Arc::new(HeldFix),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        (svc, id, holder_user, other_user)
    }

    #[tokio::test]
    async fn the_courier_the_assignment_is_addressed_to_can_read_the_position() {
        let (svc, id, holder, _) = reader_fixture();
        let seen = svc
            .position_for_assignment_as(TENANT, PositionReader::Courier(holder), id)
            .await
            .unwrap();
        assert!(seen.is_some());
    }

    /// The leak this closes. Without it, one courier who learns an assignment
    /// id can follow another courier around the city.
    #[tokio::test]
    async fn a_courier_cannot_read_another_couriers_position() {
        let (svc, id, _, other) = reader_fixture();
        let seen = svc
            .position_for_assignment_as(TENANT, PositionReader::Courier(other), id)
            .await
            .unwrap();
        assert!(seen.is_none(), "a courier the job is not addressed to gets nothing");
    }

    /// omnideliv renders customer tracking and is not a courier; its minted
    /// token carries the permission instead.
    #[tokio::test]
    async fn the_product_service_can_read_any_assignment_in_its_tenant() {
        let (svc, id, _, _) = reader_fixture();
        let seen = svc
            .position_for_assignment_as(TENANT, PositionReader::Service, id)
            .await
            .unwrap();
        assert!(seen.is_some());
    }

    /// Indistinguishable from "not yours": a caller must not be able to use the
    /// response to learn which assignment ids are real.
    #[tokio::test]
    async fn an_unknown_assignment_reads_the_same_as_a_forbidden_one() {
        let (svc, _, holder, _) = reader_fixture();
        let seen = svc
            .position_for_assignment_as(TENANT, PositionReader::Courier(holder), Uuid::new_v4())
            .await
            .unwrap();
        assert!(seen.is_none());
    }
    use crate::domain::entities::{Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(1);

    struct NoCouriers;
    #[async_trait::async_trait]
    impl CourierRepository for NoCouriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<Courier>> { Ok(None) }
        async fn find_by_user(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<Courier>> { Ok(None) }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    #[derive(Default)]
    struct Assignments(Mutex<Vec<CourierAssignment>>);
    #[async_trait::async_trait]
    impl AssignmentRepository for Assignments {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> { Ok(ClaimOutcome::Lost) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(self.0.lock().unwrap().iter().find(|a| a.id == id).cloned())
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    /// Empty for every courier — the "no fix on record" case.
    struct NoFixes;
    #[async_trait::async_trait]
    impl LocationRepository for NoFixes {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    /// A fixed, caller-supplied newest-first list for any courier — enough to
    /// prove the method hands back `recent()`'s first element verbatim rather
    /// than recomputing anything of its own.
    struct WithFixes(Vec<CourierLocation>);
    #[async_trait::async_trait]
    impl LocationRepository for WithFixes {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> {
            Ok(self.0.first().cloned())
        }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> {
            Ok(self.0.clone())
        }
    }

    fn assignment() -> CourierAssignment {
        CourierAssignment::offer_with_earnings(
            TENANT, Uuid::new_v4(), ProductKey::new("omnideliv".to_string()),
            Uuid::new_v4(), 3_500, 0, 0,
        )
    }

    fn fix(courier_id: Uuid) -> CourierLocation {
        CourierLocation::new(TENANT, courier_id, 14.5995, 120.9842, None)
    }

    fn svc(assignments: Arc<Assignments>, locations: Arc<dyn LocationRepository>) -> DispatchService {
        DispatchService::new(
            Arc::new(NoCouriers), assignments, locations, Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        )
    }

    /// A guessed id must read exactly like an unknown one — see the doc comment
    /// on `position_for_assignment` for why that is deliberate.
    #[tokio::test]
    async fn an_unknown_assignment_id_is_none() {
        let svc = svc(Arc::new(Assignments::default()), Arc::new(NoFixes));
        assert!(svc.position_for_assignment(TENANT, Uuid::new_v4()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_known_assignment_whose_courier_has_no_fix_is_none() {
        let a = assignment();
        let assignments = Arc::new(Assignments::default());
        assignments.0.lock().unwrap().push(a.clone());

        let svc = svc(assignments, Arc::new(NoFixes));
        assert!(svc.position_for_assignment(TENANT, a.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_known_assignment_resolves_to_its_couriers_newest_fix() {
        let a = assignment();
        let assignments = Arc::new(Assignments::default());
        assignments.0.lock().unwrap().push(a.clone());

        let newest = fix(a.courier_id);
        let older = fix(a.courier_id);
        let locations: Arc<dyn LocationRepository> = Arc::new(WithFixes(vec![newest.clone(), older]));

        let (courier_id, loc, _) = svc(assignments, locations)
            .position_for_assignment(TENANT, a.id)
            .await
            .unwrap()
            .expect("a known assignment with fixes on record must resolve");

        assert_eq!(courier_id, a.courier_id, "must be the assignment's courier, never trusted from elsewhere");
        assert_eq!(loc.id, newest.id, "must be recent()'s first element — the newest fix");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Milestone authorization
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod milestone_authorization {
    use super::*;
    use crate::infrastructure::pickup_check::{Outstanding, PickupCheck};
    use crate::domain::entities::{AssignmentStatus, Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(1);

    struct Couriers { by_user: Vec<(Uuid, Courier)> }

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Assignments { rows: Mutex<Vec<CourierAssignment>> }

    #[async_trait::async_trait]
    impl AssignmentRepository for Assignments {
        async fn save(&self, a: &CourierAssignment) -> anyhow::Result<()> {
            let mut rows = self.rows.lock().unwrap();
            if let Some(row) = rows.iter_mut().find(|r| r.id == a.id) { *row = a.clone(); }
            Ok(())
        }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> {
            Ok(ClaimOutcome::Lost)
        }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(self.rows.lock().unwrap().iter().find(|a| a.id == id).cloned())
        }
        async fn complete_claimed(&self, tenant: Uuid, id: Uuid, at: chrono::DateTime<chrono::Utc>)
            -> anyhow::Result<bool> {
            let mut rows = self.rows.lock().unwrap();
            let Some(a) = rows.iter_mut().find(|a| {
                a.tenant_id == tenant && a.id == id && a.status == AssignmentStatus::Claimed
            }) else {
                return Ok(false);
            };
            a.status = AssignmentStatus::Completed;
            a.completed_at = Some(at);
            Ok(true)
        }
        async fn record_collected(&self, tenant: Uuid, id: Uuid, pickup: Uuid) -> anyhow::Result<bool> {
            let mut rows = self.rows.lock().unwrap();
            let Some(a) = rows.iter_mut().find(|a| {
                a.tenant_id == tenant && a.id == id && a.status == AssignmentStatus::Claimed
            }) else {
                return Ok(false);
            };
            if !a.pickup_refs.contains(&pickup) {
                return Ok(false);
            }
            if !a.collected_refs.contains(&pickup) {
                a.collected_refs.push(pickup);
            }
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    /// Records every entry written, so a test can assert nobody was paid.
    #[derive(Default)]
    struct RecordingLedgers {
        saved: Mutex<Vec<CourierLedger>>,
        fail_next: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl crate::infrastructure::db::CourierLedgerRepository for RecordingLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, ledger: &CourierLedger) -> anyhow::Result<()> {
            if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("ledger write failed")
            }
            self.saved.lock().unwrap().push(ledger.clone());
            Ok(())
        }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, courier: Uuid, job: Uuid) -> anyhow::Result<bool> {
            Ok(self.saved.lock().unwrap().iter()
                .filter(|l| l.courier_id == courier)
                .flat_map(|l| l.entries.iter())
                .any(|e| e.external_ref == Some(job)))
        }
        async fn entry_exists_for_job_kind(&self, _: Uuid, courier: Uuid,
                kind: crate::domain::entities::CourierEntryKind, job: Uuid) -> anyhow::Result<bool> {
            Ok(self.saved.lock().unwrap().iter()
                .filter(|l| l.courier_id == courier)
                .flat_map(|l| l.entries.iter())
                .any(|e| e.kind == kind && e.external_ref == Some(job)))
        }
    }

    /// Records which milestones reached the broker.
    #[derive(Default)]
    struct RecordingEvents {
        emitted: Mutex<Vec<&'static str>>,
        /// `(tenant, user, jurisdiction)` for each `driver.registered`.
        registered: Mutex<Vec<(Uuid, Uuid, String)>>,
        /// Full `ExceptionResolved` payloads, for asserting the wire fields.
        resolved: Mutex<Vec<CourierEvent>>,
        broker_down: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl crate::infrastructure::messaging::CourierEvents for RecordingEvents {
        async fn publish(&self, e: &CourierEvent) -> anyhow::Result<()> {
            if self.broker_down.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("broker unreachable")
            }
            self.emitted.lock().unwrap().push(match e {
                CourierEvent::Assigned  { .. } => "assigned",
                CourierEvent::Arrived   { .. } => "arrived",
                CourierEvent::Collected { .. } => "collected",
                CourierEvent::Delivered { .. } => "delivered",
                CourierEvent::ExceptionRaised { .. } => "exception_raised",
                CourierEvent::ExceptionResolved { .. } => {
                    self.resolved.lock().unwrap().push(e.clone());
                    "exception_resolved"
                }
            });
            Ok(())
        }

        async fn publish_registered(&self, tenant: Uuid, user: Uuid, jurisdiction: &str)
            -> anyhow::Result<()> {
            self.registered.lock().unwrap().push((tenant, user, jurisdiction.to_owned()));
            Ok(())
        }
    }

    fn courier() -> Courier {
        Courier::new(TENANT, Uuid::new_v4(), "A".into(), "B".into(), "+63".into())
    }

    /// Records what was written, and enforces the same uniqueness the database
    /// index does, so the offline-replay behaviour is testable without Postgres.
    struct MemExceptions {
        rows: Mutex<Vec<AssignmentException>>,
        /// `resolve` writes the exception and the assignment together, as the
        /// real repository does in one transaction.
        assignments: Arc<Assignments>,
        published: Mutex<Vec<Uuid>>,
    }

    #[async_trait::async_trait]
    impl ExceptionRepository for MemExceptions {
        async fn mark_resolution_published(&self, _: Uuid, id: Uuid) -> anyhow::Result<()> {
            self.published.lock().unwrap().push(id);
            Ok(())
        }
        async fn list_unpublished_resolutions(&self, _: i64)
            -> anyhow::Result<Vec<(ResolvedException, ExceptionResolution)>> {
            let published = self.published.lock().unwrap().clone();
            let asg = self.assignments.rows.lock().unwrap();
            Ok(self.rows.lock().unwrap().iter()
                .filter(|e| e.resolved_at.is_some() && !published.contains(&e.id))
                .map(|e| {
                    let a = asg.iter().find(|a| a.id == e.assignment_id).expect("fk");
                    let resolution = if e.resolution.as_deref() == Some("failed") {
                        ExceptionResolution::Failed
                    } else {
                        ExceptionResolution::Retry
                    };
                    (ResolvedException {
                        tenant_id: e.tenant_id, exception_id: e.id, assignment_id: a.id,
                        courier_id: e.courier_id, product: a.product.as_str().to_string(),
                        external_ref: a.external_ref, reason: e.reason.as_str().to_string(),
                        attempt_fee_cents: a.attempt_fee_cents,
                    }, resolution)
                })
                .collect())
        }
        async fn report(&self, tenant_id: Uuid, product: &str, external_ref: Uuid,
                        note: Option<&str>, _: Uuid) -> anyhow::Result<Option<ReportedException>> {
            let mut g = self.rows.lock().unwrap();
            let asg = self.assignments.rows.lock().unwrap();
            let Some(a) = asg.iter().find(|a| {
                a.tenant_id == tenant_id && a.product.as_str() == product
                    && a.external_ref == external_ref && a.status == AssignmentStatus::Claimed
            }) else {
                return Ok(None);
            };
            if let Some(e) = g.iter().find(|e| e.assignment_id == a.id && e.resolved_at.is_none()) {
                return Ok(Some(ReportedException {
                    exception_id: e.id, courier_id: a.courier_id,
                    reason: e.reason.as_str().to_string(), created: false,
                }));
            }
            let e = AssignmentException::new(
                tenant_id, a.id, a.courier_id, ExceptionReason::CourierUnresponsive,
                note.map(str::to_string), None, None, Uuid::new_v4(), None,
            );
            g.push(e.clone());
            Ok(Some(ReportedException {
                exception_id: e.id, courier_id: a.courier_id,
                reason: e.reason.as_str().to_string(), created: true,
            }))
        }
        async fn record(&self, e: &AssignmentException) -> anyhow::Result<bool> {
            let mut g = self.rows.lock().unwrap();
            if g.iter().any(|x| x.assignment_id == e.assignment_id && x.client_ref == e.client_ref) {
                return Ok(false);
            }
            g.push(e.clone());
            Ok(true)
        }
        async fn list_open(&self, tenant_id: Uuid, _: i64)
            -> anyhow::Result<Vec<OpenException>> {
            Ok(self.rows.lock().unwrap().iter()
                .filter(|e| e.tenant_id == tenant_id && e.resolved_at.is_none())
                .map(|e| OpenException {
                    exception: e.clone(),
                    external_ref: Uuid::nil(),
                    product: String::new(),
                    courier_name: String::new(),
                })
                .collect())
        }
        async fn resolve(&self, tenant_id: Uuid, id: Uuid, resolution: ExceptionResolution,
                         _: Option<&str>, by: Uuid) -> anyhow::Result<ResolveOutcome> {
            let mut g = self.rows.lock().unwrap();
            let Some(e) = g.iter_mut().find(|e| e.tenant_id == tenant_id && e.id == id) else {
                return Ok(ResolveOutcome::NotFound);
            };
            let mut asg = self.assignments.rows.lock().unwrap();
            let a = asg.iter_mut().find(|a| a.id == e.assignment_id).expect("fk");
            let r = ResolvedException {
                tenant_id, exception_id: id, assignment_id: a.id, courier_id: e.courier_id,
                product: a.product.as_str().to_string(), external_ref: a.external_ref,
                reason: e.reason.as_str().to_string(), attempt_fee_cents: a.attempt_fee_cents,
            };
            if e.resolved_at.is_some() {
                return Ok(if e.resolution.as_deref() == Some(resolution.as_str()) {
                    ResolveOutcome::Replayed(r)
                } else {
                    ResolveOutcome::Conflict { existing: e.resolution.clone().unwrap_or_default() }
                });
            }
            if resolution == ExceptionResolution::Failed {
                if a.status != AssignmentStatus::Claimed {
                    return Ok(ResolveOutcome::AssignmentNotClaimed);
                }
                a.status = AssignmentStatus::Failed;
            }
            e.resolved_at = Some(chrono::Utc::now());
            e.resolved_by = Some(by);
            e.resolution = Some(resolution.as_str().to_string());
            Ok(ResolveOutcome::Resolved(r))
        }
    }

    /// One job, one courier it is addressed to, one who is not.
    ///
    /// A struct rather than a tuple because the status matters as much as the
    /// identity here, and a positional 8-tuple destructured eight ways is how a
    /// test ends up asserting against the wrong uuid.
    struct Fixture {
        svc:         DispatchService,
        assignment:  Uuid,
        /// The identity user the assignment is addressed to.
        holder:      Uuid,
        /// That user's *courier* id — a different uuid, which is the whole
        /// point of the two-hop lookup being tested.
        holder_courier: Uuid,
        other:       Uuid,
        assignments: Arc<Assignments>,
        ledgers:     Arc<RecordingLedgers>,
        events:      Arc<RecordingEvents>,
    }

    /// The normal case: the courier claimed the job and is working it.
    fn fixture() -> Fixture {
        let mut f = fixture_in(AssignmentStatus::Claimed);
        f.svc = f.svc.with_pickup_check(Arc::new(Product::default()));
        f
    }

    /// The same job in a chosen status.
    ///
    /// `Offered` is not hypothetical: `offer_to_nearest` addresses one job to
    /// `fanout` couriers and only the winner's row is ever claimed, so at any
    /// moment most assignments in this state are held by couriers who did not
    /// get the job and can still read their id from `/assignments/mine`.
    fn fixture_in(status: AssignmentStatus) -> Fixture {
        let holder_user = Uuid::new_v4();
        let other_user  = Uuid::new_v4();
        let holder = courier();
        let other  = courier();
        let holder_courier = holder.id;

        let mut a = CourierAssignment::offer_with_earnings(
            TENANT, holder.id, ProductKey::new("omnideliv".to_string()),
            Uuid::new_v4(), 3_500, 0, 38_900,
        );
        a.status = status;
        let id = a.id;

        let assignments = Arc::new(Assignments::default());
        assignments.rows.lock().unwrap().push(a);

        let ledgers = Arc::new(RecordingLedgers::default());
        let events  = Arc::new(RecordingEvents::default());
        let exceptions = Arc::new(MemExceptions {
            rows: Mutex::default(),
            assignments: assignments.clone(),
            published: Mutex::default(),
        });

        let svc = DispatchService::new(
            Arc::new(Couriers { by_user: vec![(holder_user, holder), (other_user, other)] }),
            assignments.clone(),
            Arc::new(NoLocations),
            ledgers.clone(),
            events.clone(),
            exceptions.clone(),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        Fixture {
            svc, assignment: id, holder: holder_user, holder_courier,
            other: other_user, assignments, ledgers, events,
        }
    }

    #[tokio::test]
    async fn the_holder_can_mark_collected() {
        let f = fixture();
        assert!(f.svc.mark_collected(TENANT, f.holder, f.assignment, Uuid::new_v4(), None)
                     .await.unwrap());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["collected"]);
    }

    #[tokio::test]
    async fn the_holder_can_mark_delivered_and_is_the_one_paid() {
        let f = fixture();
        assert!(f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap().accepted());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["delivered"]);

        let saved = f.ledgers.saved.lock().unwrap();
        assert_eq!(saved.len(), 1);
        // Identity and amount, not just a count. The count is 1 by construction
        // — `find_open` always returns `None` — so it would pass even if the
        // credit landed on the wrong courier or for the wrong sum.
        assert_eq!(saved[0].courier_id, f.holder_courier,
                   "the courier who did the job is the one credited");
        assert_eq!(saved[0].balance_cents, 3_500 - 38_900,
                   "earned 3500, now holding 38900 of the platform's cash");
    }

    /// The load-bearing guarantee of D2. If this fails, one tap from a phone
    /// has settled an assignment whose goods are still in the courier's bag —
    /// paying them for a delivery that did not happen, and stranding a prepaid
    /// customer's money with nothing left to resolve it against.
    #[tokio::test]
    async fn raising_an_exception_moves_no_status_and_no_money() {
        let f = fixture();

        assert!(f.svc.raise_exception(
            TENANT, f.holder, f.assignment, ExceptionReason::CannotPay,
            Some("no cash at the door".into()), None, None, Uuid::new_v4(), None,
        ).await.unwrap());

        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Claimed,
                   "the assignment is still the courier's to finish");
        assert!(f.ledgers.saved.lock().unwrap().is_empty(),
                "no money moves on a courier's report alone");
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_raised"]);
        assert_eq!(f.svc.open_exceptions(TENANT, 50).await.unwrap().len(), 1);
    }

    /// The courier app queues writes offline and replays them, so this endpoint
    /// WILL be called twice with one intent. A replay is one exception and one
    /// event — two would put the same failure in front of ops twice.
    #[tokio::test]
    async fn a_replayed_client_ref_records_once_and_emits_once() {
        let f = fixture();
        let client_ref = Uuid::new_v4();

        for _ in 0..3 {
            assert!(f.svc.raise_exception(
                TENANT, f.holder, f.assignment, ExceptionReason::CustomerUnreachable,
                None, None, None, client_ref, None,
            ).await.unwrap(), "a replay is success, not an error");
        }

        assert_eq!(f.svc.open_exceptions(TENANT, 50).await.unwrap().len(), 1);
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_raised"]);
    }

    /// Assignment ids are handed to the offering product, so they are not
    /// secret. Without the ownership check any authenticated user in the tenant
    /// could fail somebody else's job.
    #[tokio::test]
    async fn another_couriers_job_cannot_be_failed() {
        let f = fixture();

        assert!(!f.svc.raise_exception(
            TENANT, f.other, f.assignment, ExceptionReason::GoodsDamaged,
            None, None, None, Uuid::new_v4(), None,
        ).await.unwrap());

        assert!(f.svc.open_exceptions(TENANT, 50).await.unwrap().is_empty());
        assert!(f.events.emitted.lock().unwrap().is_empty());
    }

    /// Being offered a job is not carrying it. `offer_to_nearest` addresses one
    /// job to several couriers and only the winner's row is claimed; the losers
    /// keep a readable assignment id.
    #[tokio::test]
    async fn a_job_that_was_never_claimed_cannot_fail() {
        let f = fixture_in(AssignmentStatus::Offered);

        assert!(!f.svc.raise_exception(
            TENANT, f.holder, f.assignment, ExceptionReason::AddressUnreachable,
            None, None, None, Uuid::new_v4(), None,
        ).await.unwrap());

        assert!(f.svc.open_exceptions(TENANT, 50).await.unwrap().is_empty());
    }

    /// D4: the goods have to be accounted for somewhere, and until a return leg
    /// exists that somewhere is free text the courier wrote.
    #[tokio::test]
    async fn the_goods_disposition_is_kept_verbatim() {
        let f = fixture();
        f.svc.raise_exception(
            TENANT, f.holder, f.assignment, ExceptionReason::CustomerRefused,
            Some("refused at the door".into()),
            Some("left with the building concierge".into()),
            Some((14.5995, 120.9842)), Uuid::new_v4(), None,
        ).await.unwrap();

        let open = f.svc.open_exceptions(TENANT, 50).await.unwrap();
        assert_eq!(open[0].exception.goods_disposition.as_deref(), Some("left with the building concierge"));
        assert_eq!(open[0].exception.capture_lat, Some(14.5995));
    }

    /// The assignment ids are handed to the dispatching product, so they are
    /// not secret. Another courier naming one must not be able to collect
    /// against it.
    #[tokio::test]
    async fn another_courier_cannot_mark_collected() {
        let f = fixture();
        assert!(!f.svc.mark_collected(TENANT, f.other, f.assignment, Uuid::new_v4(), None)
                      .await.unwrap());
        assert!(f.events.emitted.lock().unwrap().is_empty(),
                "no milestone may reach the broker for a job the caller does not hold");
    }

    /// The one that moves money: `mark_delivered` completes the assignment,
    /// credits the courier ledger and debits COD.
    #[tokio::test]
    async fn another_courier_cannot_mark_delivered_or_trigger_a_credit() {
        let f = fixture();

        assert!(!f.svc.mark_delivered(TENANT, f.other, f.assignment, None).await.unwrap().accepted());
        assert!(f.events.emitted.lock().unwrap().is_empty());
        assert!(f.ledgers.saved.lock().unwrap().is_empty(),
                "an unauthorized delivery must not credit anyone");

        let rows = f.assignments.rows.lock().unwrap();
        assert_eq!(rows[0].status, AssignmentStatus::Claimed,
                   "the assignment must not be completed by a caller who does not hold it");
    }

    #[tokio::test]
    async fn a_user_who_is_not_a_courier_is_refused_both_milestones() {
        let f = fixture();
        let stranger = Uuid::new_v4();
        assert!(!f.svc.mark_collected(TENANT, stranger, f.assignment, Uuid::new_v4(), None)
                      .await.unwrap());
        assert!(!f.svc.mark_delivered(TENANT, stranger, f.assignment, None).await.unwrap().accepted());
    }

    /// The fan-out hole. `offer_to_nearest` addresses one job to five couriers,
    /// each row carrying the full `trip_cents`; `try_claim` flips only the
    /// winner's and nothing expires the rest. A loser keeps a readable
    /// assignment id, and identity alone does not distinguish them from the
    /// winner — so without the status gate they could complete a job they never
    /// took, be paid for it, and publish `Delivered`, which advances the
    /// customer's order while the real courier is still carrying it.
    #[tokio::test]
    async fn a_courier_who_only_received_an_offer_cannot_deliver_it() {
        let f = fixture_in(AssignmentStatus::Offered);

        assert!(!f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap().accepted());
        assert!(f.events.emitted.lock().unwrap().is_empty(),
                "an unclaimed job must not publish a delivery");
        assert!(f.ledgers.saved.lock().unwrap().is_empty(),
                "being offered a job is not doing it — nobody is paid");
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Offered,
                   "the offer must not be completed out from under the claim");
    }

    #[tokio::test]
    async fn a_courier_who_only_received_an_offer_cannot_mark_collected() {
        let f = fixture_in(AssignmentStatus::Offered);
        assert!(!f.svc.mark_collected(TENANT, f.holder, f.assignment, Uuid::new_v4(), None)
                      .await.unwrap());
        assert!(f.events.emitted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_holder_can_mark_arrived() {
        let f = fixture();
        assert!(f.svc.mark_arrived(TENANT, f.holder, f.assignment, Uuid::new_v4(), None)
                     .await.unwrap());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["arrived"]);
    }

    #[tokio::test]
    async fn another_courier_cannot_mark_arrived() {
        let f = fixture();
        assert!(!f.svc.mark_arrived(TENANT, f.other, f.assignment, Uuid::new_v4(), None)
                      .await.unwrap());
        assert!(f.events.emitted.lock().unwrap().is_empty());
    }

    /// Same fan-out rule as every other milestone.
    #[tokio::test]
    async fn a_courier_who_only_received_an_offer_cannot_mark_arrived() {
        let f = fixture_in(AssignmentStatus::Offered);
        assert!(!f.svc.mark_arrived(TENANT, f.holder, f.assignment, Uuid::new_v4(), None)
                      .await.unwrap());
        assert!(f.events.emitted.lock().unwrap().is_empty());
    }

    /// An at-least-once client — which the driver app's offline queue is —
    /// retries a delivery whose response was lost. That is not an error: the
    /// milestone already landed. It must be accepted without paying again, and
    /// the duplicate must not reach the broker.
    #[tokio::test]
    async fn redelivering_a_completed_job_is_accepted_without_paying_again() {
        let f = fixture();

        assert!(f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap().accepted());
        assert!(f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap().accepted(),
                "a retry reports success, so the queue does not park a milestone that landed");

        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1, "paid exactly once");
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["delivered"],
                   "the duplicate stops here rather than relying on the consumer to absorb it");
    }

    // ---- Phase 2: ops resolves an exception --------------------------------

    /// Raise one exception on the fixture's claimed job and return its id,
    /// after declaring an attempt fee on the assignment.
    async fn raised(f: &Fixture, attempt_fee_cents: i64) -> Uuid {
        f.assignments.rows.lock().unwrap()[0].attempt_fee_cents = attempt_fee_cents;
        assert!(f.svc.raise_exception(
            TENANT, f.holder, f.assignment, ExceptionReason::CustomerUnreachable,
            None, None, None, Uuid::new_v4(), None,
        ).await.unwrap());
        f.events.emitted.lock().unwrap().clear();
        f.svc.open_exceptions(TENANT, 50).await.unwrap()[0].exception.id
    }

    const OPS: Uuid = Uuid::from_u128(99);

    // ---- Ops reports a courier who has gone quiet --------------------------

    /// The fixture's claimed job, reported by ops. Returns the report.
    async fn reported(f: &Fixture, attempt_fee_cents: i64) -> ReportedException {
        let job = {
            let mut rows = f.assignments.rows.lock().unwrap();
            rows[0].attempt_fee_cents = attempt_fee_cents;
            rows[0].external_ref
        };
        f.svc.report_unresponsive_courier(TENANT, OPS, "omnideliv", job, None)
            .await.unwrap().expect("a claimed job")
    }

    #[tokio::test]
    async fn a_report_publishes_once_and_moves_no_status_and_no_money() {
        let f = fixture();

        let first = reported(&f, 1_750).await;
        let second = reported(&f, 1_750).await;

        assert!(first.created);
        assert!(!second.created);
        assert_eq!(second.exception_id, first.exception_id);
        assert_eq!(first.reason, "courier_unresponsive");
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_raised"]);
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Claimed);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_report_on_a_job_nobody_in_the_tenant_holds_finds_nothing() {
        for status in [AssignmentStatus::Offered, AssignmentStatus::Completed, AssignmentStatus::Failed] {
            let f = fixture_in(status);
            let job = f.assignments.rows.lock().unwrap()[0].external_ref;
            let out = f.svc.report_unresponsive_courier(TENANT, OPS, "omnideliv", job, None)
                .await.unwrap();
            assert!(out.is_none(), "{status:?}");
            assert!(f.events.emitted.lock().unwrap().is_empty());
        }
    }

    /// The courier did nothing, so failing the job pays nothing: first time,
    /// on a replay and from the sweep.
    #[tokio::test]
    async fn an_unresponsive_courier_is_paid_no_attempt_fee() {
        let f = fixture();
        let ex = reported(&f, 1_750).await.exception_id;
        f.events.emitted.lock().unwrap().clear();

        f.events.broker_down.store(true, std::sync::atomic::Ordering::SeqCst);
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();
        f.events.broker_down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(f.svc.republish_resolutions().await.unwrap(), 1);
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();

        assert!(f.ledgers.saved.lock().unwrap().is_empty(), "nothing is credited");
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Failed);
        let sent = f.events.resolved.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|e| matches!(e,
            CourierEvent::ExceptionResolved { attempt_fee_cents: 0, reason, .. }
                if reason == "courier_unresponsive")), "{sent:?}");
    }

    #[tokio::test]
    async fn a_failed_job_cannot_then_be_delivered() {
        let f = fixture();
        let ex = reported(&f, 0).await.exception_id;
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();
        f.events.emitted.lock().unwrap().clear();

        assert!(!f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap().accepted());

        assert!(f.ledgers.saved.lock().unwrap().is_empty(), "no earnings and no cash debit");
        assert!(f.events.emitted.lock().unwrap().is_empty());
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Failed);
    }

    /// `retry` is "try again", not "settle": the courier keeps the job and no
    /// money moves. Only the exception leaves the queue.
    #[tokio::test]
    async fn retry_closes_the_exception_and_changes_nothing_else() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;

        let out = f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Retry, None, OPS)
            .await.unwrap();

        assert!(matches!(out, ResolveOutcome::Resolved(_)));
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Claimed);
        assert!(f.ledgers.saved.lock().unwrap().is_empty(), "retry pays nothing, fee or not");
        assert!(f.svc.open_exceptions(TENANT, 50).await.unwrap().is_empty());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_resolved"]);
    }

    /// The fee is paid once however many times the call is replayed: a lost
    /// response makes ops' client retry, and the second call must not pay.
    #[tokio::test]
    async fn failed_ends_the_assignment_and_pays_the_attempt_fee_once() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;

        for _ in 0..3 {
            f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
                .await.unwrap();
        }

        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Failed);
        let saved = f.ledgers.saved.lock().unwrap();
        assert_eq!(saved.len(), 1, "one ledger write across three calls");
        assert_eq!(saved[0].courier_id, f.holder_courier);
        assert_eq!(saved[0].entries.len(), 1);
        assert_eq!(saved[0].entries[0].kind, CourierEntryKind::AttemptFee);
        assert_eq!(saved[0].entries[0].amount_cents, 1_750);
        assert_eq!(saved[0].balance_cents, 1_750,
                   "no trip credit and no COD debit: nothing was delivered or collected");
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_resolved"; 3],
                   "a replay publishes again, for a publish that was lost");
    }

    #[tokio::test]
    async fn a_resolution_that_could_not_be_published_is_sent_later() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;
        f.events.broker_down.store(true, std::sync::atomic::Ordering::SeqCst);
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();
        assert_eq!(f.svc.republish_resolutions().await.unwrap(), 0);

        f.events.broker_down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(f.svc.republish_resolutions().await.unwrap(), 1);
        assert_eq!(f.svc.republish_resolutions().await.unwrap(), 0, "once sent, not again");

        assert!(matches!(
            f.events.resolved.lock().unwrap().as_slice(),
            [CourierEvent::ExceptionResolved { exception_id, attempt_fee_cents: 1_750, .. }]
                if *exception_id == ex
        ));
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1, "the fee is paid once");
    }

    /// A product that declares no fee gets the same state change and event,
    /// without a zero-value row in the courier's ledger.
    #[tokio::test]
    async fn a_zero_fee_writes_no_ledger_entry() {
        let f = fixture();
        let ex = raised(&f, 0).await;

        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();

        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Failed);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_resolved"]);
    }

    #[tokio::test]
    async fn the_same_retry_twice_is_idempotent() {
        let f = fixture();
        let ex = raised(&f, 0).await;

        let first = f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Retry, None, OPS)
            .await.unwrap();
        let second = f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Retry, None, OPS)
            .await.unwrap();

        assert!(matches!(first, ResolveOutcome::Resolved(_)));
        assert!(matches!(second, ResolveOutcome::Replayed(_)));
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["exception_resolved"; 2]);
    }

    /// Once ops has ruled, a different ruling is refused rather than applied:
    /// `retry` then `failed` would otherwise fail a job that has been re-run.
    #[tokio::test]
    async fn a_conflicting_resolution_is_refused() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Retry, None, OPS).await.unwrap();

        let out = f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();

        assert!(matches!(out, ResolveOutcome::Conflict { ref existing } if existing == "retry"));
        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Claimed);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
        assert_eq!(f.events.emitted.lock().unwrap().len(), 1, "only the first ruling published");
    }

    /// A job the courier already finished (or never held) cannot be failed, and
    /// refusing leaves the exception open so ops can still close it as `retry`.
    #[tokio::test]
    async fn failing_a_non_claimed_assignment_is_refused() {
        for status in [AssignmentStatus::Completed, AssignmentStatus::Offered,
                       AssignmentStatus::Failed, AssignmentStatus::Released] {
            let f = fixture();
            let ex = raised(&f, 1_750).await;
            f.assignments.rows.lock().unwrap()[0].status = status;

            let out = f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
                .await.unwrap();

            assert!(matches!(out, ResolveOutcome::AssignmentNotClaimed), "{status:?}");
            assert_eq!(f.assignments.rows.lock().unwrap()[0].status, status);
            assert_eq!(f.svc.open_exceptions(TENANT, 50).await.unwrap().len(), 1);
            assert!(f.ledgers.saved.lock().unwrap().is_empty());
            assert!(f.events.emitted.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn an_unknown_exception_is_not_found() {
        let f = fixture();
        let out = f.svc.resolve_exception(
            TENANT, Uuid::new_v4(), ExceptionResolution::Failed, None, OPS).await.unwrap();
        assert!(matches!(out, ResolveOutcome::NotFound));
    }

    /// The wire contract OmniDeliv consumes: every field, from the right place.
    #[tokio::test]
    async fn the_resolution_event_carries_the_agreed_fields() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;
        let (job, courier) = {
            let rows = f.assignments.rows.lock().unwrap();
            (rows[0].external_ref, rows[0].courier_id)
        };

        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Failed, None, OPS)
            .await.unwrap();

        let events = f.events.resolved.lock().unwrap();
        match &events[0] {
            CourierEvent::ExceptionResolved {
                tenant_id, product, external_ref, courier_id, exception_id, assignment_id,
                resolution, reason, attempt_fee_cents,
            } => {
                assert_eq!(*tenant_id, TENANT);
                assert_eq!(product, "omnideliv");
                assert_eq!(*external_ref, job);
                assert_eq!(*courier_id, courier);
                assert_eq!(*exception_id, ex);
                assert_eq!(*assignment_id, f.assignment);
                assert_eq!(resolution, "failed");
                assert_eq!(reason, "customer_unreachable");
                assert_eq!(*attempt_fee_cents, 1_750);
            }
            other => panic!("expected ExceptionResolved, got {other:?}"),
        }
    }

    /// A retry reports a zero fee even when the assignment declares one: the
    /// consumer must not read a fee into a ruling that paid nothing.
    #[tokio::test]
    async fn a_retry_event_reports_a_zero_fee() {
        let f = fixture();
        let ex = raised(&f, 1_750).await;
        f.svc.resolve_exception(TENANT, ex, ExceptionResolution::Retry, None, OPS).await.unwrap();

        let events = f.events.resolved.lock().unwrap();
        assert!(matches!(&events[0], CourierEvent::ExceptionResolved {
            resolution, attempt_fee_cents: 0, ..
        } if resolution == "retry"));
    }

    // ── Delivered against the declared pickups ───────────────────────────

    /// The product's answer about one job, and how often it was asked.
    #[derive(Default)]
    struct Product {
        expects: Mutex<Vec<Uuid>>,
        refused: Mutex<Vec<Uuid>>,
        /// `None` is a product that does not report cash.
        cash_due: Mutex<Option<i64>>,
        down: std::sync::atomic::AtomicBool,
        unknown: std::sync::atomic::AtomicBool,
        asked: Mutex<Vec<(Uuid, String, Uuid)>>,
        /// Ops rules the job failed while the question is being answered.
        fails_job: Mutex<Option<Arc<Assignments>>>,
    }

    #[async_trait::async_trait]
    impl PickupCheck for Product {
        fn can_ask(&self, _: &str) -> bool {
            !self.unknown.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn outstanding(&self, t: Uuid, product: &str, job: Uuid) -> anyhow::Result<Outstanding> {
            self.asked.lock().unwrap().push((t, product.to_owned(), job));
            tokio::task::yield_now().await;
            if let Some(assignments) = self.fails_job.lock().unwrap().as_ref() {
                assignments.rows.lock().unwrap()[0].status = AssignmentStatus::Failed;
            }
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("product unreachable")
            }
            Ok(Outstanding {
                pickup_refs: self.expects.lock().unwrap().clone(),
                refused_refs: self.refused.lock().unwrap().clone(),
                cash_due_cents: *self.cash_due.lock().unwrap(),
            })
        }
    }

    const PICKUP_A: Uuid = Uuid::from_u128(0xa);
    const PICKUP_B: Uuid = Uuid::from_u128(0xb);

    /// A claimed job with two declared pickups.
    fn two_pickups() -> (Fixture, Arc<Product>) {
        let mut f = fixture();
        let product = Arc::new(Product::default());
        f.assignments.rows.lock().unwrap()[0].pickup_refs = vec![PICKUP_A, PICKUP_B];
        f.svc = f.svc.with_pickup_check(product.clone());
        (f, product)
    }

    async fn collect(f: &Fixture, pickup: Uuid) -> anyhow::Result<bool> {
        f.svc.mark_collected(TENANT, f.holder, f.assignment, pickup, None).await
    }

    async fn deliver(f: &Fixture) -> DeliveryOutcome {
        f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.unwrap()
    }

    fn assert_nothing_written_by_delivery(f: &Fixture) {
        let a = f.assignments.rows.lock().unwrap()[0].clone();
        assert_eq!(a.status, AssignmentStatus::Claimed);
        assert!(a.completed_at.is_none());
        assert!(f.ledgers.saved.lock().unwrap().is_empty(), "no credit and no debit");
        assert!(!f.events.emitted.lock().unwrap().contains(&"delivered"));
    }

    #[tokio::test]
    async fn everything_collected_on_a_prepaid_job_still_waits_for_the_product() {
        let (f, product) = two_pickups();
        f.assignments.rows.lock().unwrap()[0].cod_amount_cents = 0;
        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert!(collect(&f, PICKUP_B).await.unwrap());
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(deliver(&f).await, DeliveryOutcome::CheckUnavailable);
        assert_nothing_written_by_delivery(&f);

        product.down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_pickup_the_product_still_expects_refuses_delivery() {
        let (f, product) = two_pickups();
        *product.expects.lock().unwrap() = vec![PICKUP_B];
        assert!(collect(&f, PICKUP_A).await.unwrap());
        product.asked.lock().unwrap().clear();

        assert_eq!(deliver(&f).await, DeliveryOutcome::PickupsOutstanding(vec![PICKUP_B]));
        assert_nothing_written_by_delivery(&f);
        let job = f.assignments.rows.lock().unwrap()[0].external_ref;
        assert_eq!(*product.asked.lock().unwrap(), vec![(TENANT, "omnideliv".to_string(), job)]);
    }

    #[tokio::test]
    async fn a_job_whose_every_pickup_was_dropped_cannot_be_delivered() {
        let (f, _product) = two_pickups();

        assert_eq!(deliver(&f).await, DeliveryOutcome::NothingCollected);
        assert_nothing_written_by_delivery(&f);
    }

    #[tokio::test]
    async fn a_missing_pickup_the_product_dropped_delivers_and_pays_once() {
        let (f, _product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());

        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unreachable_product_defers_delivery_until_a_retry() {
        let (f, product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(deliver(&f).await, DeliveryOutcome::CheckUnavailable);
        assert_nothing_written_by_delivery(&f);

        product.down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_product_nobody_can_ask_keeps_its_missing_pickups_outstanding() {
        let (f, product) = two_pickups();
        product.unknown.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(collect(&f, PICKUP_B).await.unwrap());

        assert_eq!(deliver(&f).await, DeliveryOutcome::PickupsOutstanding(vec![PICKUP_A]));
        assert!(product.asked.lock().unwrap().is_empty());
        assert_nothing_written_by_delivery(&f);
    }

    #[tokio::test]
    async fn a_prepaid_job_with_no_declared_pickups_delivers_without_asking() {
        let mut f = fixture();
        f.assignments.rows.lock().unwrap()[0].cod_amount_cents = 0;
        let product = Arc::new(Product::default());
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);
        f.svc = f.svc.with_pickup_check(product.clone());

        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert!(product.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_already_credited_job_is_accepted_without_asking() {
        let (f, product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        product.asked.lock().unwrap().clear();
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert!(product.asked.lock().unwrap().is_empty());
    }

    // ── Cash due after a refusal ─────────────────────────────────────────

    /// What the courier's ledger was debited for cash, in the job's one save.
    fn debited(f: &Fixture) -> i64 {
        f.ledgers.saved.lock().unwrap().iter()
            .flat_map(|l| l.entries.iter())
            .filter(|e| e.kind == CourierEntryKind::CodCollected)
            .map(|e| -e.amount_cents)
            .sum()
    }

    /// A cash job with both stores collected, so only the cash is in question.
    async fn collected_cash_job(cash_due: Option<i64>) -> (Fixture, Arc<Product>) {
        let (f, product) = two_pickups();
        *product.cash_due.lock().unwrap() = cash_due;
        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert!(collect(&f, PICKUP_B).await.unwrap());
        (f, product)
    }

    #[tokio::test]
    async fn the_courier_is_debited_the_cash_still_due() {
        let (f, _product) = collected_cash_job(Some(14_900)).await;
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(debited(&f), 14_900);
    }

    #[tokio::test]
    async fn a_higher_or_absent_answer_never_raises_the_debit() {
        for answer in [Some(99_999), None] {
            let (f, _product) = collected_cash_job(answer).await;
            assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
            assert_eq!(debited(&f), 38_900, "{answer:?}");
        }
        let (f, _product) = collected_cash_job(Some(-5)).await;
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(debited(&f), 0);
    }

    #[tokio::test]
    async fn an_unreachable_product_defers_a_cash_delivery_with_everything_collected() {
        let (f, product) = collected_cash_job(Some(14_900)).await;
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(deliver(&f).await, DeliveryOutcome::CheckUnavailable);
        assert_nothing_written_by_delivery(&f);
    }

    #[tokio::test]
    async fn a_retry_that_still_owes_the_credit_debits_the_cash_still_due() {
        let (f, product) = two_pickups();
        *product.cash_due.lock().unwrap() = Some(14_900);
        assert!(collect(&f, PICKUP_A).await.unwrap());
        f.assignments.rows.lock().unwrap()[0].status = AssignmentStatus::Completed;
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(deliver(&f).await, DeliveryOutcome::CheckUnavailable);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());

        product.down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(debited(&f), 14_900);
    }

    // ── Refused pickups reported as collected ────────────────────────────

    #[tokio::test]
    async fn a_pickup_the_store_refused_cannot_be_marked_collected() {
        let (f, product) = two_pickups();
        *product.refused.lock().unwrap() = vec![PICKUP_A];

        assert!(!collect(&f, PICKUP_A).await.unwrap());
        assert!(f.assignments.rows.lock().unwrap()[0].collected_refs.is_empty());
        assert!(f.events.emitted.lock().unwrap().is_empty());
        assert!(collect(&f, PICKUP_B).await.unwrap());
    }

    /// The store's word is re-checked at delivery, so a collection that could
    /// not be checked is still recorded.
    #[tokio::test]
    async fn an_unreachable_product_does_not_block_a_collection() {
        let (f, product) = two_pickups();
        product.down.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(collect(&f, PICKUP_A).await.unwrap());
    }

    #[tokio::test]
    async fn collecting_only_refused_pickups_delivers_nothing() {
        for cash in [0, 38_900] {
            let (f, product) = two_pickups();
            f.assignments.rows.lock().unwrap()[0].cod_amount_cents = cash;
            assert!(collect(&f, PICKUP_A).await.unwrap());
            assert!(collect(&f, PICKUP_B).await.unwrap());
            *product.refused.lock().unwrap() = vec![PICKUP_A, PICKUP_B];

            assert_eq!(deliver(&f).await, DeliveryOutcome::NothingCollected, "cash {cash}");
            assert_nothing_written_by_delivery(&f);
        }
    }

    #[tokio::test]
    async fn one_supplied_pickup_is_enough_to_deliver() {
        let (f, product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert!(collect(&f, PICKUP_B).await.unwrap());
        *product.refused.lock().unwrap() = vec![PICKUP_B];

        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_retry_never_credits_a_job_whose_collections_were_all_refused() {
        let (f, product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());
        f.assignments.rows.lock().unwrap()[0].status = AssignmentStatus::Completed;
        *product.refused.lock().unwrap() = vec![PICKUP_A, PICKUP_B];

        assert_eq!(deliver(&f).await, DeliveryOutcome::NothingCollected);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
        assert!(!f.events.emitted.lock().unwrap().contains(&"delivered"));
    }

    #[tokio::test]
    async fn another_courier_is_still_refused_before_the_pickups_are_looked_at() {
        let (f, product) = two_pickups();

        let out = f.svc.mark_delivered(TENANT, f.other, f.assignment, None).await.unwrap();

        assert_eq!(out, DeliveryOutcome::NotFound);
        assert!(product.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_repeated_collection_is_recorded_once() {
        let (f, _product) = two_pickups();

        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert!(collect(&f, PICKUP_A).await.unwrap());

        assert_eq!(f.assignments.rows.lock().unwrap()[0].collected_refs, vec![PICKUP_A]);
    }

    #[tokio::test]
    async fn an_unpublished_collection_is_an_error_and_a_retry_succeeds() {
        let (f, _product) = two_pickups();
        f.events.broker_down.store(true, std::sync::atomic::Ordering::SeqCst);

        assert!(collect(&f, PICKUP_A).await.is_err());

        f.events.broker_down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(collect(&f, PICKUP_A).await.unwrap());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["collected"]);
        assert_eq!(f.assignments.rows.lock().unwrap()[0].collected_refs, vec![PICKUP_A]);
    }

    #[tokio::test]
    async fn a_job_failed_while_the_product_is_asked_stays_failed_and_unpaid() {
        let (f, product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());
        *product.fails_job.lock().unwrap() = Some(f.assignments.clone());

        assert_eq!(deliver(&f).await, DeliveryOutcome::NotFound);

        assert_eq!(f.assignments.rows.lock().unwrap()[0].status, AssignmentStatus::Failed);
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["collected"]);
    }

    #[tokio::test]
    async fn two_deliveries_at_once_pay_once() {
        let (f, _product) = two_pickups();
        assert!(collect(&f, PICKUP_A).await.unwrap());

        let (a, b) = tokio::join!(deliver(&f), deliver(&f));

        assert_eq!((a, b), (DeliveryOutcome::Accepted, DeliveryOutcome::Accepted));
        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["collected", "delivered"]);
    }

    #[tokio::test]
    async fn a_credit_that_failed_is_written_by_the_retry_and_only_once() {
        let f = fixture();
        f.ledgers.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);

        assert!(f.svc.mark_delivered(TENANT, f.holder, f.assignment, None).await.is_err());
        assert!(f.ledgers.saved.lock().unwrap().is_empty());
        assert!(f.events.emitted.lock().unwrap().is_empty());

        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);
        assert_eq!(deliver(&f).await, DeliveryOutcome::Accepted);

        assert_eq!(f.ledgers.saved.lock().unwrap().len(), 1);
        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["delivered"]);
    }

    #[tokio::test]
    async fn an_undeclared_pickup_is_not_found_and_leaves_no_trace() {
        let (f, _product) = two_pickups();

        assert!(!collect(&f, Uuid::from_u128(0xc)).await.unwrap());

        assert!(f.assignments.rows.lock().unwrap()[0].collected_refs.is_empty());
        assert!(f.events.emitted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_job_that_declares_no_pickups_publishes_and_stores_nothing() {
        let f = fixture();

        assert!(collect(&f, PICKUP_A).await.unwrap());

        assert_eq!(*f.events.emitted.lock().unwrap(), vec!["collected"]);
        assert!(f.assignments.rows.lock().unwrap()[0].collected_refs.is_empty());
    }
}


// ─────────────────────────────────────────────────────────────────────────────
// Credit idempotency across a period boundary
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod credit_idempotency {
    use super::*;
    use crate::domain::entities::{AssignmentStatus, Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(1);

    struct Couriers { by_user: Vec<(Uuid, Courier)> }

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.by_user.iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Assignments { rows: Mutex<Vec<CourierAssignment>> }

    #[async_trait::async_trait]
    impl AssignmentRepository for Assignments {
        async fn save(&self, a: &CourierAssignment) -> anyhow::Result<()> {
            let mut rows = self.rows.lock().unwrap();
            if let Some(row) = rows.iter_mut().find(|r| r.id == a.id) { *row = a.clone(); }
            Ok(())
        }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> {
            Ok(ClaimOutcome::Lost)
        }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(self.rows.lock().unwrap().iter().find(|a| a.id == id).cloned())
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    /// A ledger store that behaves like the real one across a period rollover:
    /// entries persist forever, but `find_open` only ever returns the ledger for
    /// the period it is asked about. That asymmetry is the whole bug — the old
    /// guard scanned the ledger in hand, which after a rollover is empty.
    #[derive(Default)]
    struct PeriodAwareLedgers {
        /// (tenant, courier, kind, external_ref) for every entry ever written.
        all_entries: Mutex<Vec<(Uuid, Uuid, &'static str, Uuid)>>,
        ledgers:     Mutex<Vec<CourierLedger>>,
    }

    #[async_trait::async_trait]
    impl crate::infrastructure::db::CourierLedgerRepository for PeriodAwareLedgers {
        async fn find_open(&self, tenant_id: Uuid, courier_id: Uuid, period: &str)
            -> anyhow::Result<Option<CourierLedger>> {
            Ok(self.ledgers.lock().unwrap().iter()
                .find(|l| l.tenant_id == tenant_id && l.courier_id == courier_id && l.period == period)
                .cloned())
        }
        async fn save(&self, ledger: &CourierLedger) -> anyhow::Result<()> {
            {
                let mut all = self.all_entries.lock().unwrap();
                for e in &ledger.entries {
                    if let Some(r) = e.external_ref {
                        let row = (ledger.tenant_id, ledger.courier_id, e.kind.as_str(), r);
                        if !all.contains(&row) { all.push(row); }
                    }
                }
            }
            let mut ls = self.ledgers.lock().unwrap();
            match ls.iter_mut().find(|l| l.id == ledger.id) {
                Some(existing) => *existing = ledger.clone(),
                None => ls.push(ledger.clone()),
            }
            Ok(())
        }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, tenant_id: Uuid, courier_id: Uuid, external_ref: Uuid)
            -> anyhow::Result<bool> {
            Ok(self.all_entries.lock().unwrap().iter()
                .any(|(t, c, _, r)| *t == tenant_id && *c == courier_id && *r == external_ref))
        }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    /// The delivery is credited once. Then the week rolls over — which is all
    /// `current_period()` does — and the same job is credited again, which is
    /// what an offline queue retrying a lost response does.
    #[tokio::test]
    async fn a_retry_across_a_period_boundary_does_not_pay_twice() {
        let user = Uuid::new_v4();
        let courier = Courier::new(TENANT, user, "A".into(), "B".into(), "+63".into());
        let job = Uuid::new_v4();

        let mut a = CourierAssignment::offer_with_earnings(
            TENANT, courier.id, ProductKey::new("omnideliv".to_string()),
            job, 3_500, 0, 38_900,
        );
        a.status = AssignmentStatus::Claimed;

        let assignments = Arc::new(Assignments::default());
        assignments.rows.lock().unwrap().push(a.clone());

        let ledgers = Arc::new(PeriodAwareLedgers::default());
        let svc = DispatchService::new(
            Arc::new(Couriers { by_user: vec![(user, courier.clone())] }),
            assignments.clone(),
            Arc::new(NoLocations),
            ledgers.clone(),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );

        svc.credit_courier(&a).await.unwrap();

        let after_first: i64 = ledgers.ledgers.lock().unwrap()
            .iter().map(|l| l.balance_cents).sum();
        assert_eq!(after_first, 3_500 - 38_900, "earned 3500, holding 38900 of our cash");

        // The week rolls over: nothing is open for the new period, so the ledger
        // the old guard scanned would come back empty.
        ledgers.ledgers.lock().unwrap()
            .iter_mut().for_each(|l| l.period = "2026-W33".to_string());

        svc.credit_courier(&a).await.unwrap();

        let after_retry: i64 = ledgers.ledgers.lock().unwrap()
            .iter().map(|l| l.balance_cents).sum();
        assert_eq!(after_retry, after_first,
                   "a retried delivery must not credit the trip or re-debit the COD");

        let trips = ledgers.all_entries.lock().unwrap().iter()
            .filter(|(_, _, kind, r)| *kind == "trip_earning" && *r == job).count();
        assert_eq!(trips, 1, "exactly one trip earning for one job, ever");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Registration opens a compliance profile
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod registration_compliance {
    use super::*;
    use crate::domain::entities::{Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(11);

    /// Inserts as well as updates, unlike the `availability` fake — this module
    /// tests the path that *creates* a courier, and a `save` that only updated
    /// existing rows would make every assertion here vacuous.
    #[derive(Default)]
    struct Couriers(Mutex<Vec<Courier>>);

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, id: Uuid, active: bool, actor: Uuid) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.id == id) else { return Ok(false) };
            c.set_active(active, actor, chrono::Utc::now());
            Ok(true)
        }
        async fn set_status(&self, _: Uuid, id: Uuid, status: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.id == id) else { return Ok(false) };
            c.status = status;
            Ok(true)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter().find(|c| c.id == id).cloned())
        }
        async fn find_by_user(&self, t: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter()
                .find(|c| c.user_id == user_id && c.tenant_id == t).cloned())
        }
        async fn save(&self, courier: &Courier) -> anyhow::Result<()> {
            let mut rows = self.0.lock().unwrap();
            match rows.iter_mut().find(|c| c.id == courier.id) {
                Some(slot) => *slot = courier.clone(),
                None       => rows.push(courier.clone()),
            }
            Ok(())
        }
        async fn update_compliance(&self, t: Uuid, user_id: Uuid, status: &str, assignable: bool)
            -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            match rows.iter_mut().find(|c| c.user_id == user_id && c.tenant_id == t) {
                Some(c) => {
                    c.set_compliance(status.to_owned(), assignable, chrono::Utc::now());
                    Ok(true)
                }
                None => Ok(false),
            }
        }
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64) -> anyhow::Result<Vec<Courier>> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    /// Records `driver.registered` publications, and can be made to fail.
    #[derive(Default)]
    struct Events {
        registered: Mutex<Vec<(Uuid, Uuid, String)>>,
        fail:       bool,
    }

    #[async_trait::async_trait]
    impl crate::infrastructure::messaging::CourierEvents for Events {
        async fn publish(&self, _: &CourierEvent) -> anyhow::Result<()> { Ok(()) }
        async fn publish_registered(&self, t: Uuid, u: Uuid, j: &str) -> anyhow::Result<()> {
            if self.fail {
                anyhow::bail!("broker down");
            }
            self.registered.lock().unwrap().push((t, u, j.to_owned()));
            Ok(())
        }
    }

    struct NoAssign;
    #[async_trait::async_trait]
    impl AssignmentRepository for NoAssign {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> {
            Ok(ClaimOutcome::Lost)
        }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(None)
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        async fn expire_other_offers(&self, _: Uuid, _: &ProductKey, _: Uuid, _: Uuid)
            -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLoc;
    #[async_trait::async_trait]
    impl LocationRepository for NoLoc {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> {
            Ok(vec![])
        }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    fn svc_with(events: Arc<Events>, jurisdiction: &str) -> (DispatchService, Arc<Couriers>) {
        let couriers = Arc::new(Couriers::default());
        let svc = DispatchService::new(
            couriers.clone(),
            Arc::new(NoAssign),
            Arc::new(NoLoc),
            Arc::new(NoLedgers),
            events,
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy { enforce: false, jurisdiction: jurisdiction.to_owned() },
        );
        (svc, couriers)
    }

    async fn register(svc: &DispatchService, user: Uuid) {
        svc.register_courier(TENANT, user, "Ave".into(), "Test".into(), "+639170000009".into())
            .await
            .expect("register");
    }

    /// The gap this closes. Compliance has subscribed to `driver.registered`
    /// since the day it shipped and **nothing in the platform ever published
    /// it**, so no field worker has ever had a compliance profile opened and
    /// the review queue was permanently empty from both ends.
    #[tokio::test]
    async fn registering_a_courier_announces_them_to_compliance() {
        let events = Arc::new(Events::default());
        let (svc, _) = svc_with(events.clone(), "PH");
        let user = Uuid::new_v4();

        register(&svc, user).await;

        let sent = events.registered.lock().unwrap().clone();
        assert_eq!(sent, vec![(TENANT, user, "PH".to_owned())]);
    }

    /// Compliance's handler is idempotent, and so is this: the early return for
    /// an existing courier must not republish. Two guards agreeing is cheap;
    /// finding out they disagree via duplicate audit rows is not.
    #[tokio::test]
    async fn signing_up_twice_announces_once() {
        let events = Arc::new(Events::default());
        let (svc, _) = svc_with(events.clone(), "PH");
        let user = Uuid::new_v4();

        register(&svc, user).await;
        register(&svc, user).await;

        assert_eq!(events.registered.lock().unwrap().len(), 1);
    }

    /// The jurisdiction decides which documents the courier must hold, so it is
    /// configuration rather than a constant — a hard-coded "PH" demands an LTO
    /// licence from a courier in Dubai.
    #[tokio::test]
    async fn the_jurisdiction_comes_from_configuration() {
        let events = Arc::new(Events::default());
        let (svc, _) = svc_with(events.clone(), "UAE");
        let user = Uuid::new_v4();

        register(&svc, user).await;

        assert_eq!(events.registered.lock().unwrap()[0].2, "UAE");
    }

    /// Best-effort, deliberately. A courier whose profile failed to open is in
    /// the same unknown state as every courier alive today, and unknown fails
    /// open — so they can still work. Failing the registration would mean a
    /// broker outage stops people signing up at all, which is the worse trade.
    #[tokio::test]
    async fn a_broker_outage_does_not_stop_someone_signing_up() {
        let events = Arc::new(Events { fail: true, ..Default::default() });
        let (svc, couriers) = svc_with(events, "PH");
        let user = Uuid::new_v4();

        svc.register_courier(TENANT, user, "Ave".into(), "Test".into(), "+63917".into())
            .await
            .expect("registration must survive a publish failure");

        assert_eq!(couriers.0.lock().unwrap().len(), 1, "the courier row is still written");
    }

    /// The identity user is what compliance stores as the profile's `entity_id`
    /// and what its status-changed events carry back. Announcing the courier id
    /// instead would work today only because ADR-0015 collapses the two, and
    /// would break silently the moment it did not.
    #[tokio::test]
    async fn the_announced_id_is_the_one_compliance_will_send_back() {
        let events = Arc::new(Events::default());
        let (svc, couriers) = svc_with(events.clone(), "PH");
        let user = Uuid::new_v4();

        register(&svc, user).await;

        let announced = events.registered.lock().unwrap()[0].1;
        assert!(
            couriers.update_compliance(TENANT, announced, "compliant", true).await.unwrap(),
            "a verdict addressed to the announced id must find the courier row",
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Availability
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod availability {
    use super::*;
    use crate::domain::entities::{Courier, CourierLocation, CourierStatus};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(7);

    /// The in-memory stand-in for the supply query. The second field is the
    /// enforcement flag the real repository holds, so this fake applies the
    /// same rule the SQL does rather than a looser one — a fake that cannot be
    /// made to enforce is a fake that can never fail the way production does.
    struct Couriers(Mutex<Vec<(Uuid, Courier)>>, bool);

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, id: Uuid, active: bool, actor: Uuid) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().map(|(_, c)| c).find(|c| c.id == id) else { return Ok(false) };
            c.set_active(active, actor, chrono::Utc::now());
            Ok(true)
        }
        async fn set_status(&self, _: Uuid, id: Uuid, status: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().map(|(_, c)| c).find(|c| c.id == id) else { return Ok(false) };
            c.status = status;
            Ok(true)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, courier: &Courier) -> anyhow::Result<()> {
            let mut rows = self.0.lock().unwrap();
            if let Some((_, slot)) = rows.iter_mut().find(|(_, c)| c.id == courier.id) {
                *slot = courier.clone();
            }
            Ok(())
        }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> {
            // Mirrors the WHERE clause in PgCourierRepository: active, on
            // duty, and — when enforced — compliance-cleared.
            Ok(self.0.lock().unwrap().iter()
                .filter(|(_, c)| c.is_dispatchable(self.1))
                .map(|(_, c)| c.clone())
                .collect())
        }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    struct NoAssignments;
    #[async_trait::async_trait]
    impl AssignmentRepository for NoAssignments {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> {
            Ok(ClaimOutcome::Lost)
        }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(None)
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        /// This fake does not model the fan-out, so there is nothing to retire.
        /// Explicit rather than a trait default: a default would silently do
        /// nothing for a real repository that forgot to implement it.
        async fn expire_other_offers(
            &self,
            _: Uuid,
            _: &ProductKey,
            _: Uuid,
            _: Uuid,
        ) -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    /// A freshly registered courier, exactly as `register` leaves them: offline.
    fn fixture() -> (DispatchService, Arc<Couriers>, Uuid) {
        fixture_with(false)
    }

    /// The same fixture with the compliance gate turned on. Both the fake
    /// repository and the service get the flag, because in production the SQL
    /// and the service are configured from the one setting.
    fn fixture_enforcing() -> (DispatchService, Arc<Couriers>, Uuid) {
        fixture_with(true)
    }

    fn fixture_with(enforce: bool) -> (DispatchService, Arc<Couriers>, Uuid) {
        let user = Uuid::new_v4();
        let mut courier = Courier::new(
            TENANT, user, "Ave".into(), "Test".into(), "+639170000009".into(),
        );
        courier.set_active(true, Uuid::new_v4(), chrono::Utc::now());
        let couriers = Arc::new(Couriers(Mutex::new(vec![(user, courier)]), enforce));
        let svc = DispatchService::new(
            couriers.clone(),
            Arc::new(NoAssignments),
            Arc::new(NoLocations),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy { enforce, jurisdiction: "PH".into() },
        );
        (svc, couriers, user)
    }

    /// Set what compliance says about the fixture's only courier.
    fn set_compliance(couriers: &Couriers, status: &str, assignable: bool) {
        couriers.0.lock().unwrap()[0]
            .1
            .set_compliance(status.to_owned(), assignable, chrono::Utc::now());
    }

    fn only(couriers: &Couriers) -> Courier {
        couriers.0.lock().unwrap()[0].1.clone()
    }

    fn unapprove(couriers: &Couriers) {
        let mut rows = couriers.0.lock().unwrap();
        let c = &mut rows[0].1;
        c.is_active = false;
        c.approved_at = None;
        c.approved_by = None;
    }

    #[tokio::test]
    async fn going_on_duty_does_not_approve_a_new_courier() {
        let (svc, couriers, user) = fixture();
        unapprove(&couriers);

        assert!(svc.set_availability(TENANT, user, true).await.unwrap());

        assert!(only(&couriers).awaiting_approval());
        assert_eq!(only(&couriers).status, CourierStatus::Available);
        assert!(svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn registering_again_neither_approves_nor_unapproves() {
        let (svc, couriers, user) = fixture();
        let register = || svc.register_courier(TENANT, user, "X".into(), "Y".into(), "+63".into());

        unapprove(&couriers);
        assert!(register().await.unwrap().awaiting_approval());
        assert!(only(&couriers).awaiting_approval());

        couriers.0.lock().unwrap()[0].1.set_active(true, Uuid::new_v4(), chrono::Utc::now());
        let approved_at = only(&couriers).approved_at;
        let again = register().await.unwrap();
        assert!(again.is_active);
        assert_eq!(again.approved_at, approved_at);
        assert_eq!(only(&couriers).approved_at, approved_at);
    }

    /// The whole point. `register` leaves a courier `offline` and, before this
    /// existed, nothing in the service ever moved them off it — so
    /// `find_available_near` skipped every courier in the tenant and every
    /// order fanned out to nobody.
    #[tokio::test]
    async fn going_on_duty_puts_the_courier_into_supply() {
        let (svc, couriers, user) = fixture();
        assert!(!only(&couriers).is_dispatchable(false), "registration must not opt anyone in");

        assert!(svc.set_availability(TENANT, user, true).await.unwrap());

        assert!(only(&couriers).is_dispatchable(false));
        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
            "a courier on duty is what a proximity search is supposed to find",
        );
    }

    #[tokio::test]
    async fn going_off_duty_takes_them_out_of_supply() {
        let (svc, couriers, user) = fixture();
        svc.set_availability(TENANT, user, true).await.unwrap();

        assert!(svc.set_availability(TENANT, user, false).await.unwrap());

        assert_eq!(only(&couriers).status, CourierStatus::Offline);
        assert!(svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty());
    }

    /// The app calls this every time the toggle is flipped, and a courier
    /// re-opening the app while already on duty must not be an error.
    #[tokio::test]
    async fn going_on_duty_twice_is_not_an_error() {
        let (svc, couriers, user) = fixture();

        assert!(svc.set_availability(TENANT, user, true).await.unwrap());
        assert!(svc.set_availability(TENANT, user, true).await.unwrap());

        assert!(only(&couriers).is_dispatchable(false));
    }

    /// A deactivated courier is deactivated by someone who meant it. Going on
    /// duty is a courier's own decision about their shift and must not
    /// undo it.
    #[tokio::test]
    async fn a_deactivated_courier_stays_out_of_supply() {
        let (svc, couriers, user) = fixture();
        couriers.0.lock().unwrap()[0].1.is_active = false;

        svc.set_availability(TENANT, user, true).await.unwrap();

        assert!(!only(&couriers).is_dispatchable(false));
        assert!(svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty());
    }

    /// Same shape as `claim` and `offers_for_user`: the caller is resolved from
    /// the token, and a user with no courier row in this tenant is simply not a
    /// courier. `false` so the route can answer 404 without leaking whether the
    /// id exists.
    #[tokio::test]
    async fn a_user_who_is_not_a_courier_is_refused() {
        let (svc, _, _) = fixture();
        assert!(!svc.set_availability(TENANT, Uuid::new_v4(), true).await.unwrap());
    }

    // ── The compliance gate ────────────────────────────────────────────────

    /// The gate, end to end at the service level: a courier compliance has
    /// refused is on duty, active, and in range, and still is not found.
    #[tokio::test]
    async fn an_uncleared_courier_is_not_in_supply_when_enforcing() {
        let (svc, couriers, user) = fixture_enforcing();
        svc.set_availability(TENANT, user, true).await.unwrap();
        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
            "precondition: on duty and findable before compliance refuses them",
        );

        set_compliance(&couriers, "pending_submission", false);

        assert!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty(),
            "a courier compliance refuses must not be offered work",
        );
    }

    /// The shipping default, and the half most worth pinning: observe-only
    /// must change **nothing** about who gets work. If this test ever fails,
    /// the first deploy takes the live fleet off the road.
    #[tokio::test]
    async fn observe_only_mode_still_offers_work_to_an_uncleared_courier() {
        let (svc, couriers, user) = fixture();
        svc.set_availability(TENANT, user, true).await.unwrap();
        set_compliance(&couriers, "rejected", false);

        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
            "with enforcement off, compliance must not withhold a single job",
        );
        assert!(!svc.enforces_compliance());
    }

    /// Every courier in production is in this state: no compliance profile has
    /// ever been created for them, because nothing ever published
    /// `driver.registered`. Enforcement must not touch them, or turning the
    /// flag on is a fleet-wide outage rather than a policy change.
    #[tokio::test]
    async fn a_courier_compliance_has_never_seen_still_gets_work_when_enforcing() {
        let (svc, couriers, user) = fixture_enforcing();
        svc.set_availability(TENANT, user, true).await.unwrap();

        assert_eq!(only(&couriers).compliance_status, None, "precondition: unknown");
        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
            "unknown must fail open",
        );
    }

    /// Compliance owns the assignability rule and this tier stores its answer.
    /// `expired` is assignable there — a grace period — so an expired courier
    /// keeps working, and a tier that guessed from the status string would
    /// strand them.
    #[tokio::test]
    async fn an_expired_but_still_assignable_courier_keeps_working() {
        let (svc, couriers, user) = fixture_enforcing();
        svc.set_availability(TENANT, user, true).await.unwrap();
        set_compliance(&couriers, "expired", true);

        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
        );
    }

    /// Clearing someone puts them back in supply without ops touching anything
    /// — the reinstatement path has to work or approving a document achieves
    /// nothing visible.
    #[tokio::test]
    async fn clearing_a_blocked_courier_returns_them_to_supply() {
        let (svc, couriers, user) = fixture_enforcing();
        svc.set_availability(TENANT, user, true).await.unwrap();
        set_compliance(&couriers, "suspended", false);
        assert!(svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty());

        set_compliance(&couriers, "compliant", true);

        assert_eq!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().len(),
            1,
        );
    }

    /// Compliance clearing someone does not clock them on, and does not undo a
    /// suspension. Three independent levers, and this pins that none of them
    /// silently subsumes another — the same trap `is_active` vs `status`
    /// already carries.
    #[tokio::test]
    async fn compliance_is_a_third_independent_lever() {
        let (svc, couriers, user) = fixture_enforcing();
        set_compliance(&couriers, "compliant", true);

        assert!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty(),
            "being cleared must not put an off-duty courier on duty",
        );

        svc.set_availability(TENANT, user, true).await.unwrap();
        couriers.0.lock().unwrap()[0].1.is_active = false;

        assert!(
            svc.couriers.find_available_near(TENANT, 0.0, 0.0, 5.0, 5).await.unwrap().is_empty(),
            "being cleared must not undo an ops suspension",
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Losing offers
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod losing_offers {
    use super::*;
    use crate::domain::entities::{AssignmentStatus, Courier, CourierLocation};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(11);

    struct Couriers(Vec<(Uuid, Courier)>);

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, _: Uuid, _: Uuid, _: bool, _: Uuid) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn set_status(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.iter().find(|(_, c)| c.id == id).map(|(_, c)| c.clone()))
        }
        async fn find_by_user(&self, _: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.iter().find(|(u, _)| *u == user_id).map(|(_, c)| c.clone()))
        }
        async fn save(&self, _: &Courier) -> anyhow::Result<()> { Ok(()) }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        /// Not modelled by this fake — the roster is asserted in `courier_admin`.
        async fn list_for_tenant(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Assignments(Mutex<Vec<CourierAssignment>>);

    #[async_trait::async_trait]
    impl AssignmentRepository for Assignments {
        async fn save(&self, a: &CourierAssignment) -> anyhow::Result<()> {
            let mut rows = self.0.lock().unwrap();
            match rows.iter_mut().find(|r| r.id == a.id) {
                Some(slot) => *slot = a.clone(),
                None => rows.push(a.clone()),
            }
            Ok(())
        }
        async fn try_claim(&self, _: Uuid, id: Uuid) -> anyhow::Result<ClaimOutcome> {
            let mut rows = self.0.lock().unwrap();
            // Mirrors the partial unique index: one live claim per courier.
            let holder = rows.iter().find(|r| r.id == id).map(|r| r.courier_id);
            if let Some(courier) = holder {
                if rows.iter().any(|r| r.courier_id == courier && r.status == AssignmentStatus::Claimed) {
                    return Ok(ClaimOutcome::Lost);
                }
            }
            match rows.iter_mut().find(|r| r.id == id && r.status == AssignmentStatus::Offered) {
                Some(r) => { r.status = AssignmentStatus::Claimed; Ok(ClaimOutcome::Won) }
                None => Ok(ClaimOutcome::Lost),
            }
        }
        async fn find_by_id(&self, _: Uuid, id: Uuid) -> anyhow::Result<Option<CourierAssignment>> {
            Ok(self.0.lock().unwrap().iter().find(|r| r.id == id).cloned())
        }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, courier_id: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|r| r.courier_id == courier_id && r.status == AssignmentStatus::Offered)
                .cloned().collect())
        }
        async fn expire_other_offers(
            &self,
            _: Uuid,
            product: &ProductKey,
            external_ref: Uuid,
            winner: Uuid,
        ) -> anyhow::Result<u64> {
            let mut rows = self.0.lock().unwrap();
            let mut n = 0;
            for r in rows.iter_mut() {
                if r.id != winner
                    && r.external_ref == external_ref
                    && r.product.as_str() == product.as_str()
                    && r.status == AssignmentStatus::Offered
                {
                    r.status = AssignmentStatus::Expired;
                    n += 1;
                }
            }
            Ok(n)
        }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    /// One job fanned out to five couriers, exactly as `offer_to_nearest` does.
    fn fanout() -> (DispatchService, Arc<Assignments>, Vec<(Uuid, Uuid)>) {
        let job = Uuid::new_v4();
        let product = ProductKey::new("omnideliv");
        let assignments = Arc::new(Assignments::default());
        let mut couriers = Vec::new();
        let mut ids = Vec::new();

        for i in 0..5u128 {
            let user = Uuid::from_u128(100 + i);
            let mut courier = Courier::new(
                TENANT, user, format!("C{i}"), "Test".into(), format!("+639170000{i:03}"),
            );
            courier.set_active(true, Uuid::new_v4(), chrono::Utc::now());
            let a = CourierAssignment::offer_with_earnings(
                TENANT, courier.id, product.clone(), job, 3_500, 0, 0,
            );
            assignments.0.lock().unwrap().push(a.clone());
            ids.push((user, a.id));
            couriers.push((user, courier));
        }

        let svc = DispatchService::new(
            Arc::new(Couriers(couriers)),
            assignments.clone(),
            Arc::new(NoLocations),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        (svc, assignments, ids)
    }

    /// `offer_to_nearest` fans out to five couriers and `try_claim` flips only
    /// the winner. Nothing ever expired the other four, so they sat `Offered`
    /// forever and kept appearing in their couriers' inboxes — a job the app
    /// polls every six seconds, renders, and can only ever answer "That job was
    /// taken" for.
    #[tokio::test]
    async fn claiming_a_job_expires_the_offers_made_to_everyone_else() {
        let (svc, rows, ids) = fanout();
        let (winner_user, winner_id) = ids[0];

        assert!(svc.claim(TENANT, winner_user, winner_id).await.unwrap());

        let stored = rows.0.lock().unwrap();
        let winner = stored.iter().find(|r| r.id == winner_id).unwrap();
        assert_eq!(winner.status, AssignmentStatus::Claimed);

        for (_, id) in ids.iter().skip(1) {
            let loser = stored.iter().find(|r| r.id == *id).unwrap();
            assert_eq!(
                loser.status,
                AssignmentStatus::Expired,
                "a losing offer must not stay in its courier's inbox",
            );
        }
    }

    /// A withdrawn job leaves every inbox, and touches no other job.
    #[tokio::test]
    async fn withdrawing_a_job_expires_every_open_offer_for_it() {
        let (svc, rows, ids) = fanout();
        let (user, _) = ids[0];
        let job = rows.0.lock().unwrap()[0].external_ref;
        let courier = rows.0.lock().unwrap()[0].courier_id;
        let other = CourierAssignment::offer_with_earnings(
            TENANT, courier, ProductKey::new("omnideliv"), Uuid::new_v4(), 4_000, 0, 0,
        );
        rows.0.lock().unwrap().push(other.clone());

        let n = svc.withdraw_offers(TENANT, &ProductKey::new("omnideliv"), job).await.unwrap();

        assert_eq!(n, 5);
        let remaining = svc.offers_for_user(TENANT, user).await.unwrap();
        assert_eq!(remaining.len(), 1, "only the unrelated job is left");
        assert_eq!(remaining[0].id, other.id);
    }

    /// A courier who already won the job keeps it: withdrawing is for offers,
    /// and recalling a courier is a person's job.
    #[tokio::test]
    async fn withdrawing_leaves_a_claimed_job_alone() {
        let (svc, rows, ids) = fanout();
        let (winner_user, winner_id) = ids[0];
        svc.claim(TENANT, winner_user, winner_id).await.unwrap();
        let job = rows.0.lock().unwrap()[0].external_ref;

        let n = svc.withdraw_offers(TENANT, &ProductKey::new("omnideliv"), job).await.unwrap();

        assert_eq!(n, 0, "the losers were already expired by the claim");
        let stored = rows.0.lock().unwrap();
        assert_eq!(
            stored.iter().find(|r| r.id == winner_id).unwrap().status,
            AssignmentStatus::Claimed,
        );
    }

    /// The inbox is what a courier actually sees.
    #[tokio::test]
    async fn a_losing_courier_sees_no_offer_afterwards() {
        let (svc, _, ids) = fanout();
        let (winner_user, winner_id) = ids[0];
        let (loser_user, _) = ids[1];

        assert!(!svc.offers_for_user(TENANT, loser_user).await.unwrap().is_empty());
        svc.claim(TENANT, winner_user, winner_id).await.unwrap();

        assert!(
            svc.offers_for_user(TENANT, loser_user).await.unwrap().is_empty(),
            "the offer is gone, so the app stops showing a job nobody can take",
        );
    }

    /// Only this job's siblings. Expiring by courier rather than by job would
    /// empty every inbox in the tenant on any claim.
    #[tokio::test]
    async fn an_unrelated_offer_is_left_alone() {
        let (svc, rows, ids) = fanout();
        let (winner_user, winner_id) = ids[0];
        let (loser_user, _) = ids[1];

        let other_courier = rows.0.lock().unwrap()[1].courier_id;
        let other = CourierAssignment::offer_with_earnings(
            TENANT, other_courier, ProductKey::new("omnideliv"), Uuid::new_v4(), 4_000, 0, 0,
        );
        rows.0.lock().unwrap().push(other.clone());

        svc.claim(TENANT, winner_user, winner_id).await.unwrap();

        let remaining = svc.offers_for_user(TENANT, loser_user).await.unwrap();
        assert_eq!(remaining.len(), 1, "the unrelated job must survive");
        assert_eq!(remaining[0].id, other.id);
    }

    /// Two couriers must not both hold one job — and before this change they
    /// could.
    ///
    /// `try_claim` is a CAS on `id` (`WHERE id = $1 AND status = 'offered'`)
    /// and the only unique index is per **courier**, not per job. So each of
    /// the five couriers in a fan-out could claim their *own* sibling row and
    /// every one of them would win: five `Claimed` rows, five
    /// `CourierEvent::Assigned` for the same `external_ref`, and five couriers
    /// whose milestone calls all pass the status gate, because their row really
    /// is `Claimed`.
    ///
    /// The status gate from the hardening work stopped a *loser* posting
    /// milestones on an `Offered` row. It could not help here: a second claimer
    /// was not a loser, they held a claim of their own.
    ///
    /// Retiring the siblings at the moment of the win is what leaves the second
    /// claim no `offered` row to swap.
    #[tokio::test]
    async fn a_second_courier_cannot_claim_a_job_already_taken() {
        let (svc, rows, ids) = fanout();
        let (first_user, first_id) = ids[0];
        let (second_user, second_id) = ids[1];

        assert!(svc.claim(TENANT, first_user, first_id).await.unwrap());
        assert!(
            !svc.claim(TENANT, second_user, second_id).await.unwrap(),
            "a job already held must not be claimable through a sibling offer",
        );

        let stored = rows.0.lock().unwrap();
        assert_eq!(
            stored.iter().filter(|r| r.status == AssignmentStatus::Claimed).count(),
            1,
            "exactly one courier may hold a job",
        );
        assert_eq!(
            stored.iter().find(|r| r.id == first_id).unwrap().status,
            AssignmentStatus::Claimed,
            "and it is the one who actually won it",
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Courier administration
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod courier_admin {
    use super::*;
    use crate::domain::entities::{Courier, CourierLocation, CourierStatus};
    use crate::domain::repositories::CourierRepository;
    use crate::infrastructure::db::{ClaimOutcome, CourierLedgerRepository, LocationRepository};
    use std::sync::Mutex;

    const TENANT: Uuid = Uuid::from_u128(21);
    const OTHER_TENANT: Uuid = Uuid::from_u128(22);
    const OPS: Uuid = Uuid::from_u128(23);

    struct Couriers(Mutex<Vec<Courier>>);

    #[async_trait::async_trait]
    impl CourierRepository for Couriers {
        async fn set_active(&self, t: Uuid, id: Uuid, active: bool, actor: Uuid) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.tenant_id == t && c.id == id) else { return Ok(false) };
            c.set_active(active, actor, chrono::Utc::now());
            Ok(true)
        }
        async fn set_status(&self, t: Uuid, id: Uuid, status: crate::domain::entities::CourierStatus) -> anyhow::Result<bool> {
            let mut rows = self.0.lock().unwrap();
            let Some(c) = rows.iter_mut().find(|c| c.tenant_id == t && c.id == id) else { return Ok(false) };
            c.status = status;
            Ok(true)
        }
        async fn record_position(&self, _: Uuid, _: Uuid, _: f64, _: f64)
            -> anyhow::Result<()> { Ok(()) }

        /// No compliance state in this fake. `false` is the honest answer —
        /// "no row matched" — and matches what the real repository returns for
        /// a user who is not a courier.
        async fn update_compliance(&self, _: Uuid, _: Uuid, _: &str, _: bool)
            -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter()
                .find(|c| c.id == id && c.tenant_id == tenant_id).cloned())
        }
        async fn find_by_user(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<Courier>> {
            Ok(self.0.lock().unwrap().iter()
                .find(|c| c.user_id == user_id && c.tenant_id == tenant_id).cloned())
        }
        async fn save(&self, courier: &Courier) -> anyhow::Result<()> {
            let mut rows = self.0.lock().unwrap();
            match rows.iter_mut().find(|c| c.id == courier.id) {
                Some(slot) => *slot = courier.clone(),
                None => rows.push(courier.clone()),
            }
            Ok(())
        }
        async fn find_available_near(&self, _: Uuid, _: f64, _: f64, _: f64, _: i64)
            -> anyhow::Result<Vec<Courier>> { Ok(vec![]) }
        async fn list_for_tenant(&self, tenant_id: Uuid, limit: i64, offset: i64)
            -> anyhow::Result<Vec<Courier>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|c| c.tenant_id == tenant_id)
                .skip(offset as usize)
                .take(limit as usize)
                .cloned()
                .collect())
        }
    }

    struct NoAssignments;
    #[async_trait::async_trait]
    impl AssignmentRepository for NoAssignments {
        async fn save(&self, _: &CourierAssignment) -> anyhow::Result<()> { Ok(()) }
        async fn try_claim(&self, _: Uuid, _: Uuid) -> anyhow::Result<ClaimOutcome> { Ok(ClaimOutcome::Lost) }
        async fn find_by_id(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierAssignment>> { Ok(None) }
        async fn complete_claimed(&self, _: Uuid, _: Uuid, _: chrono::DateTime<chrono::Utc>) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn record_collected(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn find_offered_for_courier(&self, _: Uuid, _: Uuid)
            -> anyhow::Result<Vec<CourierAssignment>> { Ok(vec![]) }
        async fn expire_other_offers(&self, _: Uuid, _: &ProductKey, _: Uuid, _: Uuid)
            -> anyhow::Result<u64> { Ok(0) }
    }

    struct NoLocations;
    #[async_trait::async_trait]
    impl LocationRepository for NoLocations {
        async fn record(&self, _: &CourierLocation) -> anyhow::Result<()> { Ok(()) }
        async fn latest(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<CourierLocation>> { Ok(None) }
        async fn recent(&self, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<Vec<CourierLocation>> { Ok(vec![]) }
    }

    struct NoLedgers;
    #[async_trait::async_trait]
    impl CourierLedgerRepository for NoLedgers {
        async fn find_open(&self, _: Uuid, _: Uuid, _: &str)
            -> anyhow::Result<Option<CourierLedger>> { Ok(None) }
        async fn save(&self, _: &CourierLedger) -> anyhow::Result<()> { Ok(()) }
        async fn cash_held_by_courier(&self, _: Uuid)
            -> anyhow::Result<std::collections::HashMap<Uuid, i64>> { Ok(Default::default()) }
        async fn find_all_open(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<CourierLedger>> { Ok(vec![]) }
        async fn entry_exists_for_job(&self, _: Uuid, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn entry_exists_for_job_kind(&self, _: Uuid, _: Uuid, _: crate::domain::entities::CourierEntryKind, _: Uuid)
            -> anyhow::Result<bool> { Ok(false) }
    }

    fn fixture() -> (DispatchService, Arc<Couriers>, Uuid) {
        let mut mine = Courier::new(
            TENANT, Uuid::new_v4(), "Ana".into(), "Cruz".into(), "+639170000021".into(),
        );
        mine.set_active(true, OPS, chrono::Utc::now());
        mine.go_available();
        let id = mine.id;

        // A courier belonging to somebody else entirely. field-ops has no
        // row-level security — the tenant bound into each query is the whole of
        // the isolation — so every list has to prove it.
        let mut theirs = Courier::new(
            OTHER_TENANT, Uuid::new_v4(), "Ben".into(), "Reyes".into(), "+639170000022".into(),
        );
        theirs.set_active(true, OPS, chrono::Utc::now());

        let couriers = Arc::new(Couriers(Mutex::new(vec![mine, theirs])));
        let svc = DispatchService::new(
            couriers.clone(),
            Arc::new(NoAssignments),
            Arc::new(NoLocations),
            Arc::new(NoLedgers),
            Arc::new(crate::infrastructure::messaging::NoopCourierEvents),
            Arc::new(NoExceptions),
            PayBounds::default(),
            CompliancePolicy::default(),
        );
        (svc, couriers, id)
    }

    #[tokio::test]
    async fn approving_a_signup_records_who_and_when_once() {
        let (svc, couriers, _) = fixture();
        let new = svc.register_courier(TENANT, Uuid::new_v4(), "N".into(), "S".into(), "+63".into())
            .await.unwrap();
        assert!(new.awaiting_approval());
        let stored = || couriers.0.lock().unwrap().iter().find(|c| c.id == new.id).unwrap().clone();

        assert!(svc.set_courier_active(TENANT, new.id, true, OPS).await.unwrap());
        let approved_at = stored().approved_at;
        assert!(approved_at.is_some());
        assert_eq!(stored().approved_by, Some(OPS));

        svc.set_courier_active(TENANT, new.id, false, Uuid::new_v4()).await.unwrap();
        svc.set_courier_active(TENANT, new.id, true, Uuid::new_v4()).await.unwrap();
        assert_eq!((stored().approved_at, stored().approved_by), (approved_at, Some(OPS)));
    }

    #[tokio::test]
    async fn ops_can_list_the_couriers_in_their_tenant() {
        let (svc, _, id) = fixture();

        let listed = svc.list_couriers(TENANT, 50, 0).await.unwrap();

        assert_eq!(listed.len(), 1, "another tenant's courier must never appear");
        assert_eq!(listed[0].id, id);
    }

    /// Suspension is ops' lever, and it is deliberately not the courier's own
    /// duty toggle: `is_dispatchable` requires **both**, so a suspended courier
    /// can flip themselves on duty all day and still never be offered a job.
    #[tokio::test]
    async fn suspending_a_courier_takes_them_out_of_dispatch_without_touching_duty() {
        let (svc, couriers, id) = fixture();

        assert!(svc.set_courier_active(TENANT, id, false, OPS).await.unwrap());

        let stored = couriers.0.lock().unwrap().iter().find(|c| c.id == id).unwrap().clone();
        assert!(!stored.is_active);
        assert!(!stored.is_dispatchable(false), "a suspended courier is not dispatchable");
        assert_eq!(
            stored.status,
            CourierStatus::Available,
            "their own duty flag is theirs; ops suspends, it does not clock them off",
        );
    }

    #[tokio::test]
    async fn reinstating_puts_a_courier_back_into_dispatch() {
        let (svc, couriers, id) = fixture();
        svc.set_courier_active(TENANT, id, false, OPS).await.unwrap();

        assert!(svc.set_courier_active(TENANT, id, true, OPS).await.unwrap());

        let stored = couriers.0.lock().unwrap().iter().find(|c| c.id == id).unwrap().clone();
        assert!(stored.is_dispatchable(false));
    }

    /// The tenant comes from the validated JWT, and this service has no
    /// row-level security — so an id from another tenant must read as absent,
    /// not as forbidden, exactly like every other route here.
    #[tokio::test]
    async fn a_courier_from_another_tenant_cannot_be_suspended() {
        let (svc, couriers, _) = fixture();
        let theirs = couriers.0.lock().unwrap()
            .iter().find(|c| c.tenant_id == OTHER_TENANT).unwrap().id;

        assert!(!svc.set_courier_active(TENANT, theirs, false, OPS).await.unwrap());

        assert!(
            couriers.0.lock().unwrap().iter().find(|c| c.id == theirs).unwrap().is_active,
            "the other tenant's courier must be untouched",
        );
    }
}

#[cfg(test)]
mod payout_disposition_tests {
    use super::{payout_disposition, PayoutDisposition};

    #[test]
    fn a_courier_owed_money_and_holding_none_is_paid() {
        assert_eq!(payout_disposition(3_500, 0), PayoutDisposition::Pay(3_500));
    }

    /// The rule the whole payout rail is built around: never hand money to
    /// someone who is still holding the platform's.
    #[test]
    fn holding_cash_blocks_a_payout_however_much_is_owed() {
        assert_eq!(
            payout_disposition(50_000, 100),
            PayoutDisposition::HoldingCash(100),
        );
    }

    #[test]
    fn nothing_owed_is_not_a_payout() {
        assert_eq!(payout_disposition(0, 0), PayoutDisposition::NothingOwed);
        assert_eq!(payout_disposition(-2_500, 0), PayoutDisposition::NothingOwed);
    }

    /// A courier in debt *and* holding cash is reported as holding cash: it is
    /// the actionable half. "Remit, then we will settle" is a thing ops can say;
    /// "your balance is negative" is not.
    #[test]
    fn holding_cash_is_reported_ahead_of_a_negative_balance() {
        assert_eq!(
            payout_disposition(-1_000, 4_000),
            PayoutDisposition::HoldingCash(4_000),
        );
    }
}
