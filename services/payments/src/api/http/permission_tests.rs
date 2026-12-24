//! Who reads a tenant's billing, against a real database. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::NaiveDate;
use logisticos_auth::claims::Claims;
use logisticos_auth::jwt::JwtService;
use logisticos_auth::rbac::default_permissions_for_role;
use logisticos_events::producer::KafkaProducer;
use logisticos_types::invoice::InvoiceType;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use super::{router, AppState};
use crate::infrastructure::messaging::test_support::Broker;
use crate::application::services::invoice_service::InvoiceSequenceSource;
use crate::application::services::*;
use crate::infrastructure::db::*;
use crate::infrastructure::messaging::test_support::pool;

struct Sequence;

#[async_trait::async_trait]
impl InvoiceSequenceSource for Sequence {
    async fn next_sequence(&self, _t: InvoiceType, _c: &str, _p: NaiveDate) -> anyhow::Result<u32> {
        Ok(u32::try_from(Uuid::new_v4().as_u128() % 99_999).unwrap_or(0) + 1)
    }
}

struct App {
    router: axum::Router,
    jwt:    Arc<JwtService>,
    pool:   PgPool,
}

fn app(pool: PgPool) -> App {
    app_on(pool, "localhost:1")
}

fn app_on(pool: PgPool, brokers: &str) -> App {
    let kafka = Arc::new(KafkaProducer::new(brokers).expect("producer"));
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let intake = Arc::new(crate::infrastructure::http::OrderIntakeClient::new("http://127.0.0.1:1"));
    let invoices = Arc::new(PgInvoiceRepository::new(pool.clone()));
    let cod = Arc::new(PgCodRepository::new(pool.clone()));
    let wallets = Arc::new(PgWalletRepository::new(pool.clone()));
    let accounts = Arc::new(PgMerchantBillingAccountRepository::new(pool.clone()));
    let invoice_service = Arc::new(InvoiceService::new(invoices, kafka.clone(), Arc::new(Sequence), intake.clone()));
    let state = Arc::new(AppState {
        invoice_service: invoice_service.clone(),
        cod_service: Arc::new(CodService::new(cod.clone(), intake.clone(), kafka.clone())),
        cod_remittance_service: Arc::new(CodRemittanceService::new(
            cod,
            Arc::new(PgCodRemittanceBatchRepository::new(pool.clone())),
            kafka.clone(),
            accounts.clone(),
        )),
        wallet_service: Arc::new(WalletService::new(wallets.clone())),
        billing_service: Arc::new(BillingAggregationService::new(
            Arc::new(PgBillingRunRepository::new(pool.clone())),
            intake,
            invoice_service,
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
    App { router: router(state), jwt, pool }
}

impl App {
    fn token(&self, tenant: Uuid, roles: &[&str], partner: Option<Uuid>) -> String {
        let permissions = roles.iter()
            .flat_map(|r| default_permissions_for_role(r))
            .map(str::to_owned)
            .collect();
        let claims = Claims::new(
            Uuid::new_v4(), tenant, "t".into(), "business".into(), "a@test.invalid".into(),
            roles.iter().map(|r| (*r).to_owned()).collect(), permissions, 3600,
        )
        .with_partner(partner);
        self.jwt.issue_access_token(claims).expect("token")
    }

    async fn call(&self, method: &str, uri: &str, token: &str, body: &str) -> StatusCode {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request");
        self.router.clone().oneshot(request).await.expect("response").status()
    }

    async fn json(&self, uri: &str, token: &str) -> serde_json::Value {
        let request = Request::builder()
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request");
        let response = self.router.clone().oneshot(request).await.expect("response");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    async fn invoice(&self, tenant: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO payments.invoices (id, tenant_id, merchant_id, invoice_number, invoice_type,
                 status, line_items, adjustments, currency, issued_at, due_at,
                 billing_start, billing_end, created_at, updated_at)
             VALUES ($1, $2, $2, $3, 'shipment_charges', 'issued', '[]', '[]', 'PHP', NOW(), NOW(),
                 '2026-12-01', '2026-12-31', NOW(), NOW())",
        )
        .bind(id)
        .bind(tenant)
        .bind(logisticos_types::invoice::InvoiceNumber::generate(
            InvoiceType::ShipmentCharges, "PH1", NaiveDate::from_ymd_opt(2026, 12, 1).expect("date"),
            u32::try_from(id.as_u128() % 99_999).unwrap_or(0) + 1,
        ).expect("number").to_string())
        .execute(&self.pool)
        .await
        .expect("invoice");
        id
    }
}

fn reads(tenant: Uuid, invoice: Uuid) -> Vec<String> {
    vec![
        "/v1/invoices".into(),
        format!("/v1/invoices/{invoice}"),
        "/v1/wallet".into(),
        "/v1/wallet/transactions".into(),
        format!("/v1/cod/remittances?merchant_id={tenant}"),
        format!("/v1/cod/balance/{tenant}"),
    ]
}

#[tokio::test]
async fn a_merchant_owner_reads_its_tenants_billing_and_an_invited_merchant_does_not() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let tenant = Uuid::new_v4();
    let invoice = app.invoice(tenant).await;
    let owner = app.token(tenant, &["merchant", "merchant_owner"], None);
    let invited = app.token(tenant, &["merchant"], None);
    for uri in reads(tenant, invoice) {
        assert_eq!(app.call("GET", &uri, &owner, "").await, StatusCode::OK, "{uri}");
        assert_eq!(app.call("GET", &uri, &invited, "").await, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn a_merchant_owner_writes_nothing() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let tenant = Uuid::new_v4();
    let invoice = app.invoice(tenant).await;
    let owner = app.token(tenant, &["merchant", "merchant_owner"], None);
    let writes = [
        (format!("/v1/invoices/{invoice}/resend"), "{}".to_owned()),
        ("/v1/wallet/withdraw".to_owned(), r#"{"amount_cents":100}"#.to_owned()),
        ("/v1/invoices".to_owned(), format!(
            r#"{{"merchant_id":"{tenant}","tenant_code":"PH1","billing_period_year":2026,"billing_period_month":12,"charges":[]}}"#
        )),
        ("/v1/cod/reconcile".to_owned(), format!(
            r#"{{"shipment_id":"{invoice}","pod_id":"{invoice}","driver_id":"{invoice}","amount_cents":1,"customer_phone":"","customer_name":""}}"#
        )),
        ("/v1/admin/billing/run".to_owned(), format!(
            r#"{{"merchant_id":"{tenant}","tenant_code":"PH1","period_start":"2026-12-01","period_end":"2026-12-31"}}"#
        )),
    ];
    for (uri, body) in writes {
        let status = app.call("POST", &uri, &owner, &body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn another_tenants_billing_and_a_partner_token_are_refused() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let invoice = app.invoice(tenant).await;
    let stranger = app.token(other, &["merchant", "merchant_owner"], None);
    let uri = format!("/v1/invoices/{invoice}");
    assert_eq!(app.call("GET", &uri, &stranger, "").await, StatusCode::NOT_FOUND);

    let partner = app.token(tenant, &["merchant", "merchant_owner"], Some(Uuid::new_v4()));
    for uri in reads(tenant, invoice) {
        assert_eq!(app.call("GET", &uri, &partner, "").await, StatusCode::FORBIDDEN, "{uri}");
    }
}

/// Every route that takes an invoice or a billing account by id, or lists a
/// customer's receipts, answers for the caller's tenant only.
#[tokio::test]
async fn another_tenants_ids_are_not_found_and_ones_own_still_work() {
    let Some(db) = pool().await else { return };
    let broker = Broker::start(&[logisticos_events::topics::INVOICE_GENERATED]);
    let app = app_on(db, &broker.addr);
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let invoice = app.invoice(tenant).await;
    let customer = Uuid::new_v4();
    let receipt = app.invoice(tenant).await;
    sqlx::query("UPDATE payments.invoices SET invoice_type = 'payment_receipt', customer_id = $2 WHERE id = $1")
        .bind(receipt).bind(customer)
        .execute(&app.pool).await.expect("receipt");

    let admin = app.token(tenant, &["admin"], None);
    let stranger = app.token(other, &["admin"], None);
    let partner = app.token(tenant, &["admin"], Some(Uuid::new_v4()));
    let customer_role = app.token(tenant, &["customer"], None);

    // (method, path, what the owner gets: no PDF renderer in tests)
    let by_id = [
        ("GET", format!("/v1/invoices/{invoice}"), StatusCode::OK),
        ("GET", format!("/v1/invoices/{invoice}/pdf"), StatusCode::SERVICE_UNAVAILABLE),
        ("POST", format!("/v1/invoices/{invoice}/resend"), StatusCode::OK),
    ];
    for (method, uri, own) in by_id {
        assert_eq!(app.call(method, &uri, &stranger, "").await, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(app.call(method, &uri, &partner, "").await, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(app.call(method, &uri, &admin, "").await, own, "{uri}");
    }
    // As before: a customer neither downloads nor resends.
    for (method, uri) in [("GET", "pdf"), ("POST", "resend")] {
        let uri = format!("/v1/invoices/{receipt}/{uri}");
        assert_eq!(app.call(method, &uri, &customer_role, "").await, StatusCode::FORBIDDEN, "{uri}");
    }

    let list = format!("/v1/customers/{customer}/invoices");
    assert_eq!(app.json(&list, &admin).await["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(app.json(&list, &stranger).await["data"].as_array().map(Vec::len), Some(0));
    assert_eq!(app.call("GET", &list, &partner, "").await, StatusCode::FORBIDDEN);

    let merchant = Uuid::new_v4();
    let account = format!("/v1/admin/merchants/{merchant}/billing-account");
    let body = r#"{"billing_email":"a@test.invalid"}"#;
    assert_eq!(app.call("POST", &account, &admin, body).await, StatusCode::CREATED);
    for method in ["GET", "PATCH", "POST"] {
        assert_eq!(app.call(method, &account, &stranger, body).await, StatusCode::NOT_FOUND, "{method}");
        assert_eq!(app.call(method, &account, &admin, body).await, StatusCode::OK, "{method}");
    }
}

#[tokio::test]
async fn a_partner_token_reaches_no_billing_account_or_tenant_invoice_list() {
    let Some(db) = pool().await else { return };
    let app = app(db);
    let tenant = Uuid::new_v4();
    let partner = app.token(tenant, &["admin"], Some(Uuid::new_v4()));
    let account = format!("/v1/admin/merchants/{}/billing-account", Uuid::new_v4());
    let body = r#"{"billing_email":"a@test.invalid"}"#;
    for (method, uri) in [
        ("GET", account.as_str()), ("POST", &account), ("PATCH", &account),
        ("GET", "/v1/invoices/tenant"),
    ] {
        assert_eq!(app.call(method, uri, &partner, body).await, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let admin = app.token(tenant, &["admin"], None);
    assert_eq!(app.call("GET", "/v1/invoices/tenant", &admin, "").await, StatusCode::OK);
}

/// The read before the write can be overtaken: the write itself keeps to its tenant.
#[tokio::test]
async fn an_upsert_never_rewrites_another_tenants_billing_account() {
    use crate::domain::{entities::MerchantBillingAccount, repositories::MerchantBillingAccountRepository};
    let Some(db) = pool().await else { return };
    let repo = PgMerchantBillingAccountRepository::new(db);
    let (tenant, merchant) = (Uuid::new_v4(), Uuid::new_v4());
    let own = MerchantBillingAccount::new(tenant, merchant, "a@test.invalid".into());
    assert!(repo.upsert(&own).await.expect("own"));
    let other = MerchantBillingAccount::new(Uuid::new_v4(), merchant, "b@test.invalid".into());
    assert!(!repo.upsert(&other).await.expect("other"));
    let stored = repo.find_by_merchant(merchant).await.expect("read").expect("row");
    assert_eq!((stored.tenant_id, stored.billing_email.as_str()), (tenant, "a@test.invalid"));
}
