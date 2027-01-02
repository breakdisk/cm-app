//! Who may manage a company's shop connections. The real router, with a store
//! that holds nothing.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{body::Body, http::Request, Router};
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_connectors::{
    api::http::{router, AppState},
    application::ConnectorService,
    domain::{entities::ConnectorCredentials, repositories::CredentialsRepository},
    infrastructure::{company_check::CompanyCheck, order_intake_client::OrderIntakeClient},
};
use logisticos_errors::AppResult;
use logisticos_outbound::OutboundClient;
use tower::ServiceExt;
use uuid::Uuid;

mod support;

struct NoShops;

#[async_trait]
impl CredentialsRepository for NoShops {
    async fn find(&self, _t: Uuid, _p: &str) -> AppResult<Option<ConnectorCredentials>> { Ok(None) }
    async fn upsert(&self, _c: &ConnectorCredentials) -> AppResult<()> { Ok(()) }
    async fn delete(&self, _t: Uuid, _p: &str) -> AppResult<()> { Ok(()) }
    async fn claim_due_syncs(&self, _limit: i64) -> AppResult<Vec<ConnectorCredentials>> { Ok(vec![]) }
    async fn record_sync_result(&self, _id: Uuid, _error: Option<&str>) -> AppResult<()> { Ok(()) }
    async fn set_pickup_address(
        &self, _t: Uuid, _p: &str, _a: &logisticos_connectors::domain::entities::PickupAddress,
    ) -> AppResult<bool> { Ok(true) }
    async fn list_for_tenant(&self, _t: Uuid) -> AppResult<Vec<ConnectorCredentials>> { Ok(vec![]) }
}

const KEY: &str = "test-only-signing-key-0123456789abcdef";

fn app() -> Router {
    router(AppState {
        svc: Arc::new(ConnectorService::new(
            Arc::new(NoShops),
            Arc::new(support::NoDatabase::default()),
            Arc::new(OrderIntakeClient::new("http://127.0.0.1:9".into())),
            Arc::new(CompanyCheck::new("http://127.0.0.1:9".into())),
        )),
        jwt: Arc::new(JwtService::new(KEY, 3600, 86_400)),
        public_url: "http://localhost".into(),
        omnideliv: None,
        http: OutboundClient::new(std::time::Duration::from_secs(1)).expect("client"),
    })
}

async fn status(method: &str, path: &str, permissions: Option<&[&str]>) -> u16 {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(permissions) = permissions {
        let claims = Claims::new(
            Uuid::new_v4(), Uuid::new_v4(), "t".into(), "starter".into(), "u@test.local".into(),
            vec![], permissions.iter().map(|p| (*p).to_owned()).collect(), 3600,
        );
        let token = JwtService::new(KEY, 3600, 86_400).issue_access_token(claims).expect("token");
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request
        .header("content-type", "application/json")
        .body(Body::from(r#"{"platform":"shopify","webhook_secret":"s","config":{}}"#))
        .expect("request");
    app().oneshot(request).await.expect("response").status().as_u16()
}

const GUARDED: [(&str, &str); 4] = [
    ("GET", "/v1/connectors/credentials"),
    ("POST", "/v1/connectors/credentials"),
    ("DELETE", "/v1/connectors/credentials/shopify"),
    ("POST", "/v1/connectors/catalog/sync"),
];

#[tokio::test]
async fn a_vendor_cannot_reach_the_companys_shop_connections() {
    let vendor = default_permissions_for_role("vendor");
    assert_eq!(vendor, ["vendors:operate-own"]);
    for (method, path) in GUARDED {
        assert_eq!(status(method, path, Some(&vendor)).await, 403, "{method} {path}");
        assert_eq!(status(method, path, None).await, 401, "{method} {path}");
    }
}

#[tokio::test]
async fn whoever_ships_for_the_company_passes_the_check() {
    for (method, path) in GUARDED {
        let got = status(method, path, Some(&["shipments:bulk"])).await;
        assert!(got != 401 && got != 403, "{method} {path}: {got}");
    }
    assert_eq!(status("GET", "/v1/connectors/credentials", Some(&["shipments:bulk"])).await, 200);
}

/// The shop signs these itself; no login is asked for.
#[tokio::test]
async fn webhooks_stay_open() {
    let tenant = Uuid::new_v4();
    for platform in ["shopify", "woocommerce"] {
        let path = format!("/v1/connectors/{platform}/{tenant}/webhook");
        assert_eq!(status("POST", &path, None).await, 200, "{platform}");
    }
}
