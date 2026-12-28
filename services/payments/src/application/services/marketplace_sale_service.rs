//! What a partner is owed for an order paid by card, written when the job is
//! done: the price, less the company's commission.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_events::retry::Permanent;
use logisticos_types::TenantId;
use uuid::Uuid;

use crate::application::services::{InvoiceService, PaymentIntentService};
use crate::domain::repositories::{PaymentIntentRepository, ShipmentBillingDto, ShipmentBillingSource};
use crate::infrastructure::db::marketplace_ledger_repo::{CardSale, MarketplaceLedgerRepo};

/// 10 %, in basis points, of the final price before points.
pub const COMMISSION_BPS: i32 = 1000;

/// The card money held for one order.
#[derive(Debug, Clone)]
struct Paid {
    intent_id:     Uuid,
    cents:         i64,
    currency:      String,
    /// A refund already recorded on the payment.
    owed:          Option<i64>,
}

/// The outside calls of `settle`, in the order it makes them.
#[async_trait]
trait SaleSteps: Sync {
    async fn paid(&self) -> anyhow::Result<Option<Paid>>;
    async fn billing(&self) -> anyhow::Result<ShipmentBillingDto>;
    /// Returns the sale amount on the books.
    async fn book(&self, carrier_id: Uuid, awb: &str, currency: &str, sale_cents: i64, commission_cents: i64)
        -> anyhow::Result<i64>;
    async fn receipt(&self) -> anyhow::Result<()>;
    async fn give_back(&self, intent_id: Uuid, cents: i64) -> anyhow::Result<()>;
}

fn commission_on(price_cents: i64) -> i64 {
    let commission = i128::from(price_cents) * i128::from(COMMISSION_BPS) / 10_000;
    i64::try_from(commission).unwrap_or(i64::MAX)
}

/// Each step is safe to repeat, so a retried event runs from the top. `cash` is
/// what the driver reported taking, when the event can say.
async fn run(steps: &impl SaleSteps, cash: Option<i64>) -> anyhow::Result<bool> {
    let Some(paid) = steps.paid().await? else {
        return Ok(false);
    };
    // All of it is already going back, so there is no sale.
    if paid.owed.is_some_and(|owed| owed >= paid.cents) {
        return Ok(false);
    }
    let billing = steps.billing().await?;
    let Some(carrier_id) = billing.partner_carrier_id else {
        tracing::info!(shipment_id = %billing.shipment_id, intent_id = %paid.intent_id, "card payment on an order with no partner, nothing to book");
        return Ok(false);
    };
    if billing.paid_online_cents.is_some_and(|cents| cents != paid.cents) {
        tracing::warn!(
            shipment_id = %billing.shipment_id,
            intent_id = %paid.intent_id,
            booking_cents = ?billing.paid_online_cents,
            captured_cents = paid.cents,
            "the booking and the card payment disagree on the amount paid"
        );
    }
    let price = billing
        .fee_cents
        .filter(|p| *p > 0)
        .ok_or_else(|| Permanent(anyhow::anyhow!("shipment {} has no booked price", billing.shipment_id)))?;
    if !billing.currency.eq_ignore_ascii_case(&paid.currency) {
        return Err(Permanent(anyhow::anyhow!(
            "shipment {} is priced in {} but was paid in {}",
            billing.shipment_id,
            billing.currency,
            paid.currency
        ))
        .into());
    }
    if let Some(cash) = cash.filter(|c| price > paid.cents.saturating_add(*c)) {
        tracing::warn!(
            shipment_id = %billing.shipment_id,
            intent_id = %paid.intent_id,
            price_cents = price,
            card_cents = paid.cents,
            cash_cents = cash,
            "card and cash together are less than the final price"
        );
    }
    // A bigger box is paid partly in cash, so the card sale is what the card paid.
    // Points are owed to the partner apart from this, so commission counts them.
    let currency = paid.currency.to_ascii_uppercase();
    let booked = steps
        .book(carrier_id, &billing.awb, &currency, paid.cents.min(price), commission_on(price.saturating_add(billing.points_off_cents)))
        .await?;
    steps.receipt().await?;
    let difference = paid.cents - booked;
    match paid.owed {
        // The first refund recorded is the one sent, so this one cannot be.
        Some(owed) if owed != difference => tracing::error!(
            shipment_id = %billing.shipment_id,
            intent_id = %paid.intent_id,
            owed_cents = owed,
            difference_cents = difference,
            "another refund is already recorded on this payment: the office must check what the customer gets back"
        ),
        // Last: once refunded, the payment is no longer found as captured.
        _ if difference > 0 => steps.give_back(paid.intent_id, difference).await?,
        _ => {}
    }
    Ok(true)
}

pub struct MarketplaceSaleService {
    intents:  Arc<dyn PaymentIntentRepository>,
    /// `None` without a card gateway: a refund is recorded and sent once there is one.
    refunds:  Option<Arc<PaymentIntentService>>,
    billing:  Arc<dyn ShipmentBillingSource>,
    ledger:   MarketplaceLedgerRepo,
    invoices: Arc<InvoiceService>,
}

impl MarketplaceSaleService {
    pub fn new(
        intents:  Arc<dyn PaymentIntentRepository>,
        refunds:  Option<Arc<PaymentIntentService>>,
        billing:  Arc<dyn ShipmentBillingSource>,
        ledger:   MarketplaceLedgerRepo,
        invoices: Arc<InvoiceService>,
    ) -> Self {
        Self { intents, refunds, billing, ledger, invoices }
    }

    /// Books the sale of a finished job paid by card to a partner: entries,
    /// receipt, and the refund of anything paid above the final price. `false`
    /// when there is no such sale. `cash_cents` is `None` when the event cannot
    /// say what was collected.
    pub async fn settle(
        &self,
        tenant_id:   Uuid,
        shipment_id: Uuid,
        tenant_code: String,
        at:          DateTime<Utc>,
        cash_cents:  Option<i64>,
    ) -> anyhow::Result<bool> {
        run(&Job { svc: self, tenant_id, shipment_id, tenant_code, at }, cash_cents).await
    }
}

struct Job<'a> {
    svc:         &'a MarketplaceSaleService,
    tenant_id:   Uuid,
    shipment_id: Uuid,
    tenant_code: String,
    at:          DateTime<Utc>,
}

#[async_trait]
impl SaleSteps for Job<'_> {
    async fn paid(&self) -> anyhow::Result<Option<Paid>> {
        let intent = self
            .svc
            .intents
            .find_captured_by_reference("shipping_fee", "shipment", self.shipment_id)
            .await?;
        Ok(intent.filter(|i| i.tenant_id == self.tenant_id).map(|i| Paid {
            intent_id:     i.id,
            cents:         i.captured_or_full(),
            owed:          i.refund_requested_at.map(|_| i.refund_requested_cents.unwrap_or_else(|| i.captured_or_full())),
            currency:      i.currency,
        }))
    }

    async fn billing(&self) -> anyhow::Result<ShipmentBillingDto> {
        self.svc.billing.fetch(self.shipment_id).await
    }

    async fn book(&self, carrier_id: Uuid, awb: &str, currency: &str, sale_cents: i64, commission_cents: i64)
        -> anyhow::Result<i64>
    {
        self.svc
            .ledger
            .record(&CardSale {
                tenant_id:      self.tenant_id,
                carrier_id,
                shipment_id:    self.shipment_id,
                awb:            awb.to_owned(),
                currency:       currency.to_owned(),
                sale_cents,
                commission_cents,
                commission_bps: COMMISSION_BPS,
                occurred_at:    self.at,
            })
            .await
    }

    async fn receipt(&self) -> anyhow::Result<()> {
        let tenant = TenantId::from_uuid(self.tenant_id);
        let issued = self
            .svc
            .invoices
            .issue_pickup_receipt(&tenant, self.shipment_id, self.tenant_code.clone(), self.at)
            .await
            .map_err(|e| anyhow::anyhow!("Payment receipt for a card sale failed: {e:?}"))?;
        // Another call may be raising it and not have published it yet. If this
        // one went on to refund, a retry of that one would never get back here.
        anyhow::ensure!(
            issued.is_some() || !self.svc.invoices.receipt_unannounced(&tenant, self.shipment_id).await?,
            "the receipt of shipment {} is not announced yet",
            self.shipment_id
        );
        Ok(())
    }

    async fn give_back(&self, intent_id: Uuid, cents: i64) -> anyhow::Result<()> {
        self.svc.intents.mark_refund_requested(intent_id, Some(cents)).await?;
        if let Some(refunds) = &self.svc.refunds {
            if let Err(e) = refunds.refund(intent_id).await {
                tracing::error!(intent_id = %intent_id, error = %e, "refund of the price difference failed, the sweep retries it");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct Fake {
        paid:    Option<Paid>,
        partner: Option<Uuid>,
        price:   Option<i64>,
        points:  i64,
        /// The sale already on the books, from an earlier run.
        booked:  Option<i64>,
        fails:   Option<&'static str>,
        calls:   Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(paid_cents: i64, price: i64) -> Self {
            Self {
                paid:    Some(Paid {
                    intent_id:     Uuid::new_v4(),
                    cents:         paid_cents,
                    currency:      "AED".into(),
                    owed:          None,
                }),
                partner: Some(Uuid::new_v4()),
                price:   Some(price),
                points:  0,
                booked:  None,
                fails:   None,
                calls:   Mutex::default(),
            }
        }

        fn call(&self, step: &'static str, detail: String) -> anyhow::Result<()> {
            self.calls.lock().expect("calls").push(format!("{step}{detail}"));
            anyhow::ensure!(self.fails != Some(step), "{step} failed");
            Ok(())
        }

        async fn run(&self) -> (anyhow::Result<bool>, Vec<String>) {
            let done = run(self, None).await;
            (done, std::mem::take(&mut *self.calls.lock().expect("calls")))
        }
    }

    #[async_trait]
    impl SaleSteps for Fake {
        async fn paid(&self) -> anyhow::Result<Option<Paid>> {
            self.call("paid", String::new())?;
            Ok(self.paid.clone())
        }
        async fn billing(&self) -> anyhow::Result<ShipmentBillingDto> {
            self.call("billing", String::new())?;
            Ok(ShipmentBillingDto {
                shipment_id:          Uuid::new_v4(),
                awb:                  "A".into(),
                merchant_id:          Uuid::new_v4(),
                currency:             "AED".into(),
                base_freight_cents:   1,
                fuel_surcharge_cents: 0,
                insurance_cents:      0,
                total_cents:          1,
                fee_cents:            self.price,
                service_code:         None,
                booked_by_customer:   Some(true),
                booker_name:          None,
                booker_phone:         None,
                booker_email:         None,
                partner_carrier_id:   self.partner,
                paid_online_cents:    None,
                points_off_cents:     self.points,
            })
        }
        async fn book(&self, _carrier: Uuid, _awb: &str, currency: &str, sale: i64, commission: i64)
            -> anyhow::Result<i64>
        {
            self.call("book", format!(" {currency} {sale} {commission}"))?;
            Ok(self.booked.unwrap_or(sale))
        }
        async fn receipt(&self) -> anyhow::Result<()> {
            self.call("receipt", String::new())
        }
        async fn give_back(&self, _intent: Uuid, cents: i64) -> anyhow::Result<()> {
            self.call("give_back", format!(" {cents}"))
        }
    }

    #[tokio::test]
    async fn the_price_is_booked_less_ten_percent_then_receipted() {
        let (done, calls) = Fake::new(48_500, 48_500).run().await;
        assert!(done.expect("settled"));
        assert_eq!(calls, ["paid", "billing", "book AED 48500 4850", "receipt"]);
    }

    #[tokio::test]
    async fn a_bigger_box_books_the_card_money_and_commission_on_the_final_price() {
        let (_, calls) = Fake::new(48_500, 60_000).run().await;
        assert_eq!(calls, ["paid", "billing", "book AED 48500 6000", "receipt"]);
    }

    /// The company owes the partner the points, so the partner gets the whole
    /// price and pays commission on all of it.
    #[tokio::test]
    async fn commission_is_on_the_price_before_points() {
        let mut fake = Fake::new(48_050, 48_050);
        fake.points = 450;
        let (_, calls) = fake.run().await;
        assert_eq!(calls, ["paid", "billing", "book AED 48050 4850", "receipt"]);
    }

    #[tokio::test]
    async fn a_smaller_box_returns_the_difference_last() {
        let (_, calls) = Fake::new(48_500, 40_000).run().await;
        assert_eq!(calls, ["paid", "billing", "book AED 40000 4000", "receipt", "give_back 8500"]);
    }

    #[tokio::test]
    async fn the_difference_is_measured_from_what_was_first_booked() {
        let mut fake = Fake::new(48_500, 30_000);
        fake.booked = Some(40_000);
        let (_, calls) = fake.run().await;
        assert_eq!(calls.last().map(String::as_str), Some("give_back 8500"));
    }

    #[test]
    fn commission_is_rounded_down_and_cannot_overflow() {
        assert_eq!(commission_on(48_509), 4_850);
        assert_eq!(commission_on(9), 0);
        assert_eq!(commission_on(i64::MAX), i64::MAX / 10);
    }

    #[tokio::test]
    async fn it_stops_without_card_money_or_a_partner() {
        let mut cash = Fake::new(1, 1);
        cash.paid = None;
        let (done, calls) = cash.run().await;
        assert!(!done.expect("cash"));
        assert_eq!(calls, ["paid"]);

        let mut own = Fake::new(48_500, 48_500);
        own.partner = None;
        let (done, calls) = own.run().await;
        assert!(!done.expect("no partner"));
        assert_eq!(calls, ["paid", "billing"]);
    }

    #[tokio::test]
    async fn another_currency_or_no_price_books_nothing_and_is_not_retried() {
        let mut other = Fake::new(48_500, 48_500);
        other.paid.as_mut().expect("paid").currency = "PHP".into();
        let mut unpriced = Fake::new(48_500, 48_500);
        unpriced.price = None;
        for fake in [other, unpriced] {
            let (done, calls) = fake.run().await;
            assert!(Permanent::is(&done.expect_err("refused")));
            assert_eq!(calls, ["paid", "billing"]);
        }
    }

    fn owing(paid: i64, price: i64, owed: i64) -> Fake {
        let mut fake = Fake::new(paid, price);
        fake.paid.as_mut().expect("paid").owed = Some(owed);
        fake
    }

    #[tokio::test]
    async fn a_refund_of_everything_already_owed_is_no_sale() {
        for owed in [48_500, 50_000] {
            let (done, calls) = owing(48_500, 40_000, owed).run().await;
            assert!(!done.expect("returned"));
            assert_eq!(calls, ["paid"], "{owed}");
        }
    }

    #[tokio::test]
    async fn another_amount_already_owed_is_left_as_it_is() {
        // Smaller and larger than the difference, and with no difference at all.
        for (price, owed) in [(40_000, 1_000), (40_000, 9_000), (48_500, 1_000)] {
            let (done, calls) = owing(48_500, price, owed).run().await;
            assert!(done.expect("booked"));
            assert_eq!(calls.len(), 4, "{calls:?}");
            assert_eq!(calls.last().map(String::as_str), Some("receipt"));
        }
    }

    #[tokio::test]
    async fn the_same_amount_already_owed_is_the_ordinary_retry() {
        let (_, calls) = owing(48_500, 40_000, 8_500).run().await;
        assert_eq!(calls.last().map(String::as_str), Some("give_back 8500"));
    }

    #[tokio::test]
    async fn the_currency_is_booked_in_capitals() {
        let mut fake = Fake::new(48_500, 48_500);
        fake.paid.as_mut().expect("paid").currency = "aed".into();
        let (_, calls) = fake.run().await;
        assert_eq!(calls[2], "book AED 48500 4850");
    }

    /// A failed step is an error, so the event is retried, and nothing after it
    /// runs. The refund comes last: it ends the search for a captured payment.
    #[tokio::test]
    async fn a_failed_step_stops_the_later_ones() {
        for (fails, ran) in [("paid", 1), ("billing", 2), ("book", 3), ("receipt", 4), ("give_back", 5)] {
            let mut fake = Fake::new(48_500, 40_000);
            fake.fails = Some(fails);
            let (done, calls) = fake.run().await;
            assert!(done.is_err(), "{fails}");
            assert_eq!(calls.len(), ran, "{fails}: {calls:?}");
        }
    }
}
