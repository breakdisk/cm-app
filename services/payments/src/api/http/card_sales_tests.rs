//! Card sales from the captured payment to the partner's statement, against a
//! real database. Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::{Arc, Mutex};

use axum::{body::Body, http::Request, http::StatusCode};
use chrono::{Duration, Utc};
use logisticos_auth::rbac::default_permissions_for_role;
use logisticos_events::producer::KafkaProducer;
use logisticos_events::topics;
use sqlx::PgPool;
use tower::ServiceExt;

use super::*;
use crate::application::services::{CodService, InvoiceService, MarketplaceSaleService, PaymentIntentService};
use crate::domain::entities::PaymentIntent;
use crate::domain::repositories::payment_gateway::{
    CreateSessionRequest, GatewaySession, OrderOutcome, PaymentGateway, WebhookEvent,
};
use crate::domain::repositories::{PaymentIntentRepository, ShipmentBillingDto, ShipmentBillingSource};
use crate::infrastructure::db::{
    PgCodRepository, PgDriverLedgerRepository, PgPaymentIntentRepository,
};
use crate::infrastructure::messaging::pickup_consumer::handle_pickup_captured;
use crate::infrastructure::messaging::pod_consumer::handle_pod_captured;
use crate::infrastructure::messaging::test_support::{awb, invoice_service_billed, pool, Broker};

const SECRET: &str = "test-secret-test-secret-test-secret";

/// Every shipment is one partner's, booked at one price.
struct Intake {
    partner:  Option<Uuid>,
    price:    i64,
    currency: &'static str,
    customer: Uuid,
}

#[async_trait::async_trait]
impl ShipmentBillingSource for Intake {
    async fn fetch(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingDto> {
        Ok(ShipmentBillingDto {
            shipment_id,
            awb: awb(),
            merchant_id: self.customer,
            currency: self.currency.into(),
            base_freight_cents: self.price,
            fuel_surcharge_cents: 0,
            insurance_cents: 0,
            total_cents: self.price,
            fee_cents: Some(self.price),
            service_code: Some("express".into()),
            booked_by_customer: Some(true),
            booker_name: None,
            booker_phone: None,
            booker_email: None,
            partner_carrier_id: self.partner,
            paid_online_cents: None,
            points_off_cents: 0,
        })
    }
}

/// One shipment, and the services that hear it was picked up or delivered.
struct World {
    pool:     PgPool,
    tenant:   Uuid,
    shipment: Uuid,
    partner:  Uuid,
    invoices: Arc<InvoiceService>,
    sales:    Arc<MarketplaceSaleService>,
    cod:      Arc<CodService>,
    ledger:   MarketplaceLedgerRepo,
    intake:   Arc<Intake>,
    broker:   Broker,
}

async fn world(price: i64, currency: &'static str, has_partner: bool) -> Option<World> {
    let pool = pool().await?;
    let broker = Broker::start(&[topics::INVOICE_GENERATED, topics::COD_COLLECTED]);
    let partner = Uuid::new_v4();
    let intake = Arc::new(Intake {
        partner: has_partner.then_some(partner),
        price,
        currency,
        customer: Uuid::new_v4(),
    });
    let invoices = invoice_service_billed(&pool, &broker.addr, intake.clone());
    let ledger = MarketplaceLedgerRepo::new(pool.clone());
    let sales = Arc::new(MarketplaceSaleService::new(
        Arc::new(PgPaymentIntentRepository::new(pool.clone())),
        None,
        intake.clone(),
        ledger.clone(),
        invoices.clone(),
    ));
    let cod = Arc::new(CodService::new(
        Arc::new(PgCodRepository::new(pool.clone())),
        intake.clone(),
        Arc::new(KafkaProducer::new(&broker.addr).expect("producer")),
    ));
    Some(World {
        pool,
        tenant: Uuid::new_v4(),
        shipment: Uuid::new_v4(),
        partner,
        invoices,
        sales,
        cod,
        ledger,
        intake,
        broker,
    })
}

impl World {
    async fn paid_by_card(&self, cents: i64) -> Uuid {
        let mut intent = PaymentIntent::new(
            self.tenant,
            "shipping_fee",
            "shipment",
            self.shipment,
            cents,
            "AED",
            "network_international",
            Duration::minutes(30),
        )
        .with_gateway_order_ref(Uuid::new_v4().to_string());
        intent.capture(Uuid::new_v4().to_string()).expect("capture");
        PgPaymentIntentRepository::new(self.pool.clone()).save(&intent).await.expect("intent");
        intent.id
    }

    /// The box is picked up, with nothing left to collect.
    async fn picked_up(&self) -> anyhow::Result<()> {
        let event = json!({ "data": {
            "pop_id": Uuid::new_v4(), "shipment_id": self.shipment, "task_id": Uuid::new_v4(),
            "tenant_id": self.tenant, "driver_id": Uuid::new_v4(),
            "geofence_verified": true, "barcode_scanned": true,
            "service_code": "express", "captured_at": Utc::now().to_rfc3339(),
        }});
        let ledger = Arc::new(PgDriverLedgerRepository::new(self.pool.clone()));
        handle_pickup_captured(ledger, self.invoices.clone(), self.sales.clone(), event).await
    }

    async fn delivered(&self) -> anyhow::Result<()> {
        let event = json!({ "tenant_id": self.tenant, "data": {
            "pod_id": Uuid::new_v4(), "shipment_id": self.shipment, "driver_id": Uuid::new_v4(),
            "captured_at": Utc::now().to_rfc3339(), "cod_amount_cents": 0,
        }});
        handle_pod_captured(self.cod.clone(), self.invoices.clone(), self.sales.clone(), event).await
    }

    /// `(type, amount)` of every row, and the balance.
    async fn books(&self) -> (Vec<(String, i64)>, i64) {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT entry_type, amount_cents FROM payments.marketplace_ledger_entries \
             WHERE tenant_id = $1 ORDER BY entry_type",
        )
        .bind(self.tenant)
        .fetch_all(&self.pool)
        .await
        .expect("rows");
        let balances = self.ledger.balances(self.tenant, self.partner).await.expect("balances");
        (rows, balances.iter().map(|b| b.balance_cents).sum())
    }

    async fn refund_owed(&self, intent: Uuid) -> Option<i64> {
        PgPaymentIntentRepository::new(self.pool.clone())
            .find_by_id(intent)
            .await
            .expect("read")
            .expect("intent")
            .refund_requested_cents
    }

    async fn receipts(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM payments.invoices WHERE tenant_id = $1 AND shipment_id = $2")
            .bind(self.tenant)
            .bind(self.shipment)
            .fetch_one(&self.pool)
            .await
            .expect("receipts")
    }
}

fn rows(sale: i64, commission: i64) -> Vec<(String, i64)> {
    vec![("card_sale".into(), sale), ("commission".into(), -commission)]
}

#[tokio::test]
async fn a_card_sale_is_owed_less_ten_percent() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    let intent = w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");
    assert_eq!(w.books().await, (rows(48_500, 4_850), 43_650));
    assert_eq!(w.refund_owed(intent).await, None);
    let keys: Vec<(String, Option<i32>)> = sqlx::query_as(
        "SELECT idempotency_key, commission_bps FROM payments.marketplace_ledger_entries \
         WHERE tenant_id = $1 ORDER BY idempotency_key",
    )
    .bind(w.tenant)
    .fetch_all(&w.pool)
    .await
    .expect("keys");
    assert_eq!(
        keys,
        [(format!("commission:{}", w.shipment), Some(1000)), (format!("sale:{}", w.shipment), None)]
    );
}

#[tokio::test]
async fn the_same_event_twice_books_once() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    w.paid_by_card(48_500).await;
    w.picked_up().await.expect("first");
    w.picked_up().await.expect("again");
    w.delivered().await.expect("delivered later");
    assert_eq!(w.books().await, (rows(48_500, 4_850), 43_650));
    assert_eq!(w.receipts().await, 1);
}

#[tokio::test]
async fn a_bigger_box_at_the_door() {
    let Some(w) = world(60_000, "AED", true).await else { return };
    let intent = w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");
    assert_eq!(w.books().await, (rows(48_500, 6_000), 42_500));
    assert_eq!(w.refund_owed(intent).await, None);
}

#[tokio::test]
async fn a_smaller_box_at_the_door() {
    let Some(w) = world(40_000, "AED", true).await else { return };
    let intent = w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");
    w.picked_up().await.expect("again");
    assert_eq!(w.books().await, (rows(40_000, 4_000), 36_000));
    assert_eq!(w.refund_owed(intent).await, Some(8_500));
}

#[tokio::test]
async fn two_calls_at_the_same_time_book_once() {
    let Some(w) = world(40_000, "AED", true).await else { return };
    let intent = w.paid_by_card(48_500).await;
    let (a, b) = tokio::join!(w.picked_up(), w.picked_up());
    // One may find the other's receipt still unpublished, and is retried.
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    w.picked_up().await.expect("retry");
    assert_eq!(w.books().await, (rows(40_000, 4_000), 36_000));
    assert_eq!(w.receipts().await, 1);
    assert_eq!(w.refund_owed(intent).await, Some(8_500));
}

/// Counts what it is asked to return.
#[derive(Default)]
struct Bank(Mutex<Vec<i64>>);

#[async_trait::async_trait]
impl PaymentGateway for Bank {
    async fn create_session(&self, _req: CreateSessionRequest<'_>) -> anyhow::Result<GatewaySession> {
        anyhow::bail!("not used")
    }
    fn verify_webhook(&self, _h: &reqwest::header::HeaderMap, _b: &[u8]) -> anyhow::Result<WebhookEvent> {
        anyhow::bail!("not used")
    }
    async fn refund(&self, _order: &str, _payment: &str, cents: i64, _currency: &str) -> anyhow::Result<()> {
        self.0.lock().expect("bank").push(cents);
        Ok(())
    }
    async fn order_outcome(&self, _order: &str) -> anyhow::Result<OrderOutcome> {
        anyhow::bail!("not used")
    }
    async fn capture(&self, _o: &str, _p: &str, _a: i64, _c: &str) -> anyhow::Result<String> {
        anyhow::bail!("not used")
    }
    async fn void(&self, _order: &str, _payment: &str) -> anyhow::Result<()> {
        anyhow::bail!("not used")
    }
}

#[tokio::test]
async fn a_repeat_after_the_refund_changes_nothing() {
    let Some(mut w) = world(40_000, "AED", true).await else { return };
    let bank = Arc::new(Bank::default());
    let intents = Arc::new(PgPaymentIntentRepository::new(w.pool.clone()));
    let refunds = Arc::new(PaymentIntentService::new(
        intents.clone(),
        bank.clone(),
        Arc::new(KafkaProducer::new(&w.broker.addr).expect("producer")),
    ));
    w.sales = Arc::new(MarketplaceSaleService::new(
        intents,
        Some(refunds),
        w.intake.clone(),
        w.ledger.clone(),
        w.invoices.clone(),
    ));
    w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");
    w.picked_up().await.expect("again");
    w.delivered().await.expect("delivered");
    assert_eq!(*bank.0.lock().expect("bank"), [8_500]);
    assert_eq!(w.books().await, (rows(40_000, 4_000), 36_000));
    assert_eq!(w.receipts().await, 1);
}

#[tokio::test]
async fn the_books_cannot_be_changed_or_removed() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");
    for sql in [
        "UPDATE payments.marketplace_ledger_entries SET amount_cents = 1 WHERE tenant_id = $1",
        "DELETE FROM payments.marketplace_ledger_entries WHERE tenant_id = $1",
    ] {
        let refused = sqlx::query(sql).bind(w.tenant).execute(&w.pool).await.expect_err("refused");
        assert!(refused.to_string().contains("append-only"), "{refused}");
    }
    assert_eq!(w.books().await, (rows(48_500, 4_850), 43_650));
}

#[tokio::test]
async fn packing_paid_by_card_is_booked_when_delivered() {
    let Some(w) = world(4_500, "AED", true).await else { return };
    w.paid_by_card(4_500).await;
    w.delivered().await.expect("delivered");
    w.delivered().await.expect("again");
    assert_eq!(w.books().await, (rows(4_500, 450), 4_050));
    assert_eq!(w.receipts().await, 1);
}

#[tokio::test]
async fn a_box_paid_by_card_gets_its_receipt_at_pickup() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    w.paid_by_card(48_500).await;
    assert_eq!(w.receipts().await, 0);
    w.picked_up().await.expect("pickup");
    assert_eq!(w.receipts().await, 1);
}

#[tokio::test]
async fn a_cash_box_and_a_booking_without_a_partner_book_nothing() {
    let Some(cash) = world(48_500, "AED", true).await else { return };
    cash.picked_up().await.expect("pickup");
    assert_eq!(cash.books().await, (vec![], 0));
    assert_eq!(cash.receipts().await, 0);

    let Some(own) = world(48_500, "AED", false).await else { return };
    let intent = own.paid_by_card(48_500).await;
    own.picked_up().await.expect("pickup");
    assert_eq!(own.books().await, (vec![], 0));
    assert_eq!(own.receipts().await, 0);
    assert_eq!(own.refund_owed(intent).await, None);
}

#[tokio::test]
async fn another_currency_than_the_payment_is_an_error() {
    let Some(w) = world(48_500, "PHP", true).await else { return };
    w.paid_by_card(48_500).await;
    assert!(w.picked_up().await.is_err());
    assert_eq!(w.books().await, (vec![], 0));
}

async fn get_as(w: &World, role: &str, pid: Option<Uuid>, uri: &str) -> (StatusCode, Value) {
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86400));
    let claims = Claims::new(
        Uuid::new_v4(),
        w.tenant,
        "demo".into(),
        "growth".into(),
        "x@example.com".into(),
        vec![role.into()],
        default_permissions_for_role(role).iter().map(|p| (*p).to_owned()).collect(),
        3600,
    )
    .with_partner(pid);
    let token = jwt.issue_access_token(claims).expect("token");
    let request = Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    let response = router(w.ledger.clone(), jwt).oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_partner_reads_only_its_own_rows() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    w.paid_by_card(48_500).await;
    w.picked_up().await.expect("pickup");

    let uri = format!("/v1/card-sales/me?carrier_id={}", w.partner);
    let (status, mine) = get_as(&w, "partner", Some(w.partner), &uri).await;
    assert_eq!((status, mine["total"].as_i64()), (StatusCode::OK, Some(2)), "{mine}");
    assert_eq!(mine["balances"], json!([{ "currency": "AED", "balance_cents": 43_650 }]));

    // Naming another partner changes nothing.
    let (status, other) = get_as(&w, "partner", Some(Uuid::new_v4()), &uri).await;
    assert_eq!((status, other["total"].as_i64()), (StatusCode::OK, Some(0)), "{other}");

    for (role, pid) in [("merchant", None), ("admin", None), ("store_manager", Some(w.partner)), ("driver", Some(w.partner))] {
        let (status, _) = get_as(&w, role, pid, "/v1/card-sales/me").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
    }
}

#[tokio::test]
async fn a_partner_token_is_refused_the_company_list() {
    let Some(w) = world(48_500, "AED", true).await else { return };
    let uri = format!("/v1/card-sales?carrier_id={}", w.partner);
    for (role, pid) in [
        ("partner", Some(w.partner)),
        ("partner", None),
        ("store_manager", Some(w.partner)),
        ("finance", Some(w.partner)),
        ("merchant", None),
    ] {
        let (status, _) = get_as(&w, role, pid, &uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
    }
    for role in ["finance", "admin", "tenant_admin"] {
        let (status, body) = get_as(&w, role, None, &uri).await;
        assert_eq!(status, StatusCode::OK, "{role} {body}");
    }
}
