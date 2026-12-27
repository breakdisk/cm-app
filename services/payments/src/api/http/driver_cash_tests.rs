//! Driver cash from delivery to merchant payout, against a real database.
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::NaiveDate;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::{ClientConfig, Message, Offset, TopicPartitionList};
use logisticos_auth::claims::Claims;
use logisticos_auth::jwt::JwtService;
use logisticos_auth::rbac::default_permissions_for_role;
use logisticos_events::producer::KafkaProducer;
use logisticos_events::topics;
use logisticos_types::{invoice::InvoiceType, InvoiceId};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use super::{router, AppState};
use crate::application::commands::CreateCodBatchCommand;
use crate::application::services::invoice_service::InvoiceSequenceSource;
use crate::application::services::*;
use crate::domain::repositories::{ShipmentBillingDto, ShipmentBillingSource};
use crate::infrastructure::db::*;
use crate::infrastructure::messaging::pickup_consumer::handle_pickup_captured;
use crate::infrastructure::messaging::pod_consumer::handle_pod_captured;
use crate::infrastructure::messaging::test_support::{pool, Broker};

struct Sequence;

#[async_trait::async_trait]
impl InvoiceSequenceSource for Sequence {
    async fn next_sequence(&self, _t: InvoiceType, _c: &str, _p: NaiveDate) -> anyhow::Result<u32> {
        Ok(u32::try_from(Uuid::new_v4().as_u128() % 99_999).unwrap_or(0) + 1)
    }
}

/// Every shipment belongs to one merchant and, when priced, was booked at one price.
struct Intake(Uuid, Option<i64>);

#[async_trait::async_trait]
impl ShipmentBillingSource for Intake {
    async fn fetch(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingDto> {
        Ok(ShipmentBillingDto {
            shipment_id,
            awb: crate::infrastructure::messaging::test_support::awb(),
            merchant_id: self.0,
            currency: "PHP".into(),
            base_freight_cents: self.1.unwrap_or(1_000),
            fuel_surcharge_cents: 0,
            insurance_cents: 0,
            total_cents: self.1.unwrap_or(1_000),
            fee_cents: self.1,
            service_code: Some("balikbayan".into()),
            booked_by_customer: Some(true),
            booker_name: None,
            booker_phone: None,
            booker_email: Some("booker@test.invalid".into()),
            partner_carrier_id: None,
            paid_online_cents: None,
            points_off_cents: 0,
        })
    }
}

struct App {
    router:   axum::Router,
    jwt:      Arc<JwtService>,
    pool:     PgPool,
    cod:      Arc<CodService>,
    batches:  Arc<CodRemittanceService>,
    invoices: Arc<InvoiceService>,
    merchant: Uuid,
    broker:   Broker,
}

fn app(pool: PgPool) -> App {
    app_priced(pool, None)
}

fn app_priced(pool: PgPool, fee: Option<i64>) -> App {
    let merchant = Uuid::new_v4();
    app_sourced(pool, merchant, Arc::new(Intake(merchant, fee)))
}

fn app_sourced(pool: PgPool, merchant: Uuid, intake: Arc<dyn ShipmentBillingSource>) -> App {
    let broker = Broker::start(&[topics::COD_COLLECTED, topics::COD_REMITTED, topics::INVOICE_GENERATED]);
    let kafka = Arc::new(KafkaProducer::new(&broker.addr).expect("producer"));
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let invoices = Arc::new(PgInvoiceRepository::new(pool.clone()));
    let cod = Arc::new(PgCodRepository::new(pool.clone()));
    let wallets = Arc::new(PgWalletRepository::new(pool.clone()));
    let accounts = Arc::new(PgMerchantBillingAccountRepository::new(pool.clone()));
    let invoice_service = Arc::new(InvoiceService::new(invoices, kafka.clone(), Arc::new(Sequence), intake.clone()));
    let cod_service = Arc::new(CodService::new(cod.clone(), intake.clone(), kafka.clone()));
    let cod_remittance_service = Arc::new(CodRemittanceService::new(
        cod,
        Arc::new(PgCodRemittanceBatchRepository::new(pool.clone())),
        kafka.clone(),
        accounts.clone(),
    ));
    let merchants = Arc::new(crate::infrastructure::http::OrderIntakeClient::new("http://127.0.0.1:1"));
    let state = Arc::new(AppState {
        invoice_service: invoice_service.clone(),
        cod_service: cod_service.clone(),
        cod_remittance_service: cod_remittance_service.clone(),
        wallet_service: Arc::new(WalletService::new(wallets.clone())),
        billing_service: Arc::new(BillingAggregationService::new(
            Arc::new(PgBillingRunRepository::new(pool.clone())),
            merchants,
            invoice_service.clone(),
        )),
        jwt: jwt.clone(),
        merchant_billing_account_repo: accounts,
        commission_query: Arc::new(crate::application::queries::CommissionBreakdownQuery::new(pool.clone())),
        partner_bonus_repo: Arc::new(partner_bonus_repo::PgPartnerBonusRepo::new(pool.clone())),
        withdrawal_service: Arc::new(WithdrawalService::new(
            wallets,
            Arc::new(PgWithdrawalRequestRepository::new(pool.clone())),
            kafka.clone(),
        )),
        pdf_renderer: None,
        driver_ledger_repo: Arc::new(PgDriverLedgerRepository::new(pool.clone())),
        driver_cash: Arc::new(PgDriverCashRepository::new(pool.clone())),
        payment_intent_service: None,
        subscription_service: Arc::new(SubscriptionService::new(
            Arc::new(PgSubscriptionRepository::new(pool.clone())),
            None,
            None,
            kafka,
            "http://localhost".into(),
        )),
    });
    App {
        router: router(state),
        jwt,
        pool,
        cod: cod_service,
        batches: cod_remittance_service,
        invoices: invoice_service,
        merchant,
        broker,
    }
}

impl App {
    fn sales(&self) -> Arc<MarketplaceSaleService> {
        crate::infrastructure::messaging::test_support::no_card_sales(&self.pool, self.invoices.clone())
    }

    fn token(&self, tenant: Uuid, role: &str, partner: Option<Uuid>) -> String {
        let permissions = default_permissions_for_role(role).into_iter().map(str::to_owned).collect();
        let claims = Claims::new(
            Uuid::new_v4(), tenant, "t".into(), "business".into(), "a@test.invalid".into(),
            vec![role.to_owned()], permissions, 3600,
        )
        .with_partner(partner);
        self.jwt.issue_access_token(claims).expect("token")
    }

    async fn call(&self, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        let response = self.router.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Every `cod.collected` of this tenant that reached the broker.
    fn published(&self, tenant: Uuid) -> Vec<Value> {
        self.published_on(topics::COD_COLLECTED, tenant)
    }

    fn published_on(&self, topic: &str, tenant: Uuid) -> Vec<Value> {
        let consumer: BaseConsumer = ClientConfig::new()
            .set("bootstrap.servers", &self.broker.addr)
            .set("group.id", Uuid::new_v4().to_string())
            .create()
            .expect("consumer");
        let mut at = TopicPartitionList::new();
        at.add_partition_offset(topic, 0, Offset::Beginning).expect("offset");
        consumer.assign(&at).expect("assign");
        let mut events = Vec::new();
        while let Some(message) = consumer.poll(Duration::from_secs(2)) {
            let payload = message.expect("message").payload().expect("payload").to_vec();
            let event: Value = serde_json::from_slice(&payload).expect("json");
            if event["tenant_id"] == json!(tenant) {
                events.push(event);
            }
        }
        events
    }

    async fn announced(&self, shipment: Uuid) -> (Uuid, bool) {
        sqlx::query_as("SELECT id, announced FROM payments.cod_collections WHERE shipment_id = $1")
            .bind(shipment)
            .fetch_one(&self.pool).await.expect("cod row")
    }

    async fn pod(&self, event: &Value) {
        handle_pod_captured(self.cod.clone(), self.invoices.clone(), self.sales(), event.clone())
            .await
            .expect("pod.captured");
    }

    /// A delivery on which the driver took `cents` in cash.
    async fn deliver(&self, tenant: Uuid, driver: Uuid, cents: i64) -> Uuid {
        let event = pod_event(tenant, driver, cents);
        self.pod(&event).await;
        shipment_of(&event)
    }

    async fn hand_in(&self, token: &str, driver: Uuid, cents: i64, key: &str) -> (StatusCode, Value) {
        let uri = format!("/v1/driver-cash/{driver}/hand-ins");
        self.call("POST", &uri, token, json!({ "amount_cents": cents, "idempotency_key": key })).await
    }

    async fn balance(&self, tenant: Uuid, driver: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(balance_cents), 0)::BIGINT FROM payments.driver_ledgers
              WHERE tenant_id = $1 AND driver_id = $2",
        )
        .bind(tenant).bind(driver)
        .fetch_one(&self.pool).await.expect("balance")
    }

    async fn entries(&self, tenant: Uuid, kind: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM payments.driver_ledger_entries e
               JOIN payments.driver_ledgers l ON l.id = e.ledger_id
              WHERE l.tenant_id = $1 AND e.kind = $2",
        )
        .bind(tenant).bind(kind)
        .fetch_one(&self.pool).await.expect("entries")
    }

    async fn handed_in(&self, shipment: Uuid) -> bool {
        sqlx::query_scalar("SELECT handed_in_at IS NOT NULL FROM payments.cod_collections WHERE shipment_id = $1")
            .bind(shipment)
            .fetch_one(&self.pool).await.expect("cod row")
    }

    async fn batch(&self, tenant: Uuid) -> Result<crate::domain::entities::CodRemittanceBatch, logisticos_errors::AppError> {
        self.batches
            .create_batch(CreateCodBatchCommand {
                tenant_id: tenant,
                merchant_id: self.merchant,
                cutoff_date: chrono::Utc::now().date_naive(),
            })
            .await
    }

    async fn wallet(&self, tenant: Uuid) -> (i64, i64) {
        sqlx::query_as(
            "SELECT COALESCE((SELECT SUM(balance_cents) FROM payments.wallets WHERE tenant_id = $1), 0)::BIGINT,
                    (SELECT COUNT(*) FROM payments.wallet_transactions WHERE tenant_id = $1)",
        )
        .bind(tenant)
        .fetch_one(&self.pool).await.expect("wallet")
    }
}

/// The pod outbox delivers at least once.
#[tokio::test]
async fn a_repeated_delivery_event_makes_one_cod_row_one_debit_and_one_receipt() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let mut event = pod_event(tenant, driver, 1_000);
    event["data"]["booked_by_customer"] = json!(true);
    event["data"]["customer_id"] = json!(Uuid::new_v4());

    app.pod(&event).await;
    app.pod(&event).await;
    tokio::join!(app.pod(&event), app.pod(&event));

    let count = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).bind(tenant).fetch_one(&app.pool);
    let receipts = count(
        "SELECT COUNT(*) FROM payments.invoices WHERE tenant_id = $1 AND invoice_type = 'payment_receipt'",
    )
    .await
    .expect("receipts");
    let cod = count("SELECT COUNT(*) FROM payments.cod_collections WHERE tenant_id = $1").await.expect("cod");
    assert_eq!((receipts, cod), (1, 1));
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);

    // The same with no earlier run, all at once.
    let tenant = Uuid::new_v4();
    let mut event = pod_event(tenant, driver, 0);
    event["data"]["booked_by_customer"] = json!(true);
    event["data"]["customer_id"] = json!(Uuid::new_v4());
    tokio::join!(app.pod(&event), app.pod(&event), app.pod(&event));
    let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payments.invoices WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&app.pool)
        .await
        .expect("receipts");
    assert_eq!(receipts, 1);
}

#[tokio::test]
async fn a_batch_that_does_not_match_its_rows_pays_nothing() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    for spoil in [
        "UPDATE payments.cod_collections SET amount_cents = amount_cents + 1 WHERE shipment_id = $1",
        "UPDATE payments.cod_collections SET status = 'disputed' WHERE shipment_id = $1",
    ] {
        let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
        let finance = app.token(tenant, "finance", None);
        let shipment = app.deliver(tenant, driver, 4_000).await;
        app.deliver(tenant, driver, 6_000).await;
        app.hand_in(&finance, driver, 10_000, "all").await;
        let batch = app.batch(tenant).await.expect("batch");
        sqlx::query(spoil).bind(shipment).execute(&app.pool).await.expect("spoil");

        let uri = format!("/v1/cod/batches/{}/confirm", batch.id);
        let (status, body) = app.call("POST", &uri, &finance, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.to_string().contains("audit"), "{body}");
        assert_eq!(app.wallet(tenant).await, (0, 0));
        let left: (String, i64) = sqlx::query_as(
            "SELECT b.status, (SELECT COUNT(*) FROM payments.cod_collections c
                                WHERE c.batch_id = b.id AND c.status = 'remitted')
               FROM payments.cod_remittance_batches b WHERE b.id = $1",
        )
        .bind(batch.id)
        .fetch_one(&app.pool).await.expect("batch row");
        assert_eq!(left, ("created".to_owned(), 0));
    }
}

/// The rows are taken by someone else between the read and the assignment; a
/// trigger that drops the update stands in for that.
#[tokio::test]
async fn a_batch_whose_rows_cannot_be_taken_is_not_left_behind() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let finance = app.token(tenant, "finance", None);
    app.deliver(tenant, driver, 1_000).await;
    app.hand_in(&finance, driver, 1_000, "all").await;

    let name = format!("lost_{}", tenant.simple());
    sqlx::raw_sql(&format!(
        "CREATE OR REPLACE FUNCTION payments.skip_row() RETURNS TRIGGER LANGUAGE plpgsql
             AS 'BEGIN RETURN NULL; END';
         CREATE TRIGGER {name} BEFORE UPDATE ON payments.cod_collections FOR EACH ROW
             WHEN (NEW.batch_id IS NOT NULL AND OLD.tenant_id = '{tenant}')
             EXECUTE FUNCTION payments.skip_row();"
    ))
    .execute(&app.pool).await.expect("trigger");
    let result = app.batch(tenant).await;
    sqlx::raw_sql(&format!("DROP TRIGGER {name} ON payments.cod_collections"))
        .execute(&app.pool).await.expect("drop trigger");

    assert!(matches!(result, Err(logisticos_errors::AppError::Conflict(_))));
    let batches: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM payments.cod_remittance_batches WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&app.pool).await.expect("count");
    assert_eq!(batches, 0);
}

/// Recording a collection by hand debits a driver.
#[tokio::test]
async fn a_partner_token_or_a_bad_amount_cannot_record_a_collection() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let body = |cents: i64| {
        json!({ "shipment_id": Uuid::new_v4(), "pod_id": Uuid::new_v4(), "driver_id": driver, "amount_cents": cents })
    };
    let bound = app.token(tenant, "finance", Some(Uuid::new_v4()));
    let (status, _) = app.call("POST", "/v1/cod/reconcile", &bound, body(100)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let finance = app.token(tenant, "finance", None);
    for cents in [0, -1] {
        let (status, _) = app.call("POST", "/v1/cod/reconcile", &finance, body(cents)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{cents}");
    }
    assert_eq!(app.entries(tenant, "cod_debit").await, 0);
    let (status, _) = app.call("POST", "/v1/cod/reconcile", &finance, body(100)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);
}

/// The row is saved before `cod.collected` is published, so a repeat of the
/// event has to finish a publish that failed.
#[tokio::test]
async fn a_failed_publish_is_made_once_by_the_next_delivery_of_the_event() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let mut event = pod_event(tenant, driver, 5_000);
    let unreachable = Arc::new(CodService::new(
        Arc::new(PgCodRepository::new(app.pool.clone())),
        Arc::new(Intake(app.merchant, None)),
        Arc::new(KafkaProducer::new("127.0.0.1:1").expect("producer")),
    ));
    handle_pod_captured(unreachable, app.invoices.clone(), app.sales(), event.clone())
        .await
        .expect_err("publish fails");
    assert!(app.published(tenant).is_empty());

    // What is published is the saved row, whatever the repeat says.
    event["data"]["cod_amount_cents"] = json!(9_999);
    app.pod(&event).await;
    let sent = app.published(tenant);
    assert_eq!(sent.len(), 1);
    let (id, announced) = app.announced(shipment_of(&event)).await;
    assert!(announced);
    assert_eq!(sent[0]["id"], json!(id));
    assert_eq!(sent[0]["data"]["cod_id"], json!(id));
    assert_eq!(sent[0]["data"]["amount_cents"], 5_000);
    assert_eq!(
        sent[0]["data"]["merchant_credit_cents"].as_i64().unwrap_or(0)
            + sent[0]["data"]["platform_fee_cents"].as_i64().unwrap_or(0),
        5_000
    );
    assert!(sent[0]["data"]["tracking_number"].as_str().is_some_and(|awb| !awb.is_empty()));
    assert_eq!(app.balance(tenant, driver).await, 5_000);
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);

    app.pod(&event).await;
    assert_eq!(app.published(tenant).len(), 1);

    // Published, but the process died before marking it: the same event id again.
    sqlx::query("UPDATE payments.cod_collections SET announced = FALSE WHERE id = $1")
        .bind(id)
        .execute(&app.pool).await.expect("unmark");
    app.pod(&event).await;
    let sent = app.published(tenant);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["id"], json!(id));
}

#[tokio::test]
async fn another_tenant_cannot_announce_or_change_a_collection() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, other, driver) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut event = pod_event(tenant, driver, 800);
    let shipment = shipment_of(&event);
    app.pod(&event).await;
    sqlx::query("UPDATE payments.cod_collections SET announced = FALSE WHERE shipment_id = $1")
        .bind(shipment)
        .execute(&app.pool).await.expect("unmark");

    event["tenant_id"] = json!(other);
    handle_pod_captured(app.cod.clone(), app.invoices.clone(), app.sales(), event)
        .await
        .expect_err("not their shipment");
    assert!(app.published(other).is_empty());
    assert_eq!(app.published(tenant).len(), 1);
    assert!(!app.announced(shipment).await.1);
    assert_eq!(app.entries(other, "cod_debit").await, 0);
}

fn pod_event(tenant: Uuid, driver: Uuid, cents: i64) -> Value {
    json!({
        "tenant_id": tenant,
        "data": {
            "pod_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(), "driver_id": driver,
            "captured_at": "2026-12-23T01:00:00Z", "lat": null, "lng": null,
            "cod_amount_cents": cents,
        }
    })
}

fn shipment_of(event: &Value) -> Uuid {
    event["data"]["shipment_id"].as_str().and_then(|s| s.parse().ok()).expect("shipment")
}

#[tokio::test]
async fn cash_at_delivery_is_debited_to_the_driver_once() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let event = pod_event(tenant, driver, 5_000);

    app.pod(&event).await;
    app.pod(&event).await;
    assert_eq!(app.balance(tenant, driver).await, 5_000);
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);

    let other = pod_event(tenant, driver, 700);
    tokio::join!(app.pod(&other), app.pod(&other), app.pod(&other));
    assert_eq!(app.balance(tenant, driver).await, 5_700);
    assert_eq!(app.entries(tenant, "cod_debit").await, 2);
}

/// A row from before this release was never debited, and a late repeat of its
/// event must not put cash on the driver that the old flow already dealt with.
#[tokio::test]
async fn a_row_from_the_old_flow_is_not_debited_and_is_still_batched() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let event = pod_event(tenant, driver, 900);
    sqlx::query(
        "INSERT INTO payments.cod_collections
             (id, tenant_id, merchant_id, shipment_id, driver_id, pod_id, amount_cents,
              currency, status, collected_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, gen_random_uuid(), 900, 'PHP', 'collected', NOW())",
    )
    .bind(tenant).bind(app.merchant).bind(shipment_of(&event)).bind(driver)
    .execute(&app.pool).await.expect("old row");

    app.pod(&event).await;
    assert!(app.published(tenant).is_empty(), "it was announced by the old flow");
    assert_eq!(app.balance(tenant, driver).await, 0);
    assert_eq!(app.batch(tenant).await.expect("batch").gross_cents, 900);
}

#[tokio::test]
async fn hand_ins_cover_the_oldest_cash_first_and_only_covered_cash_is_batched() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let finance = app.token(tenant, "finance", None);
    let first = app.deliver(tenant, driver, 1_000).await;
    let second = app.deliver(tenant, driver, 2_000).await;
    assert!(app.batch(tenant).await.is_err(), "nothing is handed in yet");

    let (status, body) = app.call("GET", "/v1/driver-cash", &finance, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"][0]["driver_id"], json!(driver));
    assert_eq!(body["data"][0]["balance_cents"], 3_000);
    let oldest = body["data"][0]["oldest_unpaid_at"].clone();
    assert!(oldest.is_string());

    // 2,500 pays the first in full and only part of the second.
    let (status, body) = app.hand_in(&finance, driver, 2_500, "k1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(app.handed_in(first).await);
    assert!(!app.handed_in(second).await);
    assert_eq!(app.batch(tenant).await.expect("batch").gross_cents, 1_000);

    let (_, body) = app.call("GET", "/v1/driver-cash", &finance, Value::Null).await;
    assert_eq!(body["data"][0]["balance_cents"], 500);
    assert_ne!(body["data"][0]["oldest_unpaid_at"], oldest, "the first delivery is paid");

    let (status, _) = app.hand_in(&finance, driver, 500, "k2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(app.handed_in(second).await);
    assert_eq!(app.batch(tenant).await.expect("batch").gross_cents, 2_000);
    let (_, body) = app.call("GET", "/v1/driver-cash", &finance, Value::Null).await;
    assert_eq!(body["data"], json!([]));
}

#[tokio::test]
async fn a_hand_in_is_refused_for_the_wrong_amount_person_or_tenant() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    app.deliver(tenant, driver, 1_000).await;
    let finance = app.token(tenant, "finance", None);

    for cents in [0, -1, 1_001] {
        let (status, _) = app.hand_in(&finance, driver, cents, &format!("bad{cents}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{cents}");
    }
    let (status, _) = app.hand_in(&finance, driver, 100, "").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "no key");

    for role in ["dispatcher", "merchant", "driver", "partner", "readonly"] {
        let token = app.token(tenant, role, None);
        let (status, _) = app.hand_in(&token, driver, 100, "role").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
        let (status, _) = app.call("GET", "/v1/driver-cash", &token, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
    }
    let bound = app.token(tenant, "finance", Some(Uuid::new_v4()));
    let (status, _) = app.hand_in(&bound, driver, 100, "partner").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let stranger = app.token(Uuid::new_v4(), "finance", None);
    let (status, _) = app.hand_in(&stranger, driver, 100, "other").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, body) = app.call("GET", "/v1/driver-cash", &stranger, Value::Null).await;
    assert_eq!(body["data"], json!([]));

    assert_eq!(app.balance(tenant, driver).await, 1_000);
    assert_eq!(app.entries(tenant, "remittance").await, 0);

    for role in ["admin", "tenant_admin", "finance"] {
        let (status, _) = app.hand_in(&app.token(tenant, role, None), driver, 100, role).await;
        assert_eq!(status, StatusCode::OK, "{role}");
    }
}

#[tokio::test]
async fn a_repeated_or_concurrent_hand_in_is_recorded_once() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let finance = app.token(tenant, "finance", None);
    app.deliver(tenant, driver, 1_000).await;

    let (a, b) = tokio::join!(
        app.hand_in(&finance, driver, 600, "same"),
        app.hand_in(&finance, driver, 600, "same"),
    );
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK), "{} {}", a.1, b.1);
    assert_eq!(a.1, b.1);
    let again = app.hand_in(&finance, driver, 600, "same").await;
    assert_eq!(again.1, a.1);
    assert_eq!(app.balance(tenant, driver).await, 400);
    assert_eq!(app.entries(tenant, "remittance").await, 1);

    let (status, _) = app.hand_in(&finance, driver, 100, "same").await;
    assert_eq!(status, StatusCode::CONFLICT, "one key, one hand-in");

    // Two different hand-ins of everything that is left: only one can be true.
    let (a, b) = tokio::join!(
        app.hand_in(&finance, driver, 400, "x"),
        app.hand_in(&finance, driver, 400, "y"),
    );
    let mut statuses = [a.0.as_u16(), b.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 422]);
    assert_eq!(app.balance(tenant, driver).await, 0);
}

#[tokio::test]
async fn confirming_a_batch_credits_the_wallet_once_and_records_who() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let finance = app.token(tenant, "finance", None);
    app.deliver(tenant, driver, 10_000).await;
    app.hand_in(&finance, driver, 10_000, "all").await;
    let batch = app.batch(tenant).await.expect("batch");
    let uri = format!("/v1/cod/batches/{}/confirm", batch.id);

    let (status, body) = app.call("GET", "/v1/cod/batches?status=created", &finance, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"][0]["id"], json!(batch.id));

    for role in ["dispatcher", "merchant", "driver"] {
        let token = app.token(tenant, role, None);
        let (status, _) = app.call("POST", &uri, &token, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
        let (status, _) = app.call("GET", "/v1/cod/batches", &token, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role}");
    }
    let stranger = app.token(Uuid::new_v4(), "finance", None);
    let (status, _) = app.call("POST", &uri, &stranger, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, body) = app.call("GET", "/v1/cod/batches", &stranger, Value::Null).await;
    assert_eq!(body["data"], json!([]));
    assert_eq!(app.wallet(tenant).await, (0, 0), "no wallet yet");

    let (a, b, c) = tokio::join!(
        app.call("POST", &uri, &finance, json!({})),
        app.call("POST", &uri, &finance, json!({})),
        app.call("POST", &uri, &finance, json!({})),
    );
    for (status, body) in [a, b, c] {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["status"], "paid");
    }
    assert_eq!(app.wallet(tenant).await, (batch.net_cents, 1));
    let confirmed: bool = sqlx::query_scalar(
        "SELECT confirmed_by IS NOT NULL FROM payments.cod_remittance_batches WHERE id = $1",
    )
    .bind(batch.id)
    .fetch_one(&app.pool).await.expect("batch row");
    assert!(confirmed);
}

#[tokio::test]
async fn a_batch_the_wallet_cannot_take_is_refused_before_anything_is_written() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let finance = app.token(tenant, "finance", None);
    app.deliver(tenant, driver, 10_000).await;
    app.hand_in(&finance, driver, 10_000, "all").await;
    let batch = app.batch(tenant).await.expect("batch");
    sqlx::query(
        "INSERT INTO payments.wallets (id, tenant_id, owner_type, owner_id, balance_cents, currency,
             version, reserved_cents, created_at, updated_at)
         VALUES (gen_random_uuid(), $1, 'merchant', $1, 0, 'USD', 0, 0, NOW(), NOW())",
    )
    .bind(tenant)
    .execute(&app.pool).await.expect("wallet");

    let uri = format!("/v1/cod/batches/{}/confirm", batch.id);
    let (status, _) = app.call("POST", &uri, &finance, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let untouched: (String, i64) = sqlx::query_as(
        "SELECT b.status, (SELECT COUNT(*) FROM payments.cod_collections c
                            WHERE c.batch_id = b.id AND c.status = 'in_batch')
           FROM payments.cod_remittance_batches b WHERE b.id = $1",
    )
    .bind(batch.id)
    .fetch_one(&app.pool).await.expect("batch row");
    assert_eq!(untouched, ("created".to_owned(), 1));
}

/// The price paid is the receipt: no tax on top, wherever it is read.
#[tokio::test]
async fn a_receipt_for_a_booked_price_totals_exactly_that_price_everywhere() {
    let Some(db) = pool().await else { return };
    for (fee, total, vat) in [(Some(50_000), 50_000, 0), (None, 1_120, 120)] {
        let app = app_priced(db.clone(), fee);
        // The receipt is the booker's, whatever id delivery carries.
        let (tenant, customer) = (Uuid::new_v4(), app.merchant);
        let mut event = pod_event(tenant, Uuid::new_v4(), 0);
        event["data"]["booked_by_customer"] = json!(true);
        event["data"]["customer_id"] = json!(Uuid::new_v4());
        app.pod(&event).await;

        let sent = app.published_on(topics::INVOICE_GENERATED, tenant);
        assert_eq!(sent[0]["data"]["total_cents"], total);

        let admin = app.token(tenant, "admin", None);
        let (status, list) = app.call("GET", &format!("/v1/customers/{customer}/invoices"), &admin, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let row = &list["data"][0];
        assert_eq!(
            (row["total_php"].as_f64(), row["vat_php"].as_f64(), row["subtotal_php"].as_f64()),
            (Some(total as f64 / 100.0), Some(vat as f64 / 100.0), Some((total - vat) as f64 / 100.0)),
        );
        let id = row["id"].as_str().expect("id");
        let (status, one) = app.call("GET", &format!("/v1/invoices/{id}"), &admin, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{one}");
        assert_eq!(one["data"]["total_due"]["amount"], total);

        // The PDF is this template printed.
        let invoice = app.invoices.get(&InvoiceId::from_uuid(id.parse().expect("uuid"))).await.expect("invoice");
        let html = tera::Tera::new(concat!(env!("CARGO_MANIFEST_DIR"), "/templates/**/*.html"))
            .expect("templates")
            .render("invoice.html", &crate::api::http::invoice_pdf::invoice_context(&invoice, "t"))
            .expect("render");
        assert_eq!(html.contains("VAT"), vat > 0);
        assert!(html.contains(&format!("{:.2}", total as f64 / 100.0)));
    }
}

#[tokio::test]
async fn the_tax_column_migration_runs_twice() {
    let Some(db) = pool().await else { return };
    sqlx::raw_sql(include_str!("../../../migrations/0027_invoices_tax_included.sql"))
        .execute(&db)
        .await
        .expect("second run");
}

// ── A box paid in cash at pickup ────────────────────────────────────────────

/// `pickup.captured` for an express (air) box: `cash` taken against `due`.
fn pickup_event(tenant: Uuid, driver: Uuid, cash: Option<i64>, due: Option<i64>) -> Value {
    json!({ "data": {
        "pop_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(), "task_id": Uuid::new_v4(),
        "tenant_id": tenant, "driver_id": driver,
        "geofence_verified": true, "barcode_scanned": true, "service_code": "express",
        "cash_collected_cents": cash, "due_cents": due, "due_currency": "PHP",
        "captured_at": "2026-12-21T03:00:00Z", "device_timestamp": "2026-12-20T01:00:00Z",
        "tenant_code": "PH1",
    }})
}

/// The delivery of the same shipment, some days later.
fn delivery_of(pickup: &Value, customer: Uuid) -> Value {
    let mut event = pod_event(Uuid::new_v4(), Uuid::new_v4(), 0);
    event["tenant_id"] = pickup["data"]["tenant_id"].clone();
    event["data"]["shipment_id"] = pickup["data"]["shipment_id"].clone();
    event["data"]["booked_by_customer"] = json!(true);
    event["data"]["customer_id"] = json!(customer);
    event
}

impl App {
    async fn pickup_with(&self, invoices: Arc<InvoiceService>, event: &Value) -> anyhow::Result<()> {
        let ledger = Arc::new(PgDriverLedgerRepository::new(self.pool.clone()));
        handle_pickup_captured(ledger, invoices, self.sales(), event.clone()).await
    }

    async fn pickup(&self, event: &Value) {
        self.pickup_with(self.invoices.clone(), event).await.expect("pickup.captured");
    }

    fn invoices_with_broker(&self, broker: &str, fee: Option<i64>) -> Arc<InvoiceService> {
        Arc::new(InvoiceService::new(
            Arc::new(PgInvoiceRepository::new(self.pool.clone())),
            Arc::new(KafkaProducer::new(broker).expect("producer")),
            Arc::new(Sequence),
            Arc::new(Intake(self.merchant, fee)),
        ))
    }

    /// `(customer, shipment, paid-at day, status)` of each receipt of the tenant.
    async fn receipts(&self, tenant: Uuid) -> Vec<(Option<Uuid>, Option<Uuid>, Option<NaiveDate>, String)> {
        sqlx::query_as(
            "SELECT customer_id, shipment_id, (paid_at AT TIME ZONE 'UTC')::date, status
               FROM payments.invoices WHERE tenant_id = $1 AND invoice_type = 'payment_receipt'",
        )
        .bind(tenant)
        .fetch_all(&self.pool).await.expect("receipts")
    }

    /// The receipt made at the pickup: one, for the booker, dated that day.
    async fn assert_one_pickup_receipt(&self, tenant: Uuid, pickup: &Value) {
        let shipment = shipment_of(pickup);
        let day = NaiveDate::from_ymd_opt(2026, 12, 20);
        assert_eq!(self.receipts(tenant).await, vec![(Some(self.merchant), Some(shipment), day, "paid".to_owned())]);
        let sent = self.published_on(topics::INVOICE_GENERATED, tenant);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let data = &sent[0]["data"];
        assert_eq!((&data["total_cents"], &data["paid_at"]), (&json!(50_000), &json!("2026-12-20")));
        assert_eq!(data["customer_id"], json!(self.merchant));
    }
}

#[tokio::test]
async fn cash_for_a_box_at_pickup_debits_the_driver_and_issues_one_receipt() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let event = pickup_event(tenant, driver, Some(50_000), Some(50_000));

    app.pickup(&event).await;
    app.assert_one_pickup_receipt(tenant, &event).await;
    assert_payer(&app.published_on(topics::INVOICE_GENERATED, tenant)[0]);

    // Replayed, alone and at once, then the delivery and its replay.
    app.pickup(&event).await;
    tokio::join!(app.pickup(&event), app.pickup(&event));
    let delivery = delivery_of(&event, Uuid::new_v4());
    app.pod(&delivery).await;
    app.pod(&delivery).await;
    app.assert_one_pickup_receipt(tenant, &event).await;
    assert_eq!(app.balance(tenant, driver).await, 50_000);
    assert_eq!(app.entries(tenant, "pickup_debit").await, 1);
}

#[tokio::test]
async fn the_same_pickup_twice_at_once_debits_and_receipts_once() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let event = pickup_event(tenant, driver, Some(50_000), Some(50_000));
    let (a, b) = tokio::join!(
        app.pickup_with(app.invoices.clone(), &event),
        app.pickup_with(app.invoices.clone(), &event),
    );
    // One may lose a race and be delivered again; nothing is doubled.
    assert!(a.is_ok() || b.is_ok(), "{a:?} {b:?}");
    app.pickup(&event).await;
    assert_eq!(app.receipts(tenant).await.len(), 1);
    assert_eq!(app.balance(tenant, driver).await, 50_000);
    assert_eq!(app.entries(tenant, "pickup_debit").await, 1);
}

#[tokio::test]
async fn a_pickup_that_did_not_pay_the_amount_due_gets_no_receipt() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    for (cash, due, owed) in [
        (Some(20_000), Some(50_000), 20_000),
        (Some(20_000), None, 20_000),
        (Some(20_000), Some(0), 20_000),
        (None, Some(50_000), 0),
    ] {
        let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
        app.pickup(&pickup_event(tenant, driver, cash, due)).await;
        assert!(app.receipts(tenant).await.is_empty(), "{cash:?} {due:?}");
        assert_eq!(app.balance(tenant, driver).await, owed);
    }
}

#[tokio::test]
async fn a_receipt_not_published_at_pickup_is_finished_with_the_pickups_date() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    let unreachable = app.invoices_with_broker("127.0.0.1:1", Some(50_000));
    for by_delivery in [false, true] {
        let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
        let event = pickup_event(tenant, driver, Some(50_000), Some(50_000));
        app.pickup_with(unreachable.clone(), &event).await.expect_err("publish fails");
        assert_eq!(app.balance(tenant, driver).await, 50_000);
        assert!(app.published_on(topics::INVOICE_GENERATED, tenant).is_empty());

        if by_delivery {
            app.pod(&delivery_of(&event, Uuid::new_v4())).await;
        } else {
            app.pickup(&event).await;
        }
        app.assert_one_pickup_receipt(tenant, &event).await;
        assert_eq!(app.entries(tenant, "pickup_debit").await, 1);
    }
}

#[tokio::test]
async fn a_receipt_that_cannot_be_built_does_not_lose_the_debit() {
    struct Down;
    #[async_trait::async_trait]
    impl ShipmentBillingSource for Down {
        async fn fetch(&self, _: Uuid) -> anyhow::Result<ShipmentBillingDto> {
            anyhow::bail!("order-intake unreachable")
        }
    }
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    let invoices = Arc::new(InvoiceService::new(
        Arc::new(PgInvoiceRepository::new(app.pool.clone())),
        Arc::new(KafkaProducer::new(&app.broker.addr).expect("producer")),
        Arc::new(Sequence),
        Arc::new(Down),
    ));
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let event = pickup_event(tenant, driver, Some(50_000), Some(50_000));
    for _ in 0..2 {
        app.pickup_with(invoices.clone(), &event).await.expect_err("no billing facts");
    }
    assert_eq!(app.balance(tenant, driver).await, 50_000);
    assert_eq!(app.entries(tenant, "pickup_debit").await, 1);
}

/// The receipt goes to the booker. No name or phone is stored for them, and the
/// shipment's (the recipient's) are never used in their place.
fn assert_payer(event: &Value) {
    let data = &event["data"];
    assert_eq!(
        (&data["customer_name"], &data["customer_phone"], &data["customer_email"]),
        (&json!("Customer"), &json!(""), &json!("booker@test.invalid")),
        "{data}"
    );
}

#[tokio::test]
async fn a_receipt_raised_at_delivery_is_for_the_booker_not_the_recipient() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    let tenant = Uuid::new_v4();
    let pickup = pickup_event(tenant, Uuid::new_v4(), None, None);
    let mut delivery = delivery_of(&pickup, Uuid::new_v4());
    delivery["data"]["customer_name"] = json!("Recipient");
    delivery["data"]["customer_phone"] = json!("+971500000000");
    delivery["data"]["customer_email"] = json!("recipient@test.invalid");
    app.pod(&delivery).await;
    let sent = app.published_on(topics::INVOICE_GENERATED, tenant);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_payer(&sent[0]);
    assert_eq!(sent[0]["data"]["customer_id"], json!(app.merchant));
}

#[tokio::test]
async fn the_paid_date_is_the_phones_only_when_it_is_believable() {
    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    for (device, captured, paid) in [
        (Some("2026-10-20T01:00:00Z"), "2026-10-21T03:00:00Z", "2026-10-20"),
        // Within five minutes ahead.
        (Some("2026-10-22T00:02:00Z"), "2026-10-21T23:58:00Z", "2026-10-22"),
        // Further ahead, and more than 30 days behind.
        (Some("2026-10-22T00:00:00Z"), "2026-10-21T03:00:00Z", "2026-10-21"),
        (Some("2026-09-20T01:00:00Z"), "2026-10-21T03:00:00Z", "2026-10-21"),
        (None, "2026-10-21T03:00:00Z", "2026-10-21"),
    ] {
        let tenant = Uuid::new_v4();
        let mut event = pickup_event(tenant, Uuid::new_v4(), Some(50_000), Some(50_000));
        event["data"]["device_timestamp"] = json!(device);
        event["data"]["captured_at"] = json!(captured);
        app.pickup(&event).await;
        let data = app.published_on(topics::INVOICE_GENERATED, tenant)[0]["data"].clone();
        assert_eq!(data["paid_at"], paid, "{device:?} {captured}");
        // The number counts in the month it is issued, by the server's clock.
        let month = chrono::Utc::now().format("-%Y-%m-").to_string();
        assert!(data["invoice_number"].as_str().is_some_and(|n| n.contains(&month)), "{data}");
    }
}

#[tokio::test]
async fn driver_cash_names_the_tenants_currency() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let tenant = Uuid::new_v4();
    for (claim, currency) in [(Some("AED"), "AED"), (None, "PHP")] {
        let permissions = default_permissions_for_role("finance").into_iter().map(str::to_owned).collect();
        let claims = Claims::new(
            Uuid::new_v4(), tenant, "t".into(), "business".into(), "a@test.invalid".into(),
            vec!["finance".into()], permissions, 3600,
        )
        .with_currency(claim.map(str::to_owned));
        let token = app.jwt.issue_access_token(claims).expect("token");
        let (status, body) = app.call("GET", "/v1/driver-cash", &token, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["currency"], currency);
    }
}

/// pod.captured's flag comes from the driver's phone; the booking's is the truth.
#[tokio::test]
async fn the_bookings_own_flag_decides_whether_a_receipt_is_issued() {
    struct Flagged(Intake, Option<bool>);
    #[async_trait::async_trait]
    impl ShipmentBillingSource for Flagged {
        async fn fetch(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingDto> {
            Ok(ShipmentBillingDto { booked_by_customer: self.1, ..self.0.fetch(shipment_id).await? })
        }
    }
    #[derive(Default)]
    struct Counted(std::sync::atomic::AtomicU32);
    #[async_trait::async_trait]
    impl InvoiceSequenceSource for Counted {
        async fn next_sequence(&self, kind: InvoiceType, tenant: &str, on: NaiveDate) -> anyhow::Result<u32> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Sequence.next_sequence(kind, tenant, on).await
        }
    }

    let Some(db) = pool().await else { return };
    let app = app_priced(db, Some(50_000));
    for flag in [Some(false), Some(true), None] {
        let numbers = Arc::new(Counted::default());
        let invoices = Arc::new(InvoiceService::new(
            Arc::new(PgInvoiceRepository::new(app.pool.clone())),
            Arc::new(KafkaProducer::new(&app.broker.addr).expect("producer")),
            numbers.clone(),
            Arc::new(Flagged(Intake(app.merchant, Some(50_000)), flag)),
        ));
        let (tenant, from_phone) = (Uuid::new_v4(), Uuid::new_v4());
        let mut delivery = delivery_of(&pickup_event(tenant, Uuid::new_v4(), None, None), from_phone);
        delivery["data"]["customer_email"] = json!("recipient@test.invalid");
        handle_pod_captured(app.cod.clone(), invoices.clone(), app.sales(), delivery).await.expect("pod.captured");

        let sent = app.published_on(topics::INVOICE_GENERATED, tenant);
        let taken = numbers.0.load(std::sync::atomic::Ordering::SeqCst);
        match flag {
            Some(false) => {
                assert!(sent.is_empty() && app.receipts(tenant).await.is_empty(), "{sent:?}");
                assert_eq!(taken, 0);
            }
            Some(true) => {
                assert_payer(&sent[0]);
                assert_eq!(sent[0]["data"]["customer_id"], json!(app.merchant));
            }
            // An order-intake that predates the field: as the event says.
            None => {
                assert_eq!(sent[0]["data"]["customer_id"], json!(from_phone));
                assert_eq!(sent[0]["data"]["customer_email"], "recipient@test.invalid");

                // A pickup names no customer, so it cannot say whose receipt this
                // is: tried again later. The driver owes the cash regardless.
                let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
                let event = pickup_event(tenant, driver, Some(50_000), Some(50_000));
                assert!(app.pickup_with(invoices, &event).await.is_err());
                assert!(app.receipts(tenant).await.is_empty());
                assert_eq!(app.balance(tenant, driver).await, 50_000);
            }
        }
    }
}

// ── Packing delivered for cash ──────────────────────────────────────────────

/// Every booking is a packing delivery.
struct Packing(Intake);

#[async_trait::async_trait]
impl ShipmentBillingSource for Packing {
    async fn fetch(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingDto> {
        Ok(ShipmentBillingDto {
            service_code: Some("packing_delivery".into()),
            ..self.0.fetch(shipment_id).await?
        })
    }
}

/// The cash is the driver's to hand in; no merchant is owed it.
#[tokio::test]
async fn packing_cash_is_on_the_driver_once_with_a_receipt_and_nothing_for_a_merchant() {
    let Some(db) = pool().await else { return };
    let app = packing_app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    // The phone's booked_by_customer is absent: the booking decides.
    let event = pod_event(tenant, driver, 4_500);
    let handle = || handle_pod_captured(app.cod.clone(), app.invoices.clone(), app.sales(), event.clone());

    handle().await.expect("first");
    handle().await.expect("again");
    let (a, b) = tokio::join!(handle(), handle());
    a.expect("concurrent");
    b.expect("concurrent");

    assert_eq!(app.balance(tenant, driver).await, 4_500);
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payments.cod_collections WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&app.pool)
        .await
        .expect("cod");
    assert_eq!(rows, 0);
    assert!(app.published(tenant).is_empty(), "no cod.collected");
    assert_eq!(app.receipts(tenant).await.len(), 1);
    assert_payer(&app.published_on(topics::INVOICE_GENERATED, tenant)[0]);

    // Handing it in clears the driver, together with a merchant's cash taken after.
    let finance = app.token(tenant, "finance", None);
    let shop = app_sourced(app.pool.clone(), app.merchant, Arc::new(Intake(app.merchant, None)));
    let shipment = shop.deliver(tenant, driver, 1_000).await;
    let (status, body) = app.hand_in(&finance, driver, 4_500, "packing").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!app.handed_in(shipment).await, "the older packing cash is paid first");
    let (status, body) = app.hand_in(&finance, driver, 1_000, "rest").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(app.handed_in(shipment).await);
    assert_eq!(app.balance(tenant, driver).await, 0);
}

fn packing_app(pool: PgPool) -> App {
    let merchant = Uuid::new_v4();
    app_sourced(pool, merchant, Arc::new(Packing(Intake(merchant, Some(4_500)))))
}

/// A second proof takes nothing more, and staff cannot type it in.
#[tokio::test]
async fn packing_cash_is_debited_once_per_shipment() {
    let Some(db) = pool().await else { return };
    let app = packing_app(db);
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let first = pod_event(tenant, driver, 4_500);
    let shipment = shipment_of(&first);
    let again = || {
        let mut event = pod_event(tenant, driver, 4_500);
        event["data"]["shipment_id"] = first["data"]["shipment_id"].clone();
        event
    };
    let (a, b, c) = (first.clone(), again(), again());
    tokio::join!(app.pod(&a), app.pod(&b), app.pod(&c));

    let finance = app.token(tenant, "finance", None);
    let by_hand = |cents: i64| json!({
        "shipment_id": shipment, "pod_id": Uuid::new_v4(), "driver_id": driver, "amount_cents": cents,
    });
    for cents in [4_500, 9_000] {
        let (status, body) = app.call("POST", "/v1/cod/reconcile", &finance, by_hand(cents)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }

    assert_eq!(app.balance(tenant, driver).await, 4_500);
    assert_eq!(app.entries(tenant, "cod_debit").await, 1);

    // A proof's own amount is what the driver holds, whatever the booking says.
    let tenant = Uuid::new_v4();
    app.pod(&pod_event(tenant, driver, 4_000)).await;
    assert_eq!(app.balance(tenant, driver).await, 4_000);
}
