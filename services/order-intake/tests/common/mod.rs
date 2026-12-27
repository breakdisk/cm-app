//! The router over a real database, for suites that only read and write it.
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::{future::Future, pin::Pin, sync::Arc};

use async_trait::async_trait;
use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt as _;
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt as _;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_order_intake::{
    api::http::{router, AppState},
    application::{
        commands::AddressInput,
        queries::ShipmentQueryService,
        services::shipment_service::{AddressNormalizer, EventPublisher, ShipmentRepository, ShipmentService},
    },
    domain::value_objects::{AwbGenerator, AwbGeneratorError},
    infrastructure::db::{box_orders::PgBoxOrderRepository, PgShipmentRepository},
};
use logisticos_types::awb::{Awb, ServiceCode, TenantCode};

const JWT_SECRET: &str = "counts-test";

/// Nothing here books a shipment, so none of these is ever asked.
struct Unused;
impl EventPublisher for Unused {
    fn publish<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}
impl AddressNormalizer for Unused {
    fn normalize<'a>(
        &'a self,
        _: &'a AddressInput,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<logisticos_types::Address>> + Send + 'a>> {
        Box::pin(async { Err(anyhow::anyhow!("not used")) })
    }
}
#[async_trait]
impl AwbGenerator for Unused {
    async fn next_awb(&self, tenant: &TenantCode, service: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        Ok(Awb::generate(tenant, service, 1))
    }
}

pub struct Ctx {
    pub pool: PgPool,
    app: Router,
    jwt: JwtService,
}

pub async fn ctx() -> Option<Ctx> {
    let pool = match std::env::var("DATABASE_URL") {
        Ok(url) => PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect"),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        }
    };
    let repo: Arc<dyn ShipmentRepository> = Arc::new(PgShipmentRepository { pool: pool.clone() });
    let svc = ShipmentService::new(
        Arc::clone(&repo),
        Arc::new(Unused),
        Arc::new(Unused),
        Arc::new(Unused),
        None,
        None,
        Default::default(),
        Default::default(),
    );
    let state = AppState {
        svc: Arc::new(svc),
        query: Arc::new(ShipmentQueryService::new(repo)),
        jwt: Arc::new(JwtService::new(JWT_SECRET, 3600, 86400)),
        pool: pool.clone(),
        box_repo: Arc::new(PgBoxOrderRepository { pool: pool.clone() }),
    };
    Some(Ctx { pool, app: router(state), jwt: JwtService::new(JWT_SECRET, 3600, 86400) })
}

pub fn token(c: &Ctx, tenant: Uuid, role: &str, pid: Option<Uuid>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        Uuid::new_v4(), tenant, "test-tenant".into(), "starter".into(), format!("{role}@test.local"),
        vec![role.to_string()], permissions, 3600,
    )
    .with_partner(pid);
    c.jwt.issue_access_token(claims).expect("token")
}

pub async fn send(c: &Ctx, token: &str, method: &str, uri: &str, body: &Value) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(if method == "GET" { String::new() } else { body.to_string() }))
        .expect("request");
    let resp = c.app.clone().oneshot(req).await.expect("response");
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}
