//! A shop address is typed in by a merchant: it must only ever reach the public
//! internet.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::{body::Body, http::Request, http::StatusCode, routing::any, Router};
use chrono::Utc;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_connectors::adapters::{shopify, shopify_catalog, woocommerce, woocommerce_catalog};
use logisticos_connectors::api::http::{router, AppState};
use logisticos_connectors::application::ConnectorService;
use logisticos_connectors::domain::entities::{ConnectorCredentials, PickupAddress, Platform};
use logisticos_connectors::domain::repositories::CredentialsRepository;
use logisticos_connectors::infrastructure::company_check::CompanyCheck;
use logisticos_connectors::infrastructure::order_intake_client::OrderIntakeClient;
use logisticos_errors::AppResult;
use logisticos_outbound::OutboundClient;

mod support;

#[derive(Default)]
struct Saved(Mutex<Vec<ConnectorCredentials>>);

#[async_trait]
impl CredentialsRepository for Saved {
    async fn find(&self, _: Uuid, _: &str) -> AppResult<Option<ConnectorCredentials>> {
        Ok(None)
    }
    async fn list_for_tenant(&self, _: Uuid) -> AppResult<Vec<ConnectorCredentials>> {
        Ok(Vec::new())
    }
    async fn upsert(&self, creds: &ConnectorCredentials) -> AppResult<()> {
        self.0.lock().unwrap().push(creds.clone());
        Ok(())
    }
    async fn delete(&self, _: Uuid, _: &str) -> AppResult<()> {
        Ok(())
    }
    async fn claim_due_syncs(&self, _: i64) -> AppResult<Vec<ConnectorCredentials>> {
        Ok(Vec::new())
    }
    async fn set_pickup_address(&self, _: Uuid, _: &str, _: &PickupAddress) -> AppResult<bool> {
        Ok(true)
    }
    async fn record_sync_result(&self, _: Uuid, _: Option<&str>) -> AppResult<()> {
        Ok(())
    }
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// Saves a connector through the API and returns the status.
async fn save(saved: Arc<Saved>, platform: &str, config: Value) -> u16 {
    let jwt = Arc::new(JwtService::new("test-secret-that-is-long-enough", 3600, 86400));
    let token = jwt
        .issue_access_token(Claims::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "demo".into(),
            "business".into(),
            "owner@example.com".into(),
            Vec::new(),
            vec!["shipments:bulk".into()],
            3600,
        ))
        .unwrap();
    let order_intake = Arc::new(OrderIntakeClient::new("http://order-intake:8003".into()));
    let app = router(AppState {
        svc: Arc::new(ConnectorService::new(
            saved,
            Arc::new(support::NoDatabase::default()),
            order_intake,
            Arc::new(CompanyCheck::new("http://identity:8001".into())),
        )),
        jwt,
        public_url: "https://example.com".into(),
        omnideliv: None,
        http: OutboundClient::new(TIMEOUT).unwrap(),
    });
    let body = json!({ "platform": platform, "webhook_secret": "s", "config": config });
    let request = Request::builder()
        .method("POST")
        .uri("/v1/connectors/credentials")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.oneshot(request).await.unwrap().status().as_u16()
}

#[tokio::test]
async fn a_bad_shop_address_is_refused_at_save() {
    let saved = Arc::new(Saved::default());
    for url in ["http://127.0.0.1/", "http://omnideliv:8091", "shop.example.com", ""] {
        let status = save(saved.clone(), "woocommerce", json!({ "store_url": url })).await;
        assert!((400..500).contains(&status), "store_url {url:?}: {status}");
    }
    for domain in [
        "https://shop.example.com", "shop.example.com/admin", "shop.example.com:8443",
        "user@shop.example.com", "shop.example.com?x=1", "shop.example.com#x",
        "shop.example.com\\x", " shop.example.com", "127.0.0.1", "0x7f.1", "identity",
        "db.internal", "",
    ] {
        let status = save(saved.clone(), "shopify", json!({ "shop_domain": domain })).await;
        assert!((400..500).contains(&status), "shop_domain {domain:?}: {status}");
    }
    assert!(saved.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_public_shop_address_is_saved() {
    let saved = Arc::new(Saved::default());
    let woo = json!({ "store_url": "https://mystore.example.com/shop" });
    let shop = json!({ "shop_domain": "My-Store.example.com" });
    assert_eq!(save(saved.clone(), "woocommerce", woo).await, 201);
    assert_eq!(save(saved.clone(), "shopify", shop).await, 201);
    assert_eq!(saved.0.lock().unwrap().len(), 2);
}

/// A local shop answering `status` with `body` to everything.
async fn shop(status: u16, body: String) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().fallback(any(move |request: Request<Body>| {
        log.lock().unwrap().push(format!("{} {}", request.method(), request.uri().path()));
        let body = body.clone();
        async move { (StatusCode::from_u16(status).unwrap(), body) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, seen)
}

fn creds(platform: Platform, config: Value) -> ConnectorCredentials {
    ConnectorCredentials {
        id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4(),
        merchant_id: Uuid::new_v4(),
        tenant_slug: "demo".into(),
        platform,
        webhook_secret: "s".into(),
        config,
        is_active: true,
        last_synced_at: None,
        sync_interval_mins: None,
        created_at: Utc::now(),
    }
}

fn woo(addr: SocketAddr) -> ConnectorCredentials {
    creds(
        Platform::Woocommerce,
        json!({ "store_url": format!("http://{addr}"), "consumer_key": "k", "consumer_secret": "s" }),
    )
}

#[tokio::test]
async fn a_shop_is_still_read_and_written() {
    let (addr, seen) = shop(200, "[]".into()).await;
    let client = OutboundClient::allowing(TIMEOUT, addr).unwrap();

    woocommerce::push_tracking_back(&client, &woo(addr), 7, "AWB", "https://t", false)
        .await
        .expect("push");
    woocommerce_catalog::fetch_products(&client, &woo(addr)).await.expect("fetch");

    assert_eq!(
        *seen.lock().unwrap(),
        ["PUT /wp-json/wc/v3/orders/7", "GET /wp-json/wc/v3/products"]
    );
}

#[tokio::test]
async fn a_stored_address_inside_the_platform_is_never_called() {
    let (addr, seen) = shop(200, "[]".into()).await;
    let client = OutboundClient::new(TIMEOUT).unwrap();
    let shopify_creds = creds(
        Platform::Shopify,
        json!({ "shop_domain": addr.to_string(), "admin_api_token": "t" }),
    );

    assert!(woocommerce::push_tracking_back(&client, &woo(addr), 7, "A", "u", false).await.is_err());
    assert!(woocommerce_catalog::fetch_products(&client, &woo(addr)).await.is_err());
    assert!(shopify::push_tracking_back(&client, &shopify_creds, 7, "A", "u", false).await.is_err());
    assert!(shopify_catalog::fetch_products(&client, &shopify_creds).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_shops_error_body_is_capped() {
    let (addr, _) = shop(500, "~".repeat(10_000)).await;
    let client = OutboundClient::allowing(TIMEOUT, addr).unwrap();

    let push = woocommerce::push_tracking_back(&client, &woo(addr), 7, "A", "u", false).await;
    let fetch = woocommerce_catalog::fetch_products(&client, &woo(addr)).await.map(|_| ());

    for result in [push, fetch] {
        let message = result.unwrap_err().to_string();
        assert_eq!(message.matches('~').count(), 500, "{message}");
    }
}
