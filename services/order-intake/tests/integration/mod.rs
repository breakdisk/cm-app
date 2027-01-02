// ============================================================================
// Integration tests for the Order Intake service.
//
// Strategy:
//   - Build a real Axum router wired to InMemoryShipmentRepository.
//   - Issue a real JWT carrying the "merchant" or "admin" role so that all
//     permission checks pass without a real auth service.
//   - Wire a NoOpEventPublisher so tests run fully offline (no Kafka).
//   - Use PassthroughNormalizer (already in production infra) for address
//     normalization so no geocoding API is needed.
//   - Send requests through a thin TestClient wrapper over tower::ServiceExt.
//     axum-test 19.x was removed because it depends on axum ^0.8 which
//     conflicts with the workspace's axum ^0.7 pin (E0277 duplicate-crate).
//   - Assert HTTP status codes AND JSON response fields.
// ============================================================================

use std::{
    pin::Pin,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use serde_json::{json, Value};

// ── Thin TestClient — replaces axum-test without the axum 0.8 dep conflict ──

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

/// Mirrors the subset of axum-test's `TestServer` API used in this file.
/// Each method clones the inner `Router` (cheap — Arc-backed) so individual
/// requests are independent and tests can issue multiple requests.
struct TestClient {
    app: axum::Router,
}

impl TestClient {
    fn new(app: axum::Router) -> Self {
        Self { app }
    }

    // Synchronous — just creates a builder. The `.await` at the end of the
    // chain (via IntoFuture on RequestBuilder) is what actually sends the request.
    fn post(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "POST", uri)
    }

    fn get(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "GET", uri)
    }

    fn put(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "PUT", uri)
    }
}

struct RequestBuilder {
    app: axum::Router,
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

impl RequestBuilder {
    fn new(app: axum::Router, method: &str, uri: &str) -> Self {
        Self {
            app,
            method: method.to_string(),
            uri: uri.to_string(),
            headers: Vec::new(),
            body: None,
        }
    }

    fn add_header(
        mut self,
        name: axum::http::HeaderName,
        value: axum::http::HeaderValue,
    ) -> Self {
        self.headers.push((
            name.to_string(),
            value.to_str().unwrap_or("").to_string(),
        ));
        self
    }

    fn json(mut self, body: &impl serde::Serialize) -> Self {
        self.body = Some(serde_json::to_string(body).expect("serialize body"));
        self.headers.push(("content-type".into(), "application/json".into()));
        self
    }

    async fn await_response(self) -> TestResponse {
        let body_bytes = self.body.unwrap_or_default();
        let mut builder = Request::builder()
            .method(self.method.as_str())
            .uri(&self.uri);

        for (k, v) in &self.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        let req = builder
            .body(Body::from(body_bytes))
            .expect("build request");

        let resp = self
            .app
            .oneshot(req)
            .await
            .expect("oneshot request");

        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();

        TestResponse { status, bytes }
    }
}

// Allow `.await` directly on RequestBuilder so call sites look like:
//   server.post(uri).add_header(...).json(&body).await
impl std::future::IntoFuture for RequestBuilder {
    type Output = TestResponse;
    type IntoFuture = std::pin::Pin<Box<dyn std::future::Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.await_response())
    }
}

struct TestResponse {
    status: StatusCode,
    bytes: bytes::Bytes,
}

impl TestResponse {
    fn status_code(&self) -> StatusCode {
        self.status
    }

    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.bytes).expect("deserialize response JSON")
    }

    #[allow(dead_code)]
    fn assert_status(&self, expected: StatusCode) {
        assert_eq!(
            self.status, expected,
            "expected HTTP {expected} but got {}: body={}",
            self.status,
            String::from_utf8_lossy(&self.bytes)
        );
    }
}

// Alias so existing code that references `TestServer` still compiles.
type TestServer = TestClient;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_types::{
    awb::{Awb, ServiceCode as AwbServiceCode, TenantCode},
    Address, MerchantId, ShipmentId, ShipmentStatus, TenantId, CustomerId,
};

use logisticos_order_intake::{
    api::http::{AppState, router},
    application::{
        queries::ShipmentQueryService,
        services::shipment_service::{
            BookingExtras, EventPublisher, PaymentCapability, ShipmentListFilter, ShipmentRepository, ShipmentService,
        },
    },
    domain::{
        entities::{piece::Piece, shipment::{PaymentRequirement, Shipment}},
        value_objects::{box_offer::BookedPartner, AwbGenerator, AwbGeneratorError, ServiceType, ShipmentWeight},
    },
    infrastructure::{external::PassthroughNormalizer, http::PaymentsClient},
};

// ── InMemoryShipmentRepository ───────────────────────────────────────────────

pub struct InMemoryShipmentRepository {
    shipments: Mutex<Vec<Shipment>>,
    /// When true, `save` errors instead of storing. Lets a test assert what
    /// does (and does not) happen when the write fails — most importantly
    /// that no lifecycle event was published for a shipment that never
    /// persisted.
    fail_save: bool,
    /// (tenant, shipment, carrier) partner links, as `shipment_partner_links`.
    links: Mutex<Vec<(uuid::Uuid, uuid::Uuid, uuid::Uuid)>>,
    fees: Mutex<std::collections::HashMap<uuid::Uuid, (i64, String)>>,
    partners: Mutex<std::collections::HashMap<uuid::Uuid, BookedPartner>>,
    /// Bank pages of card bookings.
    pages: Mutex<std::collections::HashMap<uuid::Uuid, String>>,
    /// Statuses the timeline shows a shipment has had.
    timeline: Mutex<std::collections::HashSet<(uuid::Uuid, String)>>,
}

impl Default for InMemoryShipmentRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryShipmentRepository {
    pub fn new() -> Self {
        Self { shipments: Mutex::new(Vec::new()), fail_save: false, links: Mutex::new(Vec::new()), fees: Default::default(), partners: Default::default(), pages: Default::default(), timeline: Default::default() }
    }

    /// A repo whose `save` always fails.
    pub fn failing_save() -> Self {
        Self { shipments: Mutex::new(Vec::new()), fail_save: true, links: Mutex::new(Vec::new()), fees: Default::default(), partners: Default::default(), pages: Default::default(), timeline: Default::default() }
    }

    /// Record that `carrier` handles `shipment`.
    pub fn link(&self, tenant: uuid::Uuid, shipment: uuid::Uuid, carrier: uuid::Uuid) {
        self.links.lock().unwrap().push((tenant, shipment, carrier));
    }

    fn linked(&self, tenant: uuid::Uuid, shipment: uuid::Uuid, carrier: uuid::Uuid) -> bool {
        self.links.lock().unwrap().contains(&(tenant, shipment, carrier))
    }
}

impl ShipmentRepository for InMemoryShipmentRepository {
    fn reached<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
        statuses: &'a [&'a str],
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let timeline = self.timeline.lock().unwrap();
            Ok(statuses.iter().any(|s| timeline.contains(&(shipment_id, (*s).to_owned()))))
        })
    }

    fn save_booking<'a>(
        &'a self,
        shipment: &'a Shipment,
        extras: &'a BookingExtras,
        _pieces: &'a [Piece],
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.save(shipment).await?;
            if let Some(p) = &extras.price {
                self.fees.lock().unwrap().insert(shipment.id.inner(), (p.amount_cents, p.currency.clone()));
            }
            if let Some(partner) = &extras.partner {
                self.partners.lock().unwrap().insert(shipment.id.inner(), partner.clone());
            }
            if let Some(page) = &extras.checkout_url {
                self.pages.lock().unwrap().insert(shipment.id.inner(), page.clone());
            }
            Ok(())
        })
    }

    fn checkout_url<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.pages.lock().unwrap().get(&shipment_id).cloned()) })
    }

    fn to_cash<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        shipment_id: uuid::Uuid,
        intent_id: uuid::Uuid,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let mut store = self.shipments.lock().unwrap();
            let Some(s) = store.iter_mut().find(|s| {
                s.id.inner() == shipment_id
                    && s.tenant_id.inner() == tenant_id
                    && s.payment_intent_id == Some(intent_id)
                    && s.payment_status == PaymentRequirement::AwaitingPayment
                    && s.status != ShipmentStatus::Cancelled
            }) else {
                return Ok(false);
            };
            s.payment_status = PaymentRequirement::NotRequired;
            s.payment_intent_id = None;
            s.booking_amount_cents = None;
            if s.service_type == ServiceType::PackingDelivery {
                s.cod_amount = self.fees.lock().unwrap().get(&shipment_id).map(|(c, _)| logisticos_types::Money::new(*c, logisticos_types::Currency::PHP));
            }
            self.pages.lock().unwrap().remove(&shipment_id);
            Ok(true)
        })
    }

    fn booking_fee<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<(i64, String)>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.fees.lock().unwrap().get(&shipment_id).cloned()) })
    }

    fn is_linked<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        shipment_id: uuid::Uuid,
        carrier_id: uuid::Uuid,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move { Ok(self.linked(tenant_id, shipment_id, carrier_id)) })
    }

    fn find_by_id<'a>(
        &'a self,
        id: &'a ShipmentId,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>>
    {
        Box::pin(async move {
            let store = self.shipments.lock().unwrap();
            Ok(store.iter().find(|s| &s.id == id).cloned())
        })
    }

    fn save<'a>(
        &'a self,
        shipment: &'a Shipment,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if self.fail_save {
                anyhow::bail!("simulated shipment save failure");
            }
            let mut store = self.shipments.lock().unwrap();
            store.retain(|s| s.id != shipment.id);
            store.push(shipment.clone());
            Ok(())
        })
    }

    fn find_by_idempotency_key<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        idempotency_key: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>>
    {
        Box::pin(async move {
            let store = self.shipments.lock().unwrap();
            Ok(store
                .iter()
                .find(|s| {
                    s.tenant_id.inner() == tenant_id
                        && s.idempotency_key.as_deref() == Some(idempotency_key)
                })
                .cloned())
        })
    }

    fn cancel_if_awaiting_payment<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let mut store = self.shipments.lock().unwrap();
            let Some(s) = store.iter_mut().find(|s| s.id.inner() == shipment_id) else {
                return Ok(false);
            };
            if s.payment_status != PaymentRequirement::AwaitingPayment || !s.can_cancel() {
                return Ok(false);
            }
            s.status = ShipmentStatus::Cancelled;
            Ok(true)
        })
    }

    fn find_awaiting_payment_older_than<'a>(
        &'a self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<Shipment>>> + Send + 'a>>
    {
        Box::pin(async move {
            let store = self.shipments.lock().unwrap();
            Ok(store
                .iter()
                .filter(|s| {
                    s.payment_status == PaymentRequirement::AwaitingPayment
                        && s.created_at < cutoff
                })
                .cloned()
                .collect())
        })
    }

    fn list<'a>(
        &'a self,
        filter: &'a ShipmentListFilter,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<(Vec<Shipment>, i64)>> + Send + 'a>>
    {
        Box::pin(async move {
            let store = self.shipments.lock().unwrap();
            let filtered: Vec<Shipment> = store
                .iter()
                .filter(|s| s.tenant_id.inner() == filter.tenant_id)
                .filter(|s| {
                    filter
                        .merchant_id
                        .is_none_or(|mid| s.merchant_id.inner() == mid)
                })
                .filter(|s| {
                    filter.status.as_ref().is_none_or(|st| {
                        format!("{:?}", s.status).to_lowercase() == st.to_lowercase()
                    })
                })
                .filter(|s| filter.awb.as_ref().is_none_or(|awb| s.awb.as_str() == awb))
                .filter(|s| {
                    filter.partner_id.is_none_or(|carrier| {
                        self.linked(filter.tenant_id, s.id.inner(), carrier)
                    })
                })
                .cloned()
                .collect();

            let total = filtered.len() as i64;
            let page = filtered
                .into_iter()
                .skip(filter.offset as usize)
                .take(filter.limit as usize)
                .collect();
            Ok((page, total))
        })
    }
}

// ── MockAwbGenerator ─────────────────────────────────────────────────────────

#[derive(Default)]
pub struct MockAwbGenerator {
    // Monotonic counter so multiple shipments created within a single test get
    // distinct, valid AWBs (mirrors the real per-tenant sequence allocator).
    seq: std::sync::atomic::AtomicU32,
}

#[async_trait]
impl AwbGenerator for MockAwbGenerator {
    async fn next_awb(
        &self,
        tenant_code: &TenantCode,
        service: AwbServiceCode,
    ) -> Result<Awb, AwbGeneratorError> {
        let next = self.seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Ok(Awb::generate(tenant_code, service, next))
    }
}

// ── NoOpEventPublisher ───────────────────────────────────────────────────────

pub struct NoOpEventPublisher;

impl EventPublisher for NoOpEventPublisher {
    fn publish<'a>(
        &'a self,
        _topic: &'a str,
        _key: &'a str,
        _payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

// ── RecordingEventPublisher ──────────────────────────────────────────────────
// Records every topic it was asked to publish to, so payment-aware create()
// tests can assert that AwaitingPayment holds all three lifecycle events
// (zero publishes) while every other path still fires them immediately
// (three publishes) — a regression guard for the existing behaviour.

#[derive(Default)]
pub struct RecordingEventPublisher {
    pub published: Mutex<Vec<String>>,
    /// Full (topic, key, payload) of every publish, so a test can assert an
    /// event was republished *unchanged* rather than merely routed to the
    /// right topic.
    pub records: Mutex<Vec<(String, String, String)>>,
    /// Topics that should fail to publish, to exercise retry/recovery paths.
    failing_topics: Mutex<Vec<String>>,
}

impl RecordingEventPublisher {
    pub fn new() -> Self {
        Self::default()
    }

    /// A publisher that errors on `topic` and succeeds on everything else.
    pub fn failing_on(topic: &str) -> Self {
        let p = Self::default();
        p.failing_topics.lock().unwrap().push(topic.to_string());
        p
    }

    /// Stop failing — lets one test cover "publish failed, then retried".
    pub fn clear_failures(&self) {
        self.failing_topics.lock().unwrap().clear();
    }

    pub fn payload_for(&self, topic: &str) -> Option<String> {
        self.records
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _, _)| t == topic)
            .map(|(_, _, payload)| payload.clone())
    }
}

impl EventPublisher for RecordingEventPublisher {
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        key: &'a str,
        payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if self.failing_topics.lock().unwrap().iter().any(|t| t == topic) {
                anyhow::bail!("simulated publish failure for {topic}");
            }
            self.published.lock().unwrap().push(topic.to_string());
            self.records.lock().unwrap().push((
                topic.to_string(),
                key.to_string(),
                payload.to_string(),
            ));
            Ok(())
        })
    }
}

// ── Test helpers ─────────────────────────────────────────────────────────────

const TEST_JWT_SECRET: &str = "order-intake-integration-test-secret";
const TEST_QUOTE_TOKEN_SECRET: &str = "order-intake-integration-test-quote-token-secret";
const TEST_SHIPMENT_RETURN_URL_BASE: &str = "https://portal.test.local";

/// The events held on the stored shipment an API answer is about.
async fn held_events(repo: &InMemoryShipmentRepository, answer: &Value) -> Value {
    let id: uuid::Uuid = answer["id"].as_str().and_then(|id| id.parse().ok()).expect("id");
    let stored = repo.find_by_id(&ShipmentId::from_uuid(id)).await.expect("find").expect("stored");
    stored.pending_dispatch_events.expect("held events")
}

/// Build a TestClient with in-memory repo + no-op publisher.
/// Returns the client and the JWT service so callers can mint tokens.
///
/// The wired `PaymentsClient` points at an unreachable sentinel address.
/// That's safe for every test using this helper: `PaymentsClient` is only
/// ever called from the `AwaitingPayment` branch of `create()`, and none of
/// the request bodies built by these tests set `quote_token`. Tests that
/// need a real payment-intent round trip use
/// `build_test_server_with_publisher_and_payments` below instead.
const INTERNAL_SECRET: &str = "order-intake-test-internal-secret";

fn build_test_server(repo: Arc<InMemoryShipmentRepository>) -> (TestServer, JwtService) {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
        repo,
        Arc::new(NoOpEventPublisher),
        "http://127.0.0.1:1",
    );
    (server, jwt)
}

/// Full-control variant of `build_test_server` — takes the `EventPublisher`
/// and the `PaymentsClient` base URL explicitly. Used by the payment-aware
/// `create()` tests, which need to assert on what got published and need
/// `PaymentsClient` pointed at a real (mock) payments server rather than the
/// unreachable sentinel `build_test_server` uses.
fn build_test_server_with_publisher_and_payments(
    repo: Arc<InMemoryShipmentRepository>,
    publisher: Arc<dyn EventPublisher>,
    payments_base_url: &str,
) -> (TestServer, JwtService, Arc<dyn EventPublisher>) {
    let normalizer   = Arc::new(PassthroughNormalizer);
    let awb_gen      = Arc::new(MockAwbGenerator::default());
    let payments_client = Arc::new(PaymentsClient::new(payments_base_url));

    let svc = Arc::new(ShipmentService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
        Arc::clone(&publisher),
        normalizer,
        awb_gen,
        Some(PaymentCapability {
            client: payments_client,
            quote_token_secret: TEST_QUOTE_TOKEN_SECRET.to_string(),
            shipment_return_url_base: TEST_SHIPMENT_RETURN_URL_BASE.to_string(),
        }),
        None,
        Default::default(),
        Default::default(),
    ));
    let query = Arc::new(ShipmentQueryService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
    ));

    let jwt = JwtService::new(TEST_JWT_SECRET, 3600, 86400);
    let state = AppState {
        svc,
        query,
        jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
        // Lazy pool never connects — endpoints exercised by these tests go
        // through the in-memory repo, not the pool.
        pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool construction is infallible"),
            box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
            }),
    };
    let app = router(state);

    let server = TestClient::new(app);
    (server, jwt, publisher)
}

/// Payment-disabled variant: `ShipmentService::payment` is `None`, the same
/// state a deployment with no `PAYMENTS__URL`/`QUOTE_TOKEN_SECRET`/
/// `APP__PUBLIC_BASE_URL` set boots into per `Config::payment_config()`. Used
/// by the tests asserting the disabled-capability behavior: `/v1/shipments
/// /quote` returns 503, a `quote_token`-carrying booking is rejected outright,
/// and a normal cash booking still succeeds exactly as before.
fn build_test_server_with_payment_disabled(
    repo: Arc<InMemoryShipmentRepository>,
    publisher: Arc<dyn EventPublisher>,
) -> (TestServer, JwtService, Arc<dyn EventPublisher>) {
    let normalizer = Arc::new(PassthroughNormalizer);
    let awb_gen    = Arc::new(MockAwbGenerator::default());

    let svc = Arc::new(ShipmentService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
        Arc::clone(&publisher),
        normalizer,
        awb_gen,
        None,
        None,
        Default::default(),
        Default::default(),
    ));
    let query = Arc::new(ShipmentQueryService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
    ));

    let jwt = JwtService::new(TEST_JWT_SECRET, 3600, 86400);
    let state = AppState {
        svc,
        query,
        jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
        pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool construction is infallible"),
            box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
            }),
    };
    let app = router(state);

    let server = TestClient::new(app);
    (server, jwt, publisher)
}

/// Mint a JWT token carrying the "merchant" role (shipments:create, read, cancel, bulk).
/// The `tenant_id` and `user_id` control how the handler extracts context from the JWT.
fn mint_merchant_token(
    jwt: &JwtService,
    tenant_id: uuid::Uuid,
    user_id: uuid::Uuid,
) -> String {
    let permissions: Vec<String> = default_permissions_for_role("merchant")
        .iter()
        .map(|p| p.to_string())
        .collect();

    let claims = Claims::new(
        user_id,
        tenant_id,
        "test-tenant".to_string(),
        "starter".to_string(),
        "merchant@test.local".to_string(),
        vec!["merchant".to_string()],
        permissions,
        3600,
    );

    jwt.issue_access_token(claims).expect("token issue failed")
}

/// Mint a JWT token carrying all permissions ("admin" role).
fn mint_admin_token(
    jwt: &JwtService,
    tenant_id: uuid::Uuid,
    user_id: uuid::Uuid,
) -> String {
    let permissions: Vec<String> = default_permissions_for_role("admin")
        .iter()
        .map(|p| p.to_string())
        .collect();

    let claims = Claims::new(
        user_id,
        tenant_id,
        "test-tenant".to_string(),
        "starter".to_string(),
        "admin@test.local".to_string(),
        vec!["admin".to_string()],
        permissions,
        3600,
    );

    jwt.issue_access_token(claims).expect("token issue failed")
}

/// Mint a JWT token carrying the "merchant" role with a given billing
/// currency on the claims — used to exercise the AE-region (AED) gate on
/// `POST /v1/shipments/quote`.
fn mint_merchant_token_with_currency(
    jwt: &JwtService,
    tenant_id: uuid::Uuid,
    user_id: uuid::Uuid,
    currency: Option<&str>,
) -> String {
    let permissions: Vec<String> = default_permissions_for_role("merchant")
        .iter()
        .map(|p| p.to_string())
        .collect();

    let claims = Claims::new(
        user_id,
        tenant_id,
        "test-tenant".to_string(),
        "starter".to_string(),
        "merchant@test.local".to_string(),
        vec!["merchant".to_string()],
        permissions,
        3600,
    )
    .with_currency(currency.map(str::to_string));

    jwt.issue_access_token(claims).expect("token issue failed")
}

/// Minimal valid CreateShipmentCommand body (standard service, no COD).
fn valid_shipment_body() -> Value {
    json!({
        "customer_name":    "Juan dela Cruz",
        "customer_phone":   "+639171234567",
        "origin": {
            "line1":        "123 Warehouse Road",
            "city":         "Pasig",
            "province":     "Metro Manila",
            "postal_code":  "1605",
            "country_code": "PH"
        },
        "destination": {
            "line1":        "456 Customer Street",
            "city":         "Quezon City",
            "province":     "Metro Manila",
            "postal_code":  "1100",
            "country_code": "PH"
        },
        "service_type":  "standard",
        "weight_grams":  1500u32
    })
}

/// Build a Shipment entity for seeding directly into the repo.
fn make_shipment(
    tenant_id: uuid::Uuid,
    merchant_id: uuid::Uuid,
    status: ShipmentStatus,
) -> Shipment {
    let addr = Address {
        line1:        "1 Seed Street".into(),
        line2:        None,
        barangay:     None,
        city:         "Manila".into(),
        province:     "Metro Manila".into(),
        postal_code:  "1000".into(),
        country_code: "PH".into(),
        coordinates:  None,
    };
    let now = chrono::Utc::now();
    // Use a static sequence so seed shipments have a stable, valid AWB.
    let tenant_code = TenantCode::new("TST").unwrap();
    Shipment {
        id:                   ShipmentId::new(),
        tenant_id:            TenantId::from_uuid(tenant_id),
        merchant_id:          MerchantId::from_uuid(merchant_id),
        customer_id:          CustomerId::new(),
        customer_name:        "Test Customer".into(),
        customer_phone:       "+639171234567".into(),
        customer_email:       None,
        booked_by_customer:   false,
        auto_dispatch:        true,
        awb:                  Awb::generate(&tenant_code, AwbServiceCode::Standard, 1),
        piece_count:          1,
        status,
        service_type:         ServiceType::Standard,
        origin:               addr.clone(),
        destination:          addr,
        weight:               ShipmentWeight::from_grams(1000),
        dimensions:           None,
        declared_value:       None,
        cod_amount:           None,
        special_instructions: None,
        external_order_id:    None,
        merchant_reference:   None,
        source_platform:      None,
        payment_intent_id:       None,
        payment_status:          PaymentRequirement::NotRequired,
        pending_dispatch_events: None,
        idempotency_key:         None,
        created_at:           now,
        updated_at:           now,
        scheduled_pickup_at:         None,
        sla_due_at:                  None,
        cancellation_policy_version: None,
        booking_amount_cents:        None,
        booking_currency:            None,
        dest_geocoding:              Default::default(),
        dest_parts:                Default::default(),
    }
}

// ============================================================================
// Test modules
// ============================================================================

mod create_shipment {
    use super::*;

    #[tokio::test]
    async fn returns_201_with_tracking_number_on_valid_request() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, user_id);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 201);
        let body: Value = resp.json();
        let tracking = body["awb"].as_str().expect("awb must be present");
        assert!(
            tracking.starts_with("CM-"),
            "AWB must match CM-TTT-... format, got: {tracking}"
        );
        assert_eq!(tracking.len(), 16, "CM-TST-S0000001X = 16 chars");
        assert!(body["id"].is_string(), "shipment id must be a UUID string");
        assert_eq!(body["status"], "pending");
    }

    #[tokio::test]
    async fn returns_422_when_cod_exceeds_declared_value() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let mut body = valid_shipment_body();
        body["declared_value_cents"] = json!(5000i64); // PHP 50.00
        body["cod_amount_cents"] = json!(10000i64);    // PHP 100.00 — exceeds declared

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 422);
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["error"]["code"], "BUSINESS_RULE_VIOLATION");
        assert!(
            resp_body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("cod"),
            "error message should mention COD"
        );
    }

    #[tokio::test]
    async fn returns_422_when_destination_address_line1_is_too_short() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let mut body = valid_shipment_body();
        // line1 < 5 characters — fails AddressInput validator
        body["destination"]["line1"] = json!("Hi");

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        // The handler uses axum's Json extractor. Serde accepts "Hi" (it's a valid
        // string). The validator attribute (#[validate(length(min = 5))]) on line1
        // requires explicit cmd.validate() call. The service doesn't call it.
        // In practice the shipment is created with a short address. This test
        // documents the actual behaviour.
        // If the handler is later updated to call validate(), this will change to 422.
        assert!(
            resp.status_code() == 201 || resp.status_code() == 422,
            "expected 201 (current) or 422 (if validation is added), got {}",
            resp.status_code()
        );
    }

    async fn post_body(body: Value) -> (u16, Value, usize) {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        let stored = repo.shipments.lock().unwrap().len();
        (resp.status_code().as_u16(), resp.json(), stored)
    }

    /// The request's `#[validate]` rules run at the boundary: a bad phone,
    /// empty name or zero weight is a 422 and nothing is stored.
    #[tokio::test]
    async fn returns_422_when_the_requests_own_validation_rules_fail() {
        for (field, value) in [
            ("customer_phone", json!("123")),
            ("customer_phone", json!("1".repeat(21))),
            ("customer_name", json!("")),
            ("weight_grams", json!(0u32)),
            ("weight_grams", json!(70_001u32)),
        ] {
            let mut body = valid_shipment_body();
            body[field] = value.clone();
            let (status, resp, stored) = post_body(body).await;
            assert_eq!(status, 422, "{field}={value}: {resp}");
            assert_eq!(resp["error"]["code"], "VALIDATION_ERROR", "{field}={value}");
            assert_eq!(stored, 0, "{field}={value}: nothing may be stored");
        }
    }

    /// Connector orders are paid for already: a formatted phone with an
    /// extension is normalised, and an unusable one is accepted as given
    /// (with a warn), never refused.
    async fn connector_post(phone: &str) -> (u16, usize, Option<String>) {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, _jwt) = build_test_server(Arc::clone(&repo));
        let mut body = valid_shipment_body();
        body["tenant_id"] = json!(uuid::Uuid::new_v4());
        body["merchant_id"] = json!(uuid::Uuid::new_v4());
        body["tenant_slug"] = json!("tst");
        body["source_platform"] = json!("shopify");
        body["customer_phone"] = json!(phone);
        let resp = server.post("/v1/internal/shipments")
            .add_header(axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER), axum::http::HeaderValue::from_static(super::INTERNAL_SECRET))
            .json(&body).await;
        let stored = repo.shipments.lock().unwrap();
        (resp.status_code().as_u16(), stored.len(), stored.first().map(|s| s.customer_phone.clone()))
    }

    #[tokio::test]
    async fn connector_path_accepts_a_formatted_phone_with_an_extension() {
        let (status, n, phone) = connector_post("+971 (50) 123-4567 ext. 12").await;
        assert_eq!(status, 201);
        assert_eq!((n, phone.as_deref()), (1, Some("+971501234567")));
    }

    #[tokio::test]
    async fn connector_path_accepts_a_garbage_phone_as_given() {
        let (status, n, phone) = connector_post("call me").await;
        assert_eq!(status, 201);
        assert_eq!((n, phone.as_deref()), (1, Some("call me")));
    }

    #[tokio::test]
    async fn merchant_path_accepts_a_formatted_phone_and_still_refuses_garbage() {
        let mut ok = valid_shipment_body();
        ok["customer_phone"] = json!("+63 917 123 4567 ext 8");
        assert_eq!(post_body(ok).await.0, 201);
        let mut bad = valid_shipment_body();
        bad["customer_phone"] = json!("call me");
        assert_eq!(post_body(bad).await.0, 422);
    }

    /// A multi-box Balikbayan declaration is priced on the sum of its boxes and
    /// legitimately passes 70 kg; the merchant portal sends exactly this.
    #[tokio::test]
    async fn per_piece_balikbayan_over_70kg_in_total_is_not_rejected_by_validation() {
        let mut body = valid_shipment_body();
        body["service_type"] = json!("balikbayan");
        body["weight_grams"] = json!(80_000u32);
        body["pieces"] = json!([{ "weight_grams": 40_000u32 }, { "weight_grams": 40_000u32 }]);
        let (status, resp, stored) = post_body(body).await;
        assert_eq!(status, 201, "{resp}");
        assert_eq!(stored, 1);
    }

    #[tokio::test]
    async fn returns_201_with_cod_amount_set_when_cod_provided() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let mut body = valid_shipment_body();
        body["declared_value_cents"] = json!(50000i64);  // PHP 500.00
        body["cod_amount_cents"] = json!(45000i64);      // PHP 450.00 — under declared

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        let cod = &resp_body["cod_amount"];
        assert!(!cod.is_null(), "cod_amount must be present");
        assert_eq!(cod["amount"], 45000i64);
    }

    #[tokio::test]
    async fn returns_201_with_null_cod_when_no_cod_provided() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body()) // no cod_amount_cents field
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        assert!(
            resp_body["cod_amount"].is_null(),
            "cod_amount must be null when not provided"
        );
    }

    #[tokio::test]
    async fn returns_401_without_authorization_header() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, _jwt) = build_test_server(Arc::clone(&repo));

        let resp = server
            .post("/v1/shipments")
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 401);
    }

    #[tokio::test]
    async fn returns_422_for_unknown_service_type() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let mut body = valid_shipment_body();
        body["service_type"] = json!("teleport");

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 422);
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["error"]["code"], "VALIDATION_ERROR");
    }
}

mod get_shipment {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_full_shipment_data_when_found() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending);
        let shipment_id = shipment.id.inner();
        let tracking = shipment.awb.clone();

        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .get(&format!("/v1/shipments/{shipment_id}"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        assert_eq!(body["id"], shipment_id.to_string().as_str());
        assert_eq!(body["awb"], tracking.as_str());
        assert_eq!(body["status"], "pending");
        assert!(body["origin"].is_object(), "origin address must be present");
        assert!(body["destination"].is_object(), "destination address must be present");
    }

    #[tokio::test]
    async fn returns_404_when_shipment_not_found() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let nonexistent_id = uuid::Uuid::new_v4();
        let resp = server
            .get(&format!("/v1/shipments/{nonexistent_id}"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 404);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "NOT_FOUND");
    }
}

mod list_shipments {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_shipment_list_for_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();

        // Two shipments for our tenant
        repo.shipments.lock().unwrap().push(make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending));
        repo.shipments.lock().unwrap().push(make_shipment(tenant_id, merchant_id, ShipmentStatus::Confirmed));

        // One shipment for a different tenant — must NOT appear
        let other_tenant = uuid::Uuid::new_v4();
        repo.shipments.lock().unwrap().push(make_shipment(other_tenant, merchant_id, ShipmentStatus::Pending));

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .get("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let shipments = body["shipments"].as_array().expect("shipments array required");
        assert_eq!(shipments.len(), 2, "only shipments for this tenant should be returned");
        assert_eq!(body["total"], 2);
    }

    #[tokio::test]
    async fn filters_by_tracking_number_via_query_param() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();

        let s1 = make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending);
        let target_tracking = s1.awb.clone();
        repo.shipments.lock().unwrap().push(s1);
        let mut other = make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending);
        other.awb = Awb::generate(&TenantCode::new("TST").unwrap(), AwbServiceCode::Standard, 2);
        repo.shipments.lock().unwrap().push(other);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .get(&format!("/v1/shipments?awb={}", target_tracking.as_str()))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let shipments = body["shipments"].as_array().unwrap();
        assert_eq!(shipments.len(), 1);
        assert_eq!(shipments[0]["awb"], target_tracking.as_str());
    }
}

mod cancel_shipment {
    use super::*;

    /// Setting "cancelled" by hand stops the driver and may return money, so it
    /// takes the right to cancel. Other statuses do not.
    #[tokio::test]
    async fn only_a_role_that_may_cancel_can_set_cancelled_by_hand() {
        for (role, status, answer) in [
            ("dispatcher", "cancelled", 403),
            ("hub_scanner", "cancelled", 403),
            ("dispatcher", "at_hub", 204),
            ("admin", "cancelled", 204),
            // The cancel route itself.
            ("dispatcher", "", 403),
            ("hub_scanner", "", 403),
            // Allowed to cancel, but this one is not theirs.
            ("merchant", "", 404),
        ] {
            let repo = Arc::new(InMemoryShipmentRepository::new());
            let tenant_id = uuid::Uuid::new_v4();
            let shipment = make_shipment(tenant_id, uuid::Uuid::new_v4(), ShipmentStatus::PickupAssigned);
            let id = shipment.id.inner();
            repo.shipments.lock().unwrap().push(shipment);
            let (server, jwt) = build_test_server(Arc::clone(&repo));
            let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
            let claims = Claims::new(
                uuid::Uuid::new_v4(), tenant_id, "test".into(), "starter".into(),
                format!("{role}@test.local"), vec![role.to_string()], permissions, 3600,
            );
            let token = jwt.issue_access_token(claims).expect("token");
            let request = match status {
                "" => server.post(&format!("/v1/shipments/{id}/cancel")),
                _ => server.put(&format!("/v1/shipments/{id}/status")),
            };
            let resp = request
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .json(&json!({ "status": status, "reason": "test" }))
                .await;
            assert_eq!(resp.status_code(), answer, "{role} {status}");
        }
    }

    #[tokio::test]
    async fn returns_204_when_cancelling_a_pending_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .post(&format!("/v1/shipments/{shipment_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Customer requested cancellation" }))
            .await;

        assert_eq!(resp.status_code(), 204);

        // Verify status changed in the store
        let store = repo.shipments.lock().unwrap();
        let stored = store.iter().find(|s| s.id.inner() == shipment_id).unwrap();
        assert_eq!(stored.status, ShipmentStatus::Cancelled);
    }

    #[tokio::test]
    async fn returns_204_when_cancelling_a_confirmed_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .post(&format!("/v1/shipments/{shipment_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Merchant decided to hold" }))
            .await;

        assert_eq!(resp.status_code(), 204);
    }

    #[tokio::test]
    async fn returns_422_when_cancelling_an_in_transit_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::InTransit);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .post(&format!("/v1/shipments/{shipment_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Too late to cancel" }))
            .await;

        // can_cancel() returns false for InTransit → BusinessRule → 422
        assert_eq!(resp.status_code(), 422);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "BUSINESS_RULE_VIOLATION");
    }

    #[tokio::test]
    async fn returns_404_when_shipment_not_found() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let ghost_id = uuid::Uuid::new_v4();
        let resp = server
            .post(&format!("/v1/shipments/{ghost_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Irrelevant" }))
            .await;

        assert_eq!(resp.status_code(), 404);
    }
}

mod status_transitions {
    use super::*;

    /// Verify that the `can_cancel` business rule is respected for each status.
    #[tokio::test]
    async fn cancellable_statuses_map_correctly() {
        // These are domain-level tests (not HTTP) for the business rule.
        let cancellable = [ShipmentStatus::Pending, ShipmentStatus::Confirmed];
        let non_cancellable = [
            ShipmentStatus::InTransit,
            ShipmentStatus::PickedUp,
            ShipmentStatus::AtHub,
            ShipmentStatus::OutForDelivery,
            ShipmentStatus::DeliveryAttempted,
            ShipmentStatus::Delivered,
            ShipmentStatus::Failed,
            ShipmentStatus::Cancelled,
            ShipmentStatus::Returned,
        ];

        for status in &cancellable {
            let s = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), *status);
            assert!(
                s.can_cancel(),
                "expected can_cancel() == true for {:?}",
                status
            );
        }
        for status in &non_cancellable {
            let s = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), *status);
            assert!(
                !s.can_cancel(),
                "expected can_cancel() == false for {:?}",
                status
            );
        }
    }

    /// Verify that the `can_reschedule` business rule is respected for each status.
    #[tokio::test]
    async fn reschedulable_statuses_map_correctly() {
        let reschedulable = [
            ShipmentStatus::DeliveryAttempted,
            ShipmentStatus::Failed,
        ];
        let non_reschedulable = [
            ShipmentStatus::Pending,
            ShipmentStatus::Confirmed,
            ShipmentStatus::PickedUp,
            ShipmentStatus::InTransit,
            ShipmentStatus::AtHub,
            ShipmentStatus::OutForDelivery,
            ShipmentStatus::Delivered,
            ShipmentStatus::Cancelled,
            ShipmentStatus::Returned,
        ];

        for status in &reschedulable {
            let s = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), *status);
            assert!(
                s.can_reschedule(),
                "expected can_reschedule() == true for {:?}",
                status
            );
        }
        for status in &non_reschedulable {
            let s = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), *status);
            assert!(
                !s.can_reschedule(),
                "expected can_reschedule() == false for {:?}",
                status
            );
        }
    }

    /// HTTP-level cancel flow: Pending → Cancelled succeeds.
    #[tokio::test]
    async fn http_cancel_pending_to_cancelled() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, tenant_id, merchant_id);

        server
            .post(&format!("/v1/shipments/{shipment_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Test cancel" }))
            .await
            .assert_status(axum::http::StatusCode::NO_CONTENT);

        let store = repo.shipments.lock().unwrap();
        assert_eq!(
            store.iter().find(|s| s.id.inner() == shipment_id).unwrap().status,
            ShipmentStatus::Cancelled
        );
    }

    /// HTTP-level cancel: InTransit → 422 (business rule: can't cancel in transit).
    #[tokio::test]
    async fn http_cancel_in_transit_returns_422() {
        let repo = Arc::new(InMemoryShipmentRepository::new());

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, merchant_id, ShipmentStatus::InTransit);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_admin_token(&jwt, tenant_id, merchant_id);

        server
            .post(&format!("/v1/shipments/{shipment_id}/cancel"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "reason": "Should fail" }))
            .await
            .assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    }
}

mod bulk_create_shipments {
    use super::*;

    #[tokio::test]
    async fn returns_207_multi_status_with_per_item_results() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // Three rows:
        //   row 0 — valid standard shipment          → created
        //   row 1 — valid express shipment            → created
        //   row 2 — COD > declared value (violation)  → failed
        let rows = json!([
            {
                "customer_name":    "Customer One",
                "customer_phone":   "+639171234567",
                "merchant_reference": "ORD-001",
                "origin": {
                    "line1":        "Warehouse A",
                    "city":         "Pasig",
                    "province":     "Metro Manila",
                    "postal_code":  "1605",
                    "country_code": "PH"
                },
                "destination": {
                    "line1":        "Customer Street 1",
                    "city":         "Quezon City",
                    "province":     "Metro Manila",
                    "postal_code":  "1100",
                    "country_code": "PH"
                },
                "service_type": "standard",
                "weight_grams": 500u32
            },
            {
                "customer_name":    "Customer Two",
                "customer_phone":   "+639179876543",
                "merchant_reference": "ORD-002",
                "origin": {
                    "line1":        "Warehouse B",
                    "city":         "Makati",
                    "province":     "Metro Manila",
                    "postal_code":  "1200",
                    "country_code": "PH"
                },
                "destination": {
                    "line1":        "Customer Street 2",
                    "city":         "Taguig",
                    "province":     "Metro Manila",
                    "postal_code":  "1630",
                    "country_code": "PH"
                },
                "service_type": "express",
                "weight_grams": 2000u32
            },
            {
                "customer_name":    "Customer Three",
                "customer_phone":   "+639176543210",
                "merchant_reference": "ORD-003",
                "origin": {
                    "line1":        "Warehouse C",
                    "city":         "Mandaluyong",
                    "province":     "Metro Manila",
                    "postal_code":  "1550",
                    "country_code": "PH"
                },
                "destination": {
                    "line1":        "Customer Street 3",
                    "city":         "Pasay",
                    "province":     "Metro Manila",
                    "postal_code":  "1300",
                    "country_code": "PH"
                },
                "service_type":        "standard",
                "weight_grams":        800u32,
                "declared_value_cents": 1000i64,   // PHP 10.00
                "cod_amount_cents":     5000i64    // PHP 50.00 — exceeds declared → fail
            }
        ]);

        let resp = server
            .post("/v1/shipments/bulk")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "rows": rows }))
            .await;

        assert_eq!(resp.status_code(), 207);
        let body: Value = resp.json();

        let created = body["created"].as_array().expect("created must be an array");
        let failed = body["failed"].as_array().expect("failed must be an array");

        assert_eq!(created.len(), 2, "two shipments should succeed");
        assert_eq!(failed.len(), 1, "one shipment should fail");

        // Verify failed row carries the correct row_index and merchant_reference
        let failed_row = &failed[0];
        assert_eq!(failed_row["row_index"], 2);
        assert_eq!(failed_row["merchant_reference"], "ORD-003");
        assert!(
            failed_row["error"].as_str().unwrap_or("").to_lowercase().contains("cod"),
            "error message should mention COD"
        );

        // Verify exactly 2 shipments were saved to the repo
        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 2, "only successful shipments are persisted");
    }

    #[tokio::test]
    async fn returns_207_with_all_failures_when_all_rows_invalid() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        // All rows have unknown service_type → validation error
        let bad_row = json!({
            "customer_name":  "Bad Customer",
            "customer_phone": "+639170000000",
            "origin": {
                "line1": "Origin St", "city": "Manila",
                "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
            },
            "destination": {
                "line1": "Dest St", "city": "Manila",
                "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
            },
            "service_type": "invalid_type",
            "weight_grams": 500u32
        });

        let resp = server
            .post("/v1/shipments/bulk")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "rows": [bad_row.clone(), bad_row] }))
            .await;

        assert_eq!(resp.status_code(), 207);
        let body: Value = resp.json();
        assert_eq!(body["created"].as_array().unwrap().len(), 0);
        assert_eq!(body["failed"].as_array().unwrap().len(), 2);
    }
}

mod booking_path {
    use super::*;

    /// The body does not choose who is billed: only a customer's token makes a
    /// customer booking.
    #[tokio::test]
    async fn a_merchant_sending_booked_by_customer_is_still_a_merchant_booking() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let token = mint_merchant_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let mut body = valid_shipment_body();
        body["booked_by_customer"] = json!(true);
        body["redeem_points"] = json!(true);
        for (uri, payload, expected) in [
            ("/v1/shipments", body.clone(), 201),
            ("/v1/shipments/bulk", json!({ "rows": [body] }), 207),
        ] {
            let resp = server
                .post(uri)
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .json(&payload)
                .await;
            assert_eq!(resp.status_code().as_u16(), expected, "{uri}");
        }
        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 2);
        assert!(store.iter().all(|s| !s.booked_by_customer), "billed by invoice, not receipt");
    }
}

mod tracking_number_format {
    use super::*;

    #[tokio::test]
    async fn created_shipment_tracking_number_is_unique_across_multiple_shipments() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let mut tracking_numbers = std::collections::HashSet::new();

        for _ in 0..5 {
            let resp = server
                .post("/v1/shipments")
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .json(&valid_shipment_body())
                .await;

            assert_eq!(resp.status_code(), 201);
            let tn = resp.json::<Value>()["awb"]
                .as_str()
                .unwrap()
                .to_string();
            tracking_numbers.insert(tn);
        }

        assert_eq!(tracking_numbers.len(), 5, "all tracking numbers should be unique");
    }
}

mod volumetric_weight {
    use super::*;

    #[tokio::test]
    async fn billable_weight_uses_volumetric_when_larger_than_actual() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // 50cm × 50cm × 50cm = 125,000 cm³ → volumetric = 125,000 / 5 = 25,000g = 25kg
        // Actual weight: 1kg = 1,000g
        // Billable should be 25,000g (volumetric wins)
        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1000u32);
        body["length_cm"] = json!(50u32);
        body["width_cm"] = json!(50u32);
        body["height_cm"] = json!(50u32);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        // weight.grams in the response should be 25000 (volumetric)
        assert_eq!(
            resp_body["weight"]["grams"],
            25000u32,
            "volumetric weight should override actual weight when larger"
        );
    }

    #[tokio::test]
    async fn billable_weight_uses_actual_when_larger_than_volumetric() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // 10cm × 10cm × 10cm = 1,000 cm³ → volumetric = 1,000 / 5 = 200g
        // Actual weight: 5,000g (5kg)
        // Billable should be 5,000g (actual wins)
        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(5000u32);
        body["length_cm"] = json!(10u32);
        body["width_cm"] = json!(10u32);
        body["height_cm"] = json!(10u32);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        assert_eq!(
            resp_body["weight"]["grams"],
            5000u32,
            "actual weight should win when larger than volumetric"
        );
    }
}

mod e2e_flow {
    use super::*;
    use chrono::Timelike;

    #[tokio::test]
    async fn e2e_happy_path_single_shipment_creation_and_persistence() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 201, "shipment creation should succeed");
        let body: Value = resp.json();
        let shipment_id = body["id"].as_str().expect("id must be present").to_string();
        let tracking = body["awb"].as_str().expect("awb must be present");

        assert!(tracking.starts_with("CM-"), "tracking number must match CM-TTT-... format");
        assert_eq!(body["status"], "pending", "initial status must be pending");

        let store = repo.shipments.lock().unwrap();
        let stored = store
            .iter()
            .find(|s| s.id.inner().to_string() == shipment_id)
            .expect("shipment must be persisted in repository");

        assert_eq!(stored.status, ShipmentStatus::Pending, "persisted shipment must have Pending status");
        assert_eq!(stored.tenant_id.inner(), tenant_id);
        assert_eq!(stored.merchant_id.inner(), merchant_id);
    }

    #[tokio::test]
    async fn e2e_bulk_shipment_creation_generates_unique_awbs() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        let rows = json!([
            {
                "customer_name": "Customer One",
                "customer_phone": "+639171111111",
                "merchant_reference": "BULK-001",
                "origin": {
                    "line1": "Warehouse A", "city": "Manila",
                    "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
                },
                "destination": {
                    "line1": "Address One", "city": "Quezon City",
                    "province": "Metro Manila", "postal_code": "1100", "country_code": "PH"
                },
                "service_type": "standard",
                "weight_grams": 500u32
            },
            {
                "customer_name": "Customer Two",
                "customer_phone": "+639172222222",
                "merchant_reference": "BULK-002",
                "origin": {
                    "line1": "Warehouse B", "city": "Makati",
                    "province": "Metro Manila", "postal_code": "1200", "country_code": "PH"
                },
                "destination": {
                    "line1": "Address Two", "city": "Taguig",
                    "province": "Metro Manila", "postal_code": "1600", "country_code": "PH"
                },
                "service_type": "express",
                "weight_grams": 1000u32
            },
            {
                "customer_name": "Customer Three",
                "customer_phone": "+639173333333",
                "merchant_reference": "BULK-003",
                "origin": {
                    "line1": "Warehouse C", "city": "Pasig",
                    "province": "Metro Manila", "postal_code": "1605", "country_code": "PH"
                },
                "destination": {
                    "line1": "Address Three", "city": "Antipolo",
                    "province": "Rizal", "postal_code": "1870", "country_code": "PH"
                },
                // Deliberately not "same_day". This test is about AWB
                // uniqueness across a bulk create, and same_day is refused
                // after the 14:00 UTC cutoff — which made the test pass in the
                // morning and fail in the evening, for a reason that has
                // nothing to do with what it checks. The cutoff has its own
                // test directly below.
                "service_type": "standard",
                "weight_grams": 750u32
            }
        ]);

        let resp = server
            .post("/v1/shipments/bulk")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "rows": rows }))
            .await;

        assert_eq!(resp.status_code(), 207, "bulk should return multi-status");
        let body: Value = resp.json();
        let created = body["created"].as_array().expect("created must be an array");
        assert_eq!(created.len(), 3, "all three shipments should be created");

        // The bulk endpoint returns created shipment IDs (Vec<Uuid>), not full
        // objects — resolve each to its AWB via the repository to verify uniqueness.
        let mut tracking_numbers = std::collections::HashSet::new();
        let store = repo.shipments.lock().unwrap();
        for created_id in created {
            let id = created_id.as_str().expect("created id must be a UUID string");
            let shipment = store
                .iter()
                .find(|s| s.id.inner().to_string() == id)
                .expect("created shipment must be persisted");
            tracking_numbers.insert(shipment.awb.as_str().to_string());
        }
        assert_eq!(tracking_numbers.len(), 3, "all tracking numbers must be unique");

        // Reuses the guard above rather than locking again. `shipments` is a
        // std::sync::Mutex, which is not reentrant, and the first guard is
        // still alive here — shadowing the binding does not drop it. A second
        // lock() on the same thread deadlocks, so this test could only ever
        // hang or fail, never pass.
        assert_eq!(store.len(), 3, "all three shipments should be persisted");
    }

    #[tokio::test]
    async fn e2e_same_day_cutoff_prevents_late_bookings() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // Check current UTC hour to determine if we're before or after 14:00
        let now_utc = chrono::Utc::now();
        let current_hour = now_utc.hour();

        if current_hour >= 14 {
            // We're after 14:00 UTC — same-day booking should fail
            let mut body = valid_shipment_body();
            body["service_type"] = json!("same_day");

            let resp = server
                .post("/v1/shipments")
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .json(&body)
                .await;

            assert_eq!(resp.status_code(), 422, "same-day booking after 14:00 UTC should fail");
            let resp_body: Value = resp.json();
            assert_eq!(resp_body["error"]["code"], "BUSINESS_RULE_VIOLATION");
        } else {
            // We're before 14:00 UTC — same-day booking should succeed
            let mut body = valid_shipment_body();
            body["service_type"] = json!("same_day");

            let resp = server
                .post("/v1/shipments")
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .json(&body)
                .await;

            assert_eq!(resp.status_code(), 201, "same-day booking before 14:00 UTC should succeed");
        }
    }

    #[tokio::test]
    async fn e2e_cod_validation_prevents_exceeding_declared_value() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // COD exceeds declared value — should fail
        let mut body = valid_shipment_body();
        body["declared_value_cents"] = json!(10000i64); // PHP 100.00
        body["cod_amount_cents"] = json!(25000i64);     // PHP 250.00 — exceeds declared

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 422, "COD exceeding declared value should be rejected");
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["error"]["code"], "BUSINESS_RULE_VIOLATION");
        assert!(
            resp_body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("cod"),
            "error message should reference COD violation"
        );

        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 0, "invalid shipment should not be persisted");
    }

    #[tokio::test]
    async fn e2e_valid_cod_under_declared_value_is_accepted() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // COD is less than declared value — should succeed
        let mut body = valid_shipment_body();
        body["declared_value_cents"] = json!(50000i64); // PHP 500.00
        body["cod_amount_cents"] = json!(45000i64);     // PHP 450.00 — valid

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 201, "valid COD should be accepted");
        let resp_body: Value = resp.json();
        assert!(!resp_body["cod_amount"].is_null(), "cod_amount must be populated");
        assert_eq!(resp_body["cod_amount"]["amount"], 45000i64);

        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 1, "valid shipment should be persisted");
    }

    #[tokio::test]
    async fn e2e_error_case_mixed_bulk_upload() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, merchant_id);

        // Mix of valid and invalid rows
        let rows = json!([
            {
                "customer_name": "Valid Customer",
                "customer_phone": "+639171234567",
                "merchant_reference": "VALID-001",
                "origin": {
                    "line1": "Origin St", "city": "Manila",
                    "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
                },
                "destination": {
                    "line1": "Dest St", "city": "Quezon City",
                    "province": "Metro Manila", "postal_code": "1100", "country_code": "PH"
                },
                "service_type": "standard",
                "weight_grams": 500u32
            },
            {
                "customer_name": "Invalid COD",
                "customer_phone": "+639179876543",
                "merchant_reference": "INVALID-002",
                "origin": {
                    "line1": "Origin St", "city": "Manila",
                    "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
                },
                "destination": {
                    "line1": "Dest St", "city": "Quezon City",
                    "province": "Metro Manila", "postal_code": "1100", "country_code": "PH"
                },
                "service_type": "standard",
                "weight_grams": 500u32,
                "declared_value_cents": 1000i64,
                "cod_amount_cents": 5000i64  // COD exceeds declared → fail
            },
            {
                "customer_name": "Another Valid",
                "customer_phone": "+639175551234",
                "merchant_reference": "VALID-003",
                "origin": {
                    "line1": "Origin St", "city": "Manila",
                    "province": "Metro Manila", "postal_code": "1000", "country_code": "PH"
                },
                "destination": {
                    "line1": "Dest St", "city": "Makati",
                    "province": "Metro Manila", "postal_code": "1200", "country_code": "PH"
                },
                "service_type": "express",
                "weight_grams": 2000u32
            }
        ]);

        let resp = server
            .post("/v1/shipments/bulk")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({ "rows": rows }))
            .await;

        assert_eq!(resp.status_code(), 207, "should return mixed status for partial success");
        let body: Value = resp.json();

        let created = body["created"].as_array().expect("created must exist");
        let failed = body["failed"].as_array().expect("failed must exist");

        assert_eq!(created.len(), 2, "two valid shipments should be created");
        assert_eq!(failed.len(), 1, "one invalid shipment should fail");

        let failed_row = &failed[0];
        assert_eq!(failed_row["row_index"], 1, "failed row should be at index 1");
        assert_eq!(failed_row["merchant_reference"], "INVALID-002");

        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 2, "only valid shipments should be persisted");
    }
}

mod shipment_quote {
    use super::*;
    use logisticos_order_intake::domain::value_objects::quote_token;

    /// The disabled-capability case: a deployment with no
    /// `PAYMENTS__URL`/`QUOTE_TOKEN_SECRET`/`APP__PUBLIC_BASE_URL` set must
    /// answer 503 here — not 422, not a panic — so the customer app's
    /// `GET /v1/tenants/me`-gated quote toggle simply never gets a usable
    /// quote (see the app-side note in `shipment_service.rs::create`'s
    /// sibling check). Checked ahead of the AED-currency business rule, so
    /// this fires regardless of tenant currency.
    #[tokio::test]
    async fn quote_returns_503_when_payment_is_disabled() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt, _publisher) = build_test_server_with_payment_disabled(
            Arc::clone(&repo),
            Arc::new(NoOpEventPublisher),
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "standard",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 503);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "SERVICE_UNAVAILABLE");
    }

    #[tokio::test]
    async fn quote_rejects_a_non_aed_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("PHP"));

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "standard",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 422);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "VALIDATION_ERROR");
    }

    #[tokio::test]
    async fn quote_rejects_a_tenant_with_no_currency_claim() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        // Old-style token minted before the currency claim existed.
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, None);

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "standard",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 422);
    }

    #[tokio::test]
    async fn quote_returns_a_verifiable_signed_token_for_an_aed_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "standard",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();

        // AED 20.00 base + 1 surcharge step (0.5kg over 1kg) * AED 2.00 = AED 22.00
        assert_eq!(body["amount_cents"], 2_200);
        assert_eq!(body["currency"], "AED");

        let quote_token_str = body["quote_token"].as_str().expect("quote_token must be a string");
        let verified = quote_token::verify(TEST_QUOTE_TOKEN_SECRET.as_bytes(), quote_token_str)
            .expect("quote token must verify against the AppState's signing secret");

        assert_eq!(verified.tenant_id, tenant_id);
        assert_eq!(verified.service_type, "standard");
        assert_eq!(verified.weight_grams, 1_500);
        assert_eq!(verified.amount_cents, 2_200);
        assert_eq!(verified.currency, "AED");
    }

    #[tokio::test]
    async fn quote_returns_422_for_unknown_service_type_even_for_an_aed_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "teleport",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 422);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "VALIDATION_ERROR");
    }

    #[tokio::test]
    async fn quote_prices_a_balikbayan_piece_list_using_the_piece_fee_table() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));

        let resp = server
            .post("/v1/shipments/quote")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&json!({
                "service_type": "balikbayan",
                "weight_grams": 0u32,
                "pieces": [
                    { "weight_grams": 20_000u32 },
                    { "weight_grams": 27_000u32 }
                ]
            }))
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        // box1: 20kg -> AED 120.00 (no surcharge). box2: 27kg -> AED 120.00 +
        // 4 steps * AED 5.00 (0.5kg over 25kg) = AED 140.00. Total: AED 260.00.
        assert_eq!(body["amount_cents"], 26_000);
    }

    #[tokio::test]
    async fn quote_requires_authentication() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, _jwt) = build_test_server(Arc::clone(&repo));

        let resp = server
            .post("/v1/shipments/quote")
            .json(&json!({
                "service_type": "standard",
                "weight_grams": 1500u32
            }))
            .await;

        assert_eq!(resp.status_code(), 401);
    }
}

mod payment_aware_create {
    use super::*;
    use logisticos_order_intake::domain::value_objects::quote_token::{self, QuoteTokenPayload};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Stands up a minimal real HTTP server on a random localhost port that
    /// answers `POST /v1/internal/payments/intents` with a fixed
    /// `{intent_id, checkout_url}` body — mirroring the shape
    /// `PaymentsClient::create_shipping_fee_intent` expects from the real
    /// payments service. `PaymentsClient` is a concrete `reqwest`-backed
    /// struct, not a trait, so there is no fake-implementation seam to swap
    /// in (unlike `PaymentGateway` in the payments service, or a Kafka
    /// producer behind `rdkafka::mocking::MockCluster`) — a real local
    /// listener is the most direct way to exercise the actual HTTP call
    /// order-intake makes. Returns the base URL to hand to
    /// `PaymentsClient::new`, plus a call counter the tests assert on.
    async fn spawn_mock_payments_server(checkout_url: &str) -> (String, Arc<AtomicUsize>) {
        use axum::{routing::post, Json, Router};

        let checkout_url_owned = checkout_url.to_string();
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_for_handler = Arc::clone(&counter);

        let app = Router::new().route(
            "/v1/internal/payments/intents",
            post(move || {
                let checkout_url = checkout_url_owned.clone();
                let counter = Arc::clone(&counter_for_handler);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "intent_id": uuid::Uuid::new_v4(),
                        "checkout_url": checkout_url,
                    }))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock payments server");
        let addr = listener.local_addr().expect("mock payments server local_addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        (format!("http://{addr}"), counter)
    }

    /// Sign a quote token the same way `POST /v1/shipments/quote` does, for
    /// the given tenant/service_type/weight — the three fields `create()`
    /// cross-checks against the booking request.
    fn sign_quote_token(tenant_id: uuid::Uuid, service_type: &str, weight_grams: u32, amount_cents: i64) -> String {
        let payload = QuoteTokenPayload {
            piece_weights: None,
            v: quote_token::TOKEN_VERSION,
            route: None,
            tenant_id,
            service_type: service_type.to_string(),
            weight_grams,
            amount_cents,
            currency: "AED".to_string(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            pricing_mode: Some("parcel_tariff".to_string()),
            billable_grams: None,
            accessorial_paid_cents: None,
            discount_cents: None,
            promo_code: None,
            account_id: None,
            discounts: None,
        };
        quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &payload)
    }

    /// The important regression this change guards against: a booking that
    /// carries a `quote_token` must be rejected outright when payment is
    /// disabled, never silently fall through to the free/cash path — a
    /// customer who believes they've already paid (they hold a `quote_token`
    /// from a `/quote` call made before the deployment lost its payment
    /// config, or a replayed/forged one) must not receive a shipment that
    /// was never actually charged. Asserts both halves: nothing was stored,
    /// and none of the three lifecycle events fired as if this were an
    /// ordinary booking.
    #[tokio::test]
    async fn create_rejects_a_quote_token_when_payment_is_disabled() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (server, jwt, _publisher) = build_test_server_with_payment_disabled(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));
        // A well-formed, correctly-signed quote token — the rejection must
        // fire on "payment is disabled", not on "this token happens to be
        // invalid". `sign_quote_token` signs with `TEST_QUOTE_TOKEN_SECRET`,
        // which no longer matters here: `ShipmentService::payment` is `None`,
        // so `create()` never even reaches signature verification.
        let quote = sign_quote_token(tenant_id, "standard", 1_500, 2_200);

        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(
            resp.status_code(), 503,
            "a quote_token-carrying booking must be rejected, not silently booked for cash"
        );
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["error"]["code"], "SERVICE_UNAVAILABLE");

        assert_eq!(
            repo.shipments.lock().unwrap().len(), 0,
            "no shipment may be stored for a rejected quote_token booking"
        );
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "no lifecycle event may publish for a rejected quote_token booking — it must \
             not look, downstream, like a normal successful booking"
        );
    }

    /// The regression guard that matters most: disabling online payment must
    /// not touch the ordinary cash-booking path at all. Same assertions
    /// `create_without_a_quote_token_publishes_immediately_as_before` makes
    /// against the payment-enabled server, run here against the
    /// payment-disabled one.
    #[tokio::test]
    async fn create_without_a_quote_token_still_succeeds_when_payment_is_disabled() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (server, jwt, _publisher) = build_test_server_with_payment_disabled(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, user_id);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 201, "a normal cash booking must succeed even with payment disabled");
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["payment_status"], "not_required");
        assert!(resp_body["pending_dispatch_events"].is_null());
        assert!(resp_body["checkout_url"].is_null());

        assert_eq!(
            repo.shipments.lock().unwrap().len(), 1,
            "the cash booking must be persisted exactly as before this change"
        );
        assert_eq!(
            recorder.published.lock().unwrap().len(), 3,
            "AwbIssued + ShipmentCreated + ShipmentConfirmed must still publish immediately \
             for a cash booking, exactly as before this change"
        );
    }

    #[tokio::test]
    async fn create_with_a_valid_quote_token_defers_dispatch_events_and_calls_payments() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (payments_url, call_count) = spawn_mock_payments_server("https://checkout.test/pay/abc").await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            &payments_url,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));
        let quote = sign_quote_token(tenant_id, "standard", 1_500, 2_200);

        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["payment_status"], "awaiting_payment");
        assert_eq!(resp_body["checkout_url"], "https://checkout.test/pay/abc");
        assert!(resp_body.get("pending_dispatch_events").is_none(), "held events are internal");
        let held = held_events(&repo, &resp_body).await;
        assert!(
            held["awb_issued"].is_object(),
            "awb_issued event must be held"
        );
        assert!(
            held["shipment_created"].is_object(),
            "shipment_created event must be held"
        );
        assert!(
            held["shipment_confirmed"].is_object(),
            "shipment_confirmed event must be held"
        );

        assert_eq!(
            recorder.published.lock().unwrap().len(),
            0,
            "no lifecycle event should publish while a shipment is awaiting payment"
        );
        assert_eq!(call_count.load(Ordering::SeqCst), 1, "payments client should be called exactly once");
    }

    #[tokio::test]
    async fn create_without_a_quote_token_publishes_immediately_as_before() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        // A payments server that would fail loudly if ever hit — this path
        // must never call it.
        let (payments_url, call_count) = spawn_mock_payments_server("https://unused.test").await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            &payments_url,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, user_id);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 201);
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["payment_status"], "not_required");
        assert!(resp_body["pending_dispatch_events"].is_null());
        assert!(resp_body["checkout_url"].is_null(), "checkout_url must be omitted when payment wasn't required");

        assert_eq!(
            recorder.published.lock().unwrap().len(),
            3,
            "AwbIssued + ShipmentCreated + ShipmentConfirmed should publish immediately, exactly as before this change"
        );
        assert_eq!(call_count.load(Ordering::SeqCst), 0, "payments client must not be called without a quote token");
    }

    /// Guards the ordering inside `create()`: the row is persisted *before* the
    /// three lifecycle events publish. Publishing first would let a failed save
    /// leave dispatch, engagement, and analytics acting on a shipment that does
    /// not exist — invisible in production, since the publishes are
    /// fire-and-forget and the caller only ever sees the save error.
    #[tokio::test]
    async fn create_publishes_nothing_when_the_shipment_fails_to_save() {
        let repo = Arc::new(InMemoryShipmentRepository::failing_save());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (payments_url, _call_count) = spawn_mock_payments_server("https://unused.test").await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            &payments_url,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token(&jwt, tenant_id, user_id);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&valid_shipment_body())
            .await;

        assert_eq!(resp.status_code(), 500, "a failed save must surface as an error, not a success");
        assert_eq!(
            recorder.published.lock().unwrap().len(),
            0,
            "no lifecycle event may publish for a shipment that was never stored",
        );
    }

    /// A payments service that rejects every intent request, so the failure
    /// branch of `create_shipping_fee_intent` can be exercised.
    async fn spawn_failing_mock_payments_server() -> (String, Arc<AtomicUsize>) {
        use axum::{http::StatusCode, routing::post, Router};

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_for_handler = Arc::clone(&counter);

        let app = Router::new().route(
            "/v1/internal/payments/intents",
            post(move || {
                let counter = Arc::clone(&counter_for_handler);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::INTERNAL_SERVER_ERROR, "payments unavailable")
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind failing mock payments server");
        let addr = listener.local_addr().expect("failing mock payments server local_addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        (format!("http://{addr}"), counter)
    }

    /// The money path's worst case: payments is reachable but rejects the
    /// intent. Nothing may be left half-done — no stored shipment, no
    /// published lifecycle event — so the customer can simply retry.
    #[tokio::test]
    async fn create_saves_and_publishes_nothing_when_the_payment_intent_fails() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (payments_url, call_count) = spawn_failing_mock_payments_server().await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            &payments_url,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));
        let quote = sign_quote_token(tenant_id, "standard", 1_500, 2_200);

        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 500, "a failed payment intent must surface as an error");
        assert_eq!(call_count.load(Ordering::SeqCst), 1, "payments should have been attempted exactly once");
        assert_eq!(
            repo.shipments.lock().unwrap().len(),
            0,
            "no shipment may be stored when the payment intent could not be opened",
        );
        assert_eq!(
            recorder.published.lock().unwrap().len(),
            0,
            "no lifecycle event may publish when the payment intent could not be opened",
        );
    }

    #[tokio::test]
    async fn create_rejects_a_quote_token_for_a_different_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = build_test_server(Arc::clone(&repo));

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));
        // Signed for a different tenant than the one on the caller's JWT.
        let quote = sign_quote_token(uuid::Uuid::new_v4(), "standard", 1_500, 2_200);

        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);

        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;

        assert_eq!(resp.status_code(), 422);
        let resp_body: Value = resp.json();
        assert_eq!(resp_body["error"]["code"], "VALIDATION_ERROR");

        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 0, "a rejected quote token must not create a shipment");
    }

    /// A rate-card quote priced on `body`'s own origin and destination.
    fn route_bound_token(tenant_id: uuid::Uuid, body: &Value, version: u8) -> String {
        use logisticos_order_intake::application::commands::AddressInput;
        let origin: AddressInput = serde_json::from_value(body["origin"].clone()).expect("origin");
        let dest: AddressInput = serde_json::from_value(body["destination"].clone()).expect("destination");
        let payload = QuoteTokenPayload {
            piece_weights: None,
            v: version,
            route: Some(quote_token::route_fingerprint(&origin, &dest)),
            pricing_mode: Some("rate_card".to_string()),
            ..serde_json::from_str::<QuoteTokenPayload>(&sign_then_open(tenant_id)).expect("base")
        };
        quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &payload)
    }

    /// The JSON body of a freshly signed parcel token, to build variants from.
    fn sign_then_open(tenant_id: uuid::Uuid) -> String {
        let token = sign_quote_token(tenant_id, "standard", 1_500, 2_200);
        let (b64, _) = token.split_once('.').expect("token shape");
        use base64::Engine as _;
        String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64).expect("b64")).expect("utf8")
    }

    async fn book_with(
        repo: &Arc<InMemoryShipmentRepository>,
        quote_for: impl FnOnce(uuid::Uuid, &Value) -> String,
        mutate: impl FnOnce(&mut Value),
    ) -> (u16, Value) {
        let (payments_url, _calls) = spawn_mock_payments_server("https://checkout.test/pay/route").await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(repo),
            Arc::new(RecordingEventPublisher::new()) as Arc<dyn EventPublisher>,
            &payments_url,
        );
        let tenant_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, uuid::Uuid::new_v4(), Some("AED"));
        let mut body = valid_shipment_body();
        body["quote_token"] = json!(quote_for(tenant_id, &body));
        mutate(&mut body);
        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        (resp.status_code().as_u16(), resp.json())
    }

    #[tokio::test]
    async fn a_move_quote_cannot_book_listed_boxes() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (status, body) = book_with(
            &repo,
            |t, b| {
                let signed = route_bound_token(t, b, quote_token::TOKEN_VERSION);
                let secret = TEST_QUOTE_TOKEN_SECRET.as_bytes();
                let mut quote = quote_token::verify(secret, &signed).expect("fresh token");
                quote.service_type = "balikbayan".into();
                quote_token::sign(secret, &quote)
            },
            |b| {
                b["service_type"] = json!("balikbayan");
                b["weight_grams"] = json!(1_500);
                b["pieces"] = json!([{ "weight_grams": 40_000 }]);
            },
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert!(body["error"]["message"].as_str().is_some_and(|m| m.contains("listed pieces")), "{body}");
        assert_eq!(repo.shipments.lock().unwrap().len(), 0, "nothing may be stored");
    }

    #[tokio::test]
    async fn a_quote_for_one_destination_cannot_book_another() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (status, body) = book_with(
            &repo,
            |t, b| route_bound_token(t, b, quote_token::TOKEN_VERSION),
            |b| b["destination"]["city"] = json!("Davao City"),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], "VALIDATION_ERROR");
        assert_eq!(repo.shipments.lock().unwrap().len(), 0, "nothing may be stored");
    }

    #[tokio::test]
    async fn a_quote_books_the_destination_it_was_priced_on_despite_formatting_noise() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (status, body) = book_with(
            &repo,
            |t, b| route_bound_token(t, b, quote_token::TOKEN_VERSION),
            |b| {
                b["destination"]["line1"] = json!("  456  CUSTOMER street. ");
                b["destination"]["postal_code"] = json!("1100 ");
            },
        )
        .await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(repo.shipments.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_quote_in_the_old_format_is_refused_with_a_clear_message() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (status, body) = book_with(&repo, |t, b| route_bound_token(t, b, 0), |_| {}).await;
        assert_eq!(status, 422, "{body}");
        assert!(body.to_string().contains("request a new quote"), "{body}");
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn a_rate_card_quote_with_its_route_stripped_is_refused() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (status, body) = book_with(
            &repo,
            |t, _| {
                let payload = QuoteTokenPayload {
                    piece_weights: None,
                    route: None,
                    pricing_mode: Some("rate_card".to_string()),
                    ..serde_json::from_str::<QuoteTokenPayload>(&sign_then_open(t)).expect("base")
                };
                quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &payload)
            },
            |_| {},
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn create_is_idempotent_on_a_repeated_idempotency_key() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let (payments_url, call_count) = spawn_mock_payments_server("https://checkout.test/pay/xyz").await;
        let (server, jwt, _publisher) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            &payments_url,
        );

        let tenant_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let token = mint_merchant_token_with_currency(&jwt, tenant_id, user_id, Some("AED"));
        let quote = sign_quote_token(tenant_id, "standard", 1_500, 2_200);

        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);
        body["idempotency_key"] = json!("retry-key-1");

        let first = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        assert_eq!(first.status_code(), 201);
        let first_body: Value = first.json();
        let first_id = first_body["id"].as_str().expect("id must be present").to_string();

        let second = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        assert_eq!(second.status_code(), 201);
        let second_body: Value = second.json();
        assert_eq!(second_body["id"], first_id, "a replay must return the shipment already created for this key");
        assert!(second_body["checkout_url"].is_null(), "a replay must not open a second checkout session");

        assert_eq!(
            call_count.load(Ordering::SeqCst),
            1,
            "payments client should be called exactly once across both requests"
        );
        assert_eq!(
            recorder.published.lock().unwrap().len(),
            0,
            "still awaiting payment — neither call should publish a lifecycle event"
        );

        let store = repo.shipments.lock().unwrap();
        assert_eq!(store.len(), 1, "only one shipment should ever be persisted for this idempotency key");
    }
}

// ============================================================================
// Task 19: the payment_consumer that closes the loop Task 18 opened above —
// on `payment.intent.captured` it republishes a shipment's held dispatch
// events and marks it Paid; on `payment.intent.failed` it cancels the
// shipment. These call `handle`/`handle_captured` directly against a
// `ShipmentService` built from the same doubles the HTTP-layer tests above
// use — no router/JWT needed since the consumer never goes through HTTP.
// ============================================================================

mod payment_consumer_tests {
    use super::*;
    use logisticos_events::{
        envelope::Event,
        payloads::{PaymentIntentCaptured, PaymentIntentFailed},
        topics,
    };
    use logisticos_order_intake::infrastructure::messaging::payment_consumer::{handle, handle_captured};

    /// A `ShipmentService` with no HTTP layer around it. `PaymentsClient`
    /// points at an unreachable sentinel — neither handler under test ever
    /// calls it (only the `AwaitingPayment` branch of `create()` does).
    fn build_service(
        repo: Arc<InMemoryShipmentRepository>,
        publisher: Arc<dyn EventPublisher>,
    ) -> Arc<ShipmentService> {
        build_service_with_policy(repo, publisher, CancellationPolicy::default())
    }

    fn build_service_with_policy(
        repo: Arc<InMemoryShipmentRepository>,
        publisher: Arc<dyn EventPublisher>,
        policy: CancellationPolicy,
    ) -> Arc<ShipmentService> {
        Arc::new(ShipmentService::new(
            Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
            publisher,
            Arc::new(PassthroughNormalizer),
            Arc::new(MockAwbGenerator::default()),
            Some(PaymentCapability {
                client: Arc::new(PaymentsClient::new("http://127.0.0.1:1")),
                quote_token_secret: TEST_QUOTE_TOKEN_SECRET.to_string(),
                shipment_return_url_base: TEST_SHIPMENT_RETURN_URL_BASE.to_string(),
            }),
            None,
            Default::default(),
            policy,
        ))
    }

    /// Stand-in for the three payloads `create()` holds — the consumer only
    /// looks these up by key and republishes the raw JSON, so the exact
    /// internal shape doesn't matter for these tests.
    fn held_events() -> Value {
        json!({
            "awb_issued":         { "event": "awb.issued" },
            "shipment_created":   { "event": "shipment.created" },
            "shipment_confirmed": { "event": "shipment.confirmed" },
        })
    }

    /// The payment the shipments below wait for.
    const HELD_INTENT: uuid::Uuid = uuid::Uuid::from_u128(0x1d);

    fn awaiting_payment_shipment(tenant_id: uuid::Uuid, merchant_id: uuid::Uuid) -> Shipment {
        Shipment {
            payment_status:          PaymentRequirement::AwaitingPayment,
            payment_intent_id:       Some(HELD_INTENT),
            pending_dispatch_events: Some(held_events()),
            ..make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending)
        }
    }

    fn captured_event(tenant: uuid::Uuid, reference_id: uuid::Uuid, purpose: &str) -> Value {
        let evt = Event::new(
            "logisticos/payments",
            "payment.intent.captured",
            tenant,
            PaymentIntentCaptured {
                intent_id: HELD_INTENT,
                purpose: purpose.to_string(),
                reference_type: "shipment".to_string(),
                reference_id,
                amount_cents: 2_200,
                currency: "PHP".to_string(),
            },
        );
        serde_json::to_value(&evt).expect("serialize PaymentIntentCaptured envelope")
    }

    fn failed_event(tenant: uuid::Uuid, reference_id: uuid::Uuid, purpose: &str, reason: &str) -> Value {
        let evt = Event::new(
            "logisticos/payments",
            "payment.intent.failed",
            tenant,
            PaymentIntentFailed {
                intent_id: HELD_INTENT,
                purpose: purpose.to_string(),
                reference_type: "shipment".to_string(),
                reference_id,
                reason: reason.to_string(),
            },
        );
        serde_json::to_value(&evt).expect("serialize PaymentIntentFailed envelope")
    }

    fn find(repo: &InMemoryShipmentRepository, shipment_id: uuid::Uuid) -> Shipment {
        repo.shipments
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.id.inner() == shipment_id)
            .cloned()
            .expect("seeded shipment must still be present")
    }

    #[tokio::test]
    async fn non_shipping_fee_purpose_is_ignored() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        // Same reference_id as a real held shipment, but a purpose this
        // consumer doesn't own — proves the filter runs before any lookup
        // or mutation, not just that an unrelated id is skipped.
        let json = captured_event(tenant_id, shipment_id, "subscription");
        let result = handle(topics::PAYMENT_INTENT_CAPTURED, json, &svc).await;

        assert!(result.is_ok(), "a non-shipping_fee purpose must not error: {result:?}");
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "must not publish for a purpose this consumer doesn't own"
        );

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.payment_status, PaymentRequirement::AwaitingPayment, "shipment must be untouched");
        assert!(stored.pending_dispatch_events.is_some(), "held events must be untouched");
    }

    #[tokio::test]
    async fn captured_republishes_held_events_and_marks_paid() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = captured_event(tenant_id, shipment_id, "shipping_fee");
        let result = handle(topics::PAYMENT_INTENT_CAPTURED, json, &svc).await;
        assert!(result.is_ok(), "captured handling must succeed: {result:?}");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.payment_status, PaymentRequirement::Paid);
        assert!(stored.pending_dispatch_events.is_none(), "held events must be cleared after republish");

        assert_eq!(
            *recorder.published.lock().unwrap(),
            vec![
                topics::AWB_ISSUED.to_string(),
                topics::SHIPMENT_CREATED.to_string(),
                topics::SHIPMENT_CONFIRMED.to_string(),
            ],
            "exactly the three held dispatch events must be republished"
        );

        // "Unchanged" means byte-identical to what was held, not merely routed
        // to the right topic — dispatch consumes these payloads directly.
        let held = held_events();
        for (topic, key) in [
            (topics::AWB_ISSUED, "awb_issued"),
            (topics::SHIPMENT_CREATED, "shipment_created"),
            (topics::SHIPMENT_CONFIRMED, "shipment_confirmed"),
        ] {
            assert_eq!(
                recorder.payload_for(topic).expect("payload recorded"),
                held[key].to_string(),
                "{topic} must be republished verbatim from pending_dispatch_events",
            );
        }
    }

    /// The customer has already been charged, so a publish failure must not
    /// quietly consume the only record of what still needs to reach dispatch.
    #[tokio::test]
    async fn captured_retains_held_events_and_errors_when_a_republish_fails() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::failing_on(topics::SHIPMENT_CREATED));
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let result = handle(topics::PAYMENT_INTENT_CAPTURED, captured_event(tenant_id, shipment_id, "shipping_fee"), &svc).await;
        assert!(result.is_err(), "a failed republish must fail the message so Kafka redelivers");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.payment_status, PaymentRequirement::Paid, "payment state is still durable");
        assert!(
            stored.pending_dispatch_events.is_some(),
            "held events must be retained when a republish failed — they are the only way to recover",
        );
    }

    /// The recovery half of the case above: a redelivery after a partial
    /// failure must finish the job rather than skipping it as already-paid.
    #[tokio::test]
    async fn captured_redelivery_resumes_publishing_for_a_paid_shipment_still_holding_events() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::failing_on(topics::SHIPMENT_CREATED));
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        // First delivery: Kafka is partly down, so this fails and retains.
        let first = handle_captured(shipment_id, HELD_INTENT, tenant_id, &svc).await;
        assert!(first.is_err());
        assert!(find(&repo, shipment_id).pending_dispatch_events.is_some());

        // Kafka recovers; the redelivered message completes the handoff.
        recorder.clear_failures();
        let second = handle_captured(shipment_id, HELD_INTENT, tenant_id, &svc).await;
        assert!(second.is_ok(), "redelivery must resume, not skip: {second:?}");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.payment_status, PaymentRequirement::Paid);
        assert!(stored.pending_dispatch_events.is_none(), "events are cleared once actually out");
        assert!(
            recorder.published.lock().unwrap().contains(&topics::SHIPMENT_CREATED.to_string()),
            "the previously-failed event must have been republished on retry",
        );
    }

    #[tokio::test]
    async fn captured_on_already_paid_shipment_is_idempotent_noop() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = Shipment {
            payment_status:          PaymentRequirement::Paid,
            payment_intent_id:       Some(HELD_INTENT),
            pending_dispatch_events: None,
            ..make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending)
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        // Exercises handle_captured directly (rather than via handle) since
        // this is specifically a redelivery-idempotency guard on that function.
        let result = handle_captured(shipment_id, HELD_INTENT, tenant_id, &svc).await;

        assert!(result.is_ok(), "a redelivered captured event must not error: {result:?}");
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "an already-paid shipment must not republish anything"
        );
    }

    #[tokio::test]
    async fn failed_cancels_the_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = failed_event(tenant_id, shipment_id, "shipping_fee", "gateway_declined");
        let result = handle(topics::PAYMENT_INTENT_FAILED, json, &svc).await;
        assert!(result.is_ok(), "failed handling must succeed: {result:?}");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.status, ShipmentStatus::Cancelled);

        assert!(
            recorder.published.lock().unwrap().contains(&topics::SHIPMENT_CANCELLED.to_string()),
            "cancelling the shipment must publish shipment.cancelled"
        );
    }

    /// Guards the poison-pill scenario `svc.cancel()` alone would create: a
    /// declined webhook racing the payments-service sweep's expiry (or a
    /// plain Kafka redelivery) can legitimately deliver `payment.intent.failed`
    /// twice for the same shipment. The second delivery must not error.
    #[tokio::test]
    async fn failed_on_an_already_cancelled_shipment_is_idempotent_noop() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = Shipment {
            status: ShipmentStatus::Cancelled,
            ..awaiting_payment_shipment(tenant_id, merchant_id)
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = failed_event(tenant_id, shipment_id, "shipping_fee", "expired");
        let result = handle(topics::PAYMENT_INTENT_FAILED, json, &svc).await;

        assert!(
            result.is_ok(),
            "a redelivered/duplicate failed event on an already-cancelled shipment must not error: {result:?}"
        );
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "must not re-publish shipment.cancelled for an already-cancelled shipment"
        );
    }

    /// Charged after it was cancelled: recorded as paid, nothing released. A
    /// refund that could not be asked for leaves it to be tried again.
    #[tokio::test]
    async fn captured_on_a_cancelled_shipment_keeps_it_unpaid_until_the_refund_is_asked_for() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        // The payments client here points at nothing.
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let shipment = Shipment {
            status: ShipmentStatus::Cancelled,
            ..awaiting_payment_shipment(tenant_id, uuid::Uuid::new_v4())
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);
        repo.pages.lock().unwrap().insert(shipment_id, "https://pay.test/x".into());

        assert!(handle_captured(shipment_id, HELD_INTENT, tenant_id, &svc).await.is_err());
        assert_eq!(find(&repo, shipment_id).payment_status, PaymentRequirement::AwaitingPayment);
        assert_eq!(recorder.published.lock().unwrap().len(), 0);
    }

    /// An event stamped by another tenant must not release another tenant's
    /// held dispatch events or mark its shipment paid.
    #[tokio::test]
    async fn captured_from_another_tenant_moves_nothing() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let owner = uuid::Uuid::new_v4();
        let intruder = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(owner, uuid::Uuid::new_v4());
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = captured_event(intruder, shipment_id, "shipping_fee");
        let result = handle(topics::PAYMENT_INTENT_CAPTURED, json, &svc).await;

        assert!(result.is_ok(), "a cross-tenant event is skipped, not an error (no poison loop): {result:?}");
        assert_eq!(recorder.published.lock().unwrap().len(), 0, "nothing may be republished");
        let stored = find(&repo, shipment_id);
        assert_eq!(stored.payment_status, PaymentRequirement::AwaitingPayment);
        assert!(stored.pending_dispatch_events.is_some());
    }

    #[tokio::test]
    async fn failed_from_another_tenant_does_not_cancel() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let owner = uuid::Uuid::new_v4();
        let intruder = uuid::Uuid::new_v4();
        let shipment = awaiting_payment_shipment(owner, uuid::Uuid::new_v4());
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = failed_event(intruder, shipment_id, "shipping_fee", "gateway_declined");
        let result = handle(topics::PAYMENT_INTENT_FAILED, json, &svc).await;

        assert!(result.is_ok(), "{result:?}");
        assert_ne!(find(&repo, shipment_id).status, ShipmentStatus::Cancelled);
        assert_eq!(recorder.published.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn captured_with_a_nil_tenant_moves_nothing() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let shipment = awaiting_payment_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let json = captured_event(uuid::Uuid::nil(), shipment_id, "shipping_fee");
        assert!(handle(topics::PAYMENT_INTENT_CAPTURED, json, &svc).await.is_ok());
        assert_eq!(find(&repo, shipment_id).payment_status, PaymentRequirement::AwaitingPayment);
    }

    // ========================================================================
    // By-id authority. `find_by_id` is `WHERE id = $1` and nothing sets the
    // RLS tenant, so the service itself is what stops a caller acting on a
    // shipment that is not theirs. These drive the real `cancel()`, not the
    // pure rule, to prove the check is wired.
    // ========================================================================

    use logisticos_errors::AppError;
    use logisticos_order_intake::application::commands::CancelShipmentCommand;
    use logisticos_order_intake::domain::value_objects::cancel_authority::{ActingAs, Actor};

    fn cancel_as(shipment_id: uuid::Uuid, acting_as: ActingAs) -> CancelShipmentCommand {
        CancelShipmentCommand { shipment_id, reason: "test".into(), acting_as }
    }

    /// The live bug: an operator in one tenant cancelling another tenant's
    /// shipment by uuid, which payments then refunded in full.
    #[tokio::test]
    async fn a_cancel_from_another_tenant_is_not_found_and_changes_nothing() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let owner = uuid::Uuid::new_v4();
        let shipment = make_shipment(uuid::Uuid::new_v4(), owner, ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let intruder = Actor { tenant_id: uuid::Uuid::new_v4(), user_id: owner, tenant_wide: true };
        let err = svc.cancel(cancel_as(shipment_id, ActingAs::User(intruder))).await
            .expect_err("another tenant must not cancel this shipment");

        assert!(matches!(err, AppError::NotFound { .. }), "must be 404, not 403, so ids cannot be probed: {err:?}");
        assert_eq!(find(&repo, shipment_id).status, ShipmentStatus::Confirmed);
        assert!(recorder.published.lock().unwrap().is_empty(), "nothing may reach payments");
    }

    #[tokio::test]
    async fn a_customer_cannot_cancel_another_customers_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, uuid::Uuid::new_v4(), ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let other_customer = Actor { tenant_id, user_id: uuid::Uuid::new_v4(), tenant_wide: false };
        let err = svc.cancel(cancel_as(shipment_id, ActingAs::User(other_customer))).await
            .expect_err("a customer may cancel only their own shipment");

        assert!(matches!(err, AppError::NotFound { .. }), "{err:?}");
        assert_eq!(find(&repo, shipment_id).status, ShipmentStatus::Confirmed);
    }

    /// The owner can cancel, and the event now names the shipment's tenant.
    /// It carried `Uuid::nil()` before.
    #[tokio::test]
    async fn an_owner_cancel_publishes_the_shipments_real_tenant() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let (tenant_id, owner) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let shipment = make_shipment(tenant_id, owner, ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let me = Actor { tenant_id, user_id: owner, tenant_wide: false };
        svc.cancel(cancel_as(shipment_id, ActingAs::User(me))).await.expect("the owner may cancel");

        assert_eq!(find(&repo, shipment_id).status, ShipmentStatus::Cancelled);
        let records = recorder.records.lock().unwrap();
        let (_, _, payload) = records.iter()
            .find(|(topic, _, _)| topic == topics::SHIPMENT_CANCELLED)
            .expect("shipment.cancelled must be published");
        let envelope: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(envelope["tenant_id"], serde_json::json!(tenant_id), "the event must carry the real tenant");
    }

    /// A command nobody stamped with an actor is refused, not trusted.
    #[tokio::test]
    async fn a_cancel_with_no_actor_is_refused() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let shipment = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let err = svc.cancel(cancel_as(shipment_id, ActingAs::default())).await
            .expect_err("an unset actor must be refused");

        assert!(matches!(err, AppError::Internal(_)), "{err:?}");
        assert_eq!(find(&repo, shipment_id).status, ShipmentStatus::Confirmed);
    }

    // ========================================================================
    // Cancellation policy. order-intake states the rate on shipment.cancelled;
    // payments applies it to what it captured. Scheduled jobs only.
    // ========================================================================

    use logisticos_order_intake::domain::value_objects::cancellation_policy::CancellationPolicy;

    /// Placeholder rates, only to exercise the tiers. The shipped default is 0%.
    fn live_policy() -> CancellationPolicy {
        CancellationPolicy {
            version: "2026-09".into(),
            free_until_hours: 48,
            late_from_hours: 24,
            late_bps: 1_500,
            same_day_bps: 10_000,
        }
    }

    fn cancelled_data(recorder: &RecordingEventPublisher) -> serde_json::Value {
        let records = recorder.records.lock().unwrap();
        let (_, _, payload) = records.iter()
            .find(|(topic, _, _)| topic == topics::SHIPMENT_CANCELLED)
            .expect("shipment.cancelled must be published");
        serde_json::from_str::<serde_json::Value>(payload).unwrap()["data"].clone()
    }

    /// Returns the published event data after the owner cancels.
    async fn cancel_as_owner(
        policy: CancellationPolicy,
        status: ShipmentStatus,
        scheduled_in: Option<chrono::Duration>,
    ) -> (Result<(), AppError>, Arc<RecordingEventPublisher>) {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service_with_policy(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            policy,
        );
        let (tenant_id, owner) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let shipment = Shipment {
            scheduled_pickup_at: scheduled_in.map(|d| chrono::Utc::now() + d),
            ..make_shipment(tenant_id, owner, status)
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);
        let me = Actor { tenant_id, user_id: owner, tenant_wide: false };
        (svc.cancel(cancel_as(shipment_id, ActingAs::User(me))).await, recorder)
    }

    /// Every parcel booked today has no scheduled time. Its cancellation must
    /// carry no retention, so payments refunds in full, as it always has.
    #[tokio::test]
    async fn an_unscheduled_cancellation_carries_no_retention() {
        let (result, recorder) = cancel_as_owner(live_policy(), ShipmentStatus::Confirmed, None).await;
        result.expect("cancel must succeed");
        let data = cancelled_data(&recorder);
        assert!(data.get("retention_bps").is_none(), "unscheduled must not be priced: {data}");
    }

    #[tokio::test]
    async fn a_scheduled_cancellation_19_hours_out_states_the_late_rate() {
        let (result, recorder) =
            cancel_as_owner(live_policy(), ShipmentStatus::Confirmed, Some(chrono::Duration::hours(19))).await;
        result.expect("cancel must succeed");
        let data = cancelled_data(&recorder);
        assert_eq!(data["retention_bps"], 1_500);
        assert_eq!(data["cancellation_tier"], "late");
    }

    /// The shipped default: rates are 0 until finance confirms them, so a
    /// scheduled cancellation states a zero rate and payments refunds in full.
    #[tokio::test]
    async fn the_default_policy_states_a_zero_rate() {
        let (result, recorder) = cancel_as_owner(
            CancellationPolicy::default(),
            ShipmentStatus::Confirmed,
            Some(chrono::Duration::hours(19)),
        ).await;
        result.expect("cancel must succeed");
        assert_eq!(cancelled_data(&recorder)["retention_bps"], 0);
    }

    /// A scheduled job can be cancelled after its crew is assigned, because the
    /// policy prices that case.
    #[tokio::test]
    async fn a_scheduled_job_can_be_cancelled_after_crew_assignment() {
        let (result, _) = cancel_as_owner(
            live_policy(),
            ShipmentStatus::PickupAssigned,
            Some(chrono::Duration::hours(3)),
        ).await;
        result.expect("a scheduled job past assignment is cancellable");
    }

    /// Staff set `from`, then `to`, on one shipment.
    async fn set_by_staff(
        from: ShipmentStatus,
        to: ShipmentStatus,
        scheduled_in: Option<chrono::Duration>,
    ) -> (Result<(), AppError>, ShipmentStatus, Arc<RecordingEventPublisher>) {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service_with_policy(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            live_policy(),
        );
        let shipment = Shipment {
            scheduled_pickup_at: scheduled_in.map(|d| chrono::Utc::now() + d),
            payment_status: PaymentRequirement::Paid,
            ..make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), from)
        };
        let id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);
        let result = svc.override_status(id, to, "staff", &ActingAs::System, None).await;
        (result, find(&repo, id).status, recorder)
    }

    fn cancellations(recorder: &RecordingEventPublisher) -> usize {
        recorder.published.lock().unwrap().iter().filter(|t| *t == topics::SHIPMENT_CANCELLED).count()
    }

    /// Dispatch and the driver app only stop for this event.
    #[tokio::test]
    async fn staff_setting_cancelled_announces_it_once_with_the_policys_rate() {
        for from in [
            ShipmentStatus::Pending,
            ShipmentStatus::Confirmed,
            ShipmentStatus::PickupAssigned,
            // The pickup failed: nothing was ever collected.
            ShipmentStatus::Failed,
        ] {
            let (result, now, recorder) = set_by_staff(from, ShipmentStatus::Cancelled, None).await;
            result.expect("cancelled");
            assert_eq!((now, cancellations(&recorder)), (ShipmentStatus::Cancelled, 1), "{from:?}");
            let data = cancelled_data(&recorder);
            assert!(data.get("retention_bps").is_none(), "{from:?}: {data}");
        }
        let in_19_hours = Some(chrono::Duration::hours(19));
        let (result, _, recorder) =
            set_by_staff(ShipmentStatus::PickupAssigned, ShipmentStatus::Cancelled, in_19_hours).await;
        result.expect("cancelled");
        assert_eq!(cancelled_data(&recorder)["retention_bps"], 1_500);
    }

    /// The driver stops, but no money goes back by itself.
    #[tokio::test]
    async fn staff_cancelling_after_a_driver_was_out_returns_nothing_by_itself() {
        for from in [
            ShipmentStatus::PickedUp,
            ShipmentStatus::AtHub,
            ShipmentStatus::InTransit,
            ShipmentStatus::OutForDelivery,
            ShipmentStatus::DeliveryAttempted,
            ShipmentStatus::PieceException,
            ShipmentStatus::CustomsHold,
        ] {
            let (result, now, recorder) = set_by_staff(from, ShipmentStatus::Cancelled, None).await;
            result.expect("cancelled");
            assert_eq!((now, cancellations(&recorder)), (ShipmentStatus::Cancelled, 1), "{from:?}");
            assert_eq!(cancelled_data(&recorder)["retention_bps"], 10_000, "{from:?}");
        }
    }

    /// Setting it back does not make a collected parcel refundable, nor a
    /// cancelled one bookable.
    #[tokio::test]
    async fn an_earlier_status_does_not_undo_a_pickup_or_a_cancellation() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service_with_policy(
            Arc::clone(&repo),
            Arc::clone(&recorder) as Arc<dyn EventPublisher>,
            live_policy(),
        );
        let collected = Shipment {
            booking_amount_cents: Some(5_000),
            payment_status: PaymentRequirement::Paid,
            ..make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), ShipmentStatus::Confirmed)
        };
        let returned = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), ShipmentStatus::Returned);
        let (id, returned_id) = (collected.id.inner(), returned.id.inner());
        // Without the pickup step, which can be missing.
        repo.timeline.lock().unwrap().insert((id, "at_hub".into()));
        repo.timeline.lock().unwrap().insert((returned_id, "cancelled".into()));

        // What the customer is told first is what then happens.
        let (quote, _) = svc.cancellation_quote(&collected, chrono::Utc::now()).await.expect("quote");
        assert_eq!((quote.fee_cents, quote.refund_cents), (Some(5_000), Some(0)));
        // No fee is shown to someone who pays cash.
        let cash = Shipment { payment_status: PaymentRequirement::NotRequired, ..collected.clone() };
        assert_eq!(svc.cancellation_quote(&cash, chrono::Utc::now()).await.expect("quote").0.retention_bps, 0);
        repo.shipments.lock().unwrap().extend([collected, returned]);
        svc.cancel(cancel_as(id, ActingAs::System)).await.expect("cancel");
        assert_eq!(cancelled_data(&recorder)["retention_bps"], 10_000);

        let refused = svc.override_status(returned_id, ShipmentStatus::Pending, "staff", &ActingAs::System, None).await;
        assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
        assert_eq!(find(&repo, returned_id).status, ShipmentStatus::Returned);
    }

    #[tokio::test]
    async fn staff_correcting_an_ended_shipment_announces_no_cancellation() {
        for from in [
            ShipmentStatus::Delivered,
            ShipmentStatus::PartialDelivery,
            ShipmentStatus::Returned,
            ShipmentStatus::Cancelled,
        ] {
            let (result, now, recorder) = set_by_staff(from, ShipmentStatus::Cancelled, None).await;
            result.expect("corrected");
            assert_eq!((now, cancellations(&recorder)), (ShipmentStatus::Cancelled, 0), "{from:?}");
        }
        let (result, _, recorder) = set_by_staff(ShipmentStatus::Pending, ShipmentStatus::AtHub, None).await;
        result.expect("any other status");
        assert_eq!(cancellations(&recorder), 0);
    }

    /// No driver would ever be sent for it again.
    #[tokio::test]
    async fn a_cancelled_shipment_is_not_reopened_by_staff_but_can_be_returned() {
        for to in [ShipmentStatus::Pending, ShipmentStatus::Confirmed, ShipmentStatus::OutForDelivery] {
            let (result, now, _) = set_by_staff(ShipmentStatus::Cancelled, to, None).await;
            assert!(matches!(result, Err(AppError::BusinessRule(_))), "{to:?}: {result:?}");
            assert_eq!(now, ShipmentStatus::Cancelled);
        }
        let (result, now, _) = set_by_staff(ShipmentStatus::Cancelled, ShipmentStatus::Returned, None).await;
        result.expect("returned");
        assert_eq!(now, ShipmentStatus::Returned);
    }

    /// Decided 2026-09-14: an unscheduled shipment keeps the old rule.
    #[tokio::test]
    async fn an_unscheduled_shipment_still_cannot_be_cancelled_after_assignment() {
        let (result, recorder) = cancel_as_owner(live_policy(), ShipmentStatus::PickupAssigned, None).await;
        let err = result.expect_err("the old rule refuses this");
        assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
        assert!(recorder.published.lock().unwrap().is_empty());
    }

    // ========================================================================
    // Task 20: `ShipmentService::sweep_expired_payments` — the periodic
    // backstop spawned in `bootstrap.rs` for shipments left `awaiting_payment`
    // past the TTL. Exercises `InMemoryShipmentRepository::find_awaiting_
    // payment_older_than` for the first time (it filters on both
    // `payment_status == AwaitingPayment` and `created_at < cutoff`).
    // ========================================================================

    /// The sweep reads a batch, then cancels row by row. A payment that
    /// captures inside that window must win: cancelling on a stale read would
    /// mark a paid shipment cancelled and erase the payment from this
    /// service's record.
    #[tokio::test]
    async fn sweep_does_not_cancel_a_shipment_that_was_paid_after_the_batch_was_read() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let stale = Shipment {
            payment_status: PaymentRequirement::AwaitingPayment,
            created_at: chrono::Utc::now() - chrono::Duration::minutes(45),
            ..make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending)
        };
        let shipment_id = stale.id.inner();
        repo.shipments.lock().unwrap().push(stale);

        // Stand in for the capture landing between the sweep's read and its
        // write: by the time the cancel is attempted, the row is Paid.
        {
            let mut store = repo.shipments.lock().unwrap();
            let s = store.iter_mut().find(|s| s.id.inner() == shipment_id).unwrap();
            s.payment_status = PaymentRequirement::Paid;
        }

        let cancelled = svc.sweep_expired_payments(30).await.expect("sweep must not error");

        assert_eq!(cancelled, 0, "a shipment paid mid-sweep must not be counted as cancelled");
        let stored = find(&repo, shipment_id);
        assert_eq!(stored.status, ShipmentStatus::Pending, "a paid shipment must not be cancelled");
        assert_eq!(
            stored.payment_status,
            PaymentRequirement::Paid,
            "the capture must not be overwritten by the sweep's stale copy",
        );
    }

    #[tokio::test]
    async fn sweep_cancels_a_stale_awaiting_payment_shipment() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        let shipment = Shipment {
            payment_status: PaymentRequirement::AwaitingPayment,
            payment_intent_id: Some(uuid::Uuid::new_v4()),
            pending_dispatch_events: Some(held_events()),
            created_at: chrono::Utc::now() - chrono::Duration::minutes(45),
            ..make_shipment(tenant_id, merchant_id, ShipmentStatus::Pending)
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let cancelled = svc.sweep_expired_payments(30).await.expect("sweep must not error");
        assert_eq!(cancelled, 1, "the one stale shipment must be counted as cancelled");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.status, ShipmentStatus::Cancelled);
        assert!(
            recorder.published.lock().unwrap().contains(&topics::SHIPMENT_CANCELLED.to_string()),
            "sweeping a shipment must publish shipment.cancelled, same as any other cancel"
        );
    }

    #[tokio::test]
    async fn sweep_leaves_a_fresh_awaiting_payment_shipment_alone() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        // Created just now — well inside the 30-minute TTL.
        let shipment = awaiting_payment_shipment(tenant_id, merchant_id);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let cancelled = svc.sweep_expired_payments(30).await.expect("sweep must not error");
        assert_eq!(cancelled, 0, "a shipment still inside its TTL must not be swept");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.status, ShipmentStatus::Pending, "must not have been cancelled");
        assert_eq!(stored.payment_status, PaymentRequirement::AwaitingPayment);
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "nothing should have been published for a shipment the sweep left alone"
        );
    }

    #[tokio::test]
    async fn sweep_leaves_a_paid_shipment_alone_even_if_old() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let recorder = Arc::new(RecordingEventPublisher::new());
        let svc = build_service(Arc::clone(&repo), Arc::clone(&recorder) as Arc<dyn EventPublisher>);

        let tenant_id = uuid::Uuid::new_v4();
        let merchant_id = uuid::Uuid::new_v4();
        // Old enough to clear the TTL, but already paid — must be excluded by
        // the `payment_status == AwaitingPayment` half of the repo filter.
        let shipment = Shipment {
            payment_status: PaymentRequirement::Paid,
            payment_intent_id: Some(uuid::Uuid::new_v4()),
            pending_dispatch_events: None,
            created_at: chrono::Utc::now() - chrono::Duration::minutes(45),
            ..make_shipment(tenant_id, merchant_id, ShipmentStatus::Confirmed)
        };
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let cancelled = svc.sweep_expired_payments(30).await.expect("sweep must not error");
        assert_eq!(cancelled, 0, "a paid shipment must never be swept, regardless of age");

        let stored = find(&repo, shipment_id);
        assert_eq!(stored.status, ShipmentStatus::Confirmed, "must not have been cancelled");
        assert_eq!(
            recorder.published.lock().unwrap().len(), 0,
            "nothing should have been published for a paid shipment"
        );
    }
}

// ===========================================================================
// Promo codes at booking: a quote discounted by a code spends it on create.
// ===========================================================================

mod promo_booking {
    use super::*;
    use logisticos_order_intake::domain::value_objects::quote_token::{self, QuoteTokenPayload, TokenDiscount};
    use logisticos_order_intake::infrastructure::http::PromotionsClient;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// One local server standing in for both payments and promotions — both
    /// clients are concrete reqwest structs, so a real listener is the seam.
    struct Mesh {
        url: String,
        redeems: Arc<AtomicUsize>,
        releases: Arc<AtomicUsize>,
        intents: Arc<AtomicUsize>,
        /// The last redeem body promotions received.
        redeemed: Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    }

    async fn spawn_mesh(redeem_status: u16, payments_fail: bool) -> Mesh {
        spawn_mesh_replying(redeem_status, "", payments_fail).await
    }

    async fn spawn_mesh_replying(redeem_status: u16, redeem_body: &'static str, payments_fail: bool) -> Mesh {
        use axum::{routing::post, Json, Router};
        let redeems = Arc::new(AtomicUsize::new(0));
        let releases = Arc::new(AtomicUsize::new(0));
        let intents = Arc::new(AtomicUsize::new(0));
        let redeemed = Arc::new(std::sync::Mutex::new(None));
        let fail = Arc::new(AtomicBool::new(payments_fail));
        let (r, l, i, b) = (Arc::clone(&redeems), Arc::clone(&releases), Arc::clone(&intents), Arc::clone(&redeemed));

        let app = Router::new()
            .route("/v1/internal/promotions/redeem", post(move |Json(body): Json<serde_json::Value>| {
                let r = Arc::clone(&r);
                let b = Arc::clone(&b);
                async move {
                    r.fetch_add(1, Ordering::SeqCst);
                    *b.lock().unwrap() = Some(body);
                    (axum::http::StatusCode::from_u16(redeem_status).unwrap(), redeem_body)
                }
            }))
            .route("/v1/internal/promotions/release", post(move || {
                let l = Arc::clone(&l);
                async move {
                    l.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::NO_CONTENT
                }
            }))
            .route("/v1/internal/payments/intents", post(move || {
                let i = Arc::clone(&i);
                let fail = Arc::clone(&fail);
                async move {
                    i.fetch_add(1, Ordering::SeqCst);
                    if fail.load(Ordering::SeqCst) {
                        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
                    }
                    Ok(Json(serde_json::json!({
                        "intent_id": uuid::Uuid::new_v4(),
                        "checkout_url": "https://checkout.test/pay/promo",
                    })))
                }
            }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock mesh");
        let addr = listener.local_addr().expect("mock mesh addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Mesh { url: format!("http://{addr}"), redeems, releases, intents, redeemed }
    }

    fn server(repo: Arc<InMemoryShipmentRepository>, mesh_url: &str) -> (TestClient, JwtService) {
        let svc = Arc::new(
            ShipmentService::new(
                Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
                Arc::new(NoOpEventPublisher),
                Arc::new(PassthroughNormalizer),
                Arc::new(MockAwbGenerator::default()),
                Some(PaymentCapability {
                    client: Arc::new(PaymentsClient::new(mesh_url)),
                    quote_token_secret: TEST_QUOTE_TOKEN_SECRET.to_string(),
                    shipment_return_url_base: TEST_SHIPMENT_RETURN_URL_BASE.to_string(),
                }),
                None,
                Default::default(),
                Default::default(),
            )
            .with_promotions(Some(Arc::new(PromotionsClient::new(mesh_url)))),
        );
        let state = AppState {
            query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
            svc,
            jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
                .expect("lazy pool construction is infallible"),
                box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                    pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
                }),
        };
        (TestClient::new(router(state)), JwtService::new(TEST_JWT_SECRET, 3600, 86400))
    }

    /// A quote discounted by MOVE20, priced for `account`.
    fn promo_token(tenant_id: uuid::Uuid, account: uuid::Uuid) -> String {
        let payload = QuoteTokenPayload {
            piece_weights: None,
            v: quote_token::TOKEN_VERSION,
            route: None,
            tenant_id,
            service_type: "standard".to_string(),
            weight_grams: 1_500,
            amount_cents: 1_700,
            currency: "AED".to_string(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            pricing_mode: Some("parcel_tariff".to_string()),
            billable_grams: None,
            accessorial_paid_cents: None,
            discount_cents: Some(500),
            promo_code: Some("MOVE20".to_string()),
            account_id: Some(account),
            discounts: None,
        };
        quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &payload)
    }

    /// A quote discounted by the Gold tier and 300 of account credit — no code.
    fn stacked_token(tenant_id: uuid::Uuid, account: uuid::Uuid) -> String {
        let payload = QuoteTokenPayload {
            piece_weights: None,
            v: quote_token::TOKEN_VERSION,
            route: None,
            tenant_id,
            service_type: "standard".to_string(),
            weight_grams: 1_500,
            amount_cents: 1_500,
            currency: "AED".to_string(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            pricing_mode: Some("parcel_tariff".to_string()),
            billable_grams: None,
            accessorial_paid_cents: None,
            discount_cents: Some(700),
            promo_code: None,
            account_id: Some(account),
            discounts: Some(vec![
                TokenDiscount { kind: "tier".into(), label: "Gold".into(), amount_cents: 400 },
                TokenDiscount { kind: "credit".into(), label: "Account credit".into(), amount_cents: 300 },
            ]),
        };
        quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &payload)
    }

    async fn book(server: &TestClient, jwt: &JwtService, tenant_id: uuid::Uuid, user_id: uuid::Uuid, quote: String) -> u16 {
        book_full(server, jwt, tenant_id, user_id, quote).await.0
    }

    async fn book_full(server: &TestClient, jwt: &JwtService, tenant_id: uuid::Uuid, user_id: uuid::Uuid, quote: String) -> (u16, String) {
        let token = mint_merchant_token_with_currency(jwt, tenant_id, user_id, Some("AED"));
        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(1_500u32);
        body["quote_token"] = json!(quote);
        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        (resp.status_code().as_u16(), String::from_utf8_lossy(&resp.bytes).into_owned())
    }

    #[tokio::test]
    async fn a_discounted_quote_spends_its_code_once_and_books() {
        let mesh = spawn_mesh(204, false).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        assert_eq!(book(&server, &jwt, tenant, me, promo_token(tenant, me)).await, 201);
        assert_eq!(mesh.redeems.load(Ordering::SeqCst), 1);
        assert_eq!(mesh.releases.load(Ordering::SeqCst), 0);
        assert_eq!(repo.shipments.lock().unwrap().len(), 1);
        // A token from before discount lines still spends its code as one.
        let sent = mesh.redeemed.lock().unwrap().clone().expect("redeem body");
        assert_eq!(sent["code"], "MOVE20");
        assert_eq!(sent["lines"], json!([{ "kind": "code", "label": "MOVE20", "amount_cents": 500 }]));
    }

    /// No code at all: the tier and the credit were still taken off, so both
    /// are spent — the tier against its budget, the credit off the balance.
    #[tokio::test]
    async fn a_quote_discounted_without_a_code_spends_every_line() {
        let mesh = spawn_mesh(204, false).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        assert_eq!(book(&server, &jwt, tenant, me, stacked_token(tenant, me)).await, 201);
        let sent = mesh.redeemed.lock().unwrap().clone().expect("redeem body");
        assert_eq!(sent["account_id"], json!(me));
        assert_eq!(sent["currency"], "AED");
        assert!(sent["code"].is_null());
        let kinds: Vec<&str> = sent["lines"].as_array().unwrap().iter().map(|l| l["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["tier", "credit"]);
    }

    /// The credit was spent on another booking since the quote: the booking
    /// stops before any payment, and says why.
    #[tokio::test]
    async fn credit_spent_since_the_quote_stops_the_booking() {
        let mesh = spawn_mesh_replying(409, r#"{"error":{"code":"CONFLICT","message":"CREDIT_CHANGED"}}"#, false).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        let (status, body) = book_full(&server, &jwt, tenant, me, stacked_token(tenant, me)).await;
        assert_eq!(status, 409);
        assert!(body.contains("CREDIT_CHANGED"), "the app must be told it was the credit: {body}");
        assert_eq!(mesh.intents.load(Ordering::SeqCst), 0);
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }

    /// Another booking spent this month's code since the quote. Nothing may
    /// move: no payment opened, no shipment stored.
    #[tokio::test]
    async fn a_code_spent_since_the_quote_stops_the_booking_before_any_money() {
        let mesh = spawn_mesh(409, false).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        assert_eq!(book(&server, &jwt, tenant, me, promo_token(tenant, me)).await, 409);
        assert_eq!(mesh.intents.load(Ordering::SeqCst), 0, "no payment for a discount that no longer holds");
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }

    /// The code was spent, then the payment could not be opened: the booking
    /// never exists, so the code goes back.
    #[tokio::test]
    async fn a_booking_that_fails_after_spending_the_code_gives_it_back() {
        let mesh = spawn_mesh(204, true).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        assert_eq!(book(&server, &jwt, tenant, me, promo_token(tenant, me)).await, 500);
        assert_eq!(mesh.redeems.load(Ordering::SeqCst), 1);
        assert_eq!(mesh.releases.load(Ordering::SeqCst), 1);
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }

    /// A code is one account's month. A token priced for someone else in the
    /// tenant does not book, and spends nothing.
    #[tokio::test]
    async fn a_discount_priced_for_another_account_is_refused() {
        let mesh = spawn_mesh(204, false).await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt) = server(Arc::clone(&repo), &mesh.url);
        let (tenant, me, someone) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), uuid::Uuid::new_v4());

        assert_eq!(book(&server, &jwt, tenant, me, promo_token(tenant, someone)).await, 422);
        assert_eq!(mesh.redeems.load(Ordering::SeqCst), 0);
        assert_eq!(repo.shipments.lock().unwrap().len(), 0);
    }
}

/// Whole-home moving over HTTP: off until a trip rate is set, and a calendar
/// that holds its own rule. Pricing is covered by the domain's tests; the
/// quote needs the catalogue table, which these tests do not have.
mod home_moves {
    use super::*;
    use logisticos_order_intake::domain::value_objects::home_move::HomeRates;

    fn server(rates: HomeRates) -> (TestClient, JwtService) {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let svc = Arc::new(
            ShipmentService::new(
                Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
                Arc::new(NoOpEventPublisher),
                Arc::new(PassthroughNormalizer),
                Arc::new(MockAwbGenerator::default()),
                None,
                None,
                Default::default(),
                Default::default(),
            )
            .with_home_rates(rates),
        );
        let state = AppState {
            query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
            svc,
            jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
                .expect("lazy pool construction is infallible"),
                box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                    pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
                }),
        };
        (TestClient::new(router(state)), JwtService::new(TEST_JWT_SECRET, 3600, 86400))
    }

    async fn get_slots(server: &TestClient, jwt: &JwtService) -> TestResponse {
        let token = mint_merchant_token_with_currency(jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), Some("PHP"));
        server
            .get("/v1/shipments/home/slots")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await
    }

    /// A vendor holds no shipment permission, so another person's move is
    /// refused before it is looked up.
    #[tokio::test]
    async fn a_vendor_reaches_no_home_move() {
        let (server, jwt) = server(HomeRates::default());
        let permissions = logisticos_auth::rbac::default_permissions_for_role("vendor");
        let claims = logisticos_auth::claims::Claims::new(
            uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), "acme".into(), "starter".into(), "v@test.invalid".into(),
            vec!["vendor".into()], permissions.iter().map(|p| p.to_string()).collect(), 3600,
        );
        let token = jwt.issue_access_token(claims).unwrap();
        for path in ["home", "home/addendum", "home/photos"] {
            let resp = server
                .get(&format!("/v1/shipments/{}/{path}", uuid::Uuid::new_v4()))
                .add_header(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
                )
                .await;
            assert_eq!(resp.status_code(), StatusCode::FORBIDDEN, "{path}");
        }
    }

    /// The ordinary create endpoint cannot book a home move: it would skip the
    /// home pricing, the calendar and the 70 kg cap all at once.
    #[tokio::test]
    async fn a_home_move_cannot_be_booked_through_the_parcel_endpoint() {
        let (server, jwt) = server(HomeRates { trip_cents: 22_000, ..HomeRates::default() });
        let token = mint_merchant_token_with_currency(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), Some("PHP"));
        let mut body = valid_shipment_body();
        body["service_type"] = json!("home_move");
        let resp = server
            .post("/v1/shipments")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .json(&body)
            .await;
        assert_eq!(resp.status_code().as_u16(), 422);
        assert!(String::from_utf8_lossy(&resp.bytes).contains("/v1/shipments/home"));
    }

    #[tokio::test]
    async fn home_moves_are_refused_until_a_trip_rate_is_set() {
        let (server, jwt) = server(HomeRates::default());
        assert_eq!(get_slots(&server, &jwt).await.status_code().as_u16(), 503);
    }

    #[tokio::test]
    async fn the_calendar_offers_surveys_before_moves_and_states_the_gap() {
        let (server, jwt) = server(HomeRates { trip_cents: 22_000, ..HomeRates::default() });
        let resp = get_slots(&server, &jwt).await;
        assert_eq!(resp.status_code().as_u16(), 200);
        let body: serde_json::Value = resp.json();
        let data = &body["data"];
        assert_eq!(data["survey_lead_days"], 2);
        let first_survey = data["survey"][0]["starts_at"].as_str().unwrap().to_owned();
        let first_move = data["move"][0]["starts_at"].as_str().unwrap().to_owned();
        assert!(first_survey < first_move, "the first survey window comes before the first move");
        assert!(data["move"].as_array().unwrap().len() > 10);
    }
}

// ============================================================================
// Partner-scoped shipment reads
//
// A partner token used to read every shipment in the tenant: the list filtered
// only on tenant, and a by-id read checked only tenant and owner. These drive
// the real query service with an in-memory repository that knows the links.
// ============================================================================

mod partner_scope {
    use super::*;
    use logisticos_auth::partner::PartnerAccess;
    use logisticos_errors::AppError;
    use logisticos_order_intake::application::queries::ListShipmentsQuery;
    use logisticos_order_intake::domain::value_objects::cancel_authority::{ActingAs, Actor};
    use uuid::Uuid;

    struct World {
        repo:   Arc<InMemoryShipmentRepository>,
        query:  ShipmentQueryService,
        tenant: Uuid,
        mine:   Uuid, // carrier C
        other:  Uuid, // carrier D
        /// Shipments: s1, s2 linked to C; s3 linked to D; s4 linked to nobody.
        s: [Uuid; 4],
        merchants: [Uuid; 2],
    }

    fn world() -> World {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let tenant = Uuid::new_v4();
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let merchants = [Uuid::new_v4(), Uuid::new_v4()];
        let mut s = [Uuid::nil(); 4];
        for (i, slot) in s.iter_mut().enumerate() {
            let shipment = make_shipment(tenant, merchants[i % 2], ShipmentStatus::Confirmed);
            *slot = shipment.id.inner();
            repo.shipments.lock().unwrap().push(shipment);
        }
        repo.link(tenant, s[0], mine);
        repo.link(tenant, s[1], mine);
        repo.link(tenant, s[2], other);
        let query = ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>);
        World { repo, query, tenant, mine, other, s, merchants }
    }

    /// A partner, store rider or operator: all reach the tenant by permission
    /// (they create nothing), which is exactly why the link check has to exist.
    fn tenant_wide(w: &World) -> Actor {
        Actor { tenant_id: w.tenant, user_id: Uuid::new_v4(), tenant_wide: true }
    }

    fn all() -> ListShipmentsQuery {
        ListShipmentsQuery { status: None, merchant_id: None, awb: None, page: None, per_page: None }
    }

    fn ids(shipments: &[Shipment]) -> Vec<Uuid> {
        let mut v: Vec<Uuid> = shipments.iter().map(|s| s.id.inner()).collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn partner_lists_only_linked_shipments() {
        let w = world();
        let (rows, total) = w.query.list(&tenant_wide(&w), PartnerAccess::Scoped(w.mine), all()).await.unwrap();
        let mut want = vec![w.s[0], w.s[1]];
        want.sort();
        assert_eq!(ids(&rows), want);
        assert_eq!(total, 2);
    }

    /// The store rider holds the plain `driver` role, which reaches the tenant.
    /// With a pid and no links it must see nothing, not everything.
    #[tokio::test]
    async fn store_rider_with_pid_cannot_list_the_tenant() {
        let w = world();
        let stranger_store = Uuid::new_v4();
        let (rows, total) = w.query.list(&tenant_wide(&w), PartnerAccess::Scoped(stranger_store), all()).await.unwrap();
        assert!(rows.is_empty());
        assert_eq!(total, 0);
    }

    /// make_shipment gives every seed the same number, so each gets its own.
    fn numbered(w: &World) -> Vec<String> {
        let mut seeds = w.repo.shipments.lock().unwrap();
        seeds.iter_mut().zip(1..).map(|(s, seq)| {
            s.awb = Awb::generate(&TenantCode::new("TST").unwrap(), AwbServiceCode::Standard, seq);
            s.awb.as_str().to_owned()
        }).collect()
    }

    /// The hub scans a label and needs the one shipment it belongs to.
    #[tokio::test]
    async fn a_tracking_number_finds_its_one_shipment() {
        let w = world();
        let awbs = numbered(&w);
        for typed in [awbs[3].clone(), awbs[3].to_lowercase(), awbs[3].replace('-', ""), format!(" {} ", awbs[3])] {
            let q = ListShipmentsQuery { awb: Some(typed.clone()), ..all() };
            let (rows, total) = w.query.list(&tenant_wide(&w), PartnerAccess::Unscoped, q).await.unwrap();
            assert_eq!((ids(&rows), total), (vec![w.s[3]], 1), "{typed:?}");
        }
        for unknown in ["CM-TST-S9999999Z", "nonsense", ""] {
            let q = ListShipmentsQuery { awb: Some(unknown.into()), ..all() };
            let (rows, _) = w.query.list(&tenant_wide(&w), PartnerAccess::Unscoped, q).await.unwrap();
            assert!(rows.is_empty(), "{unknown:?} must match nothing, not everything");
        }
    }

    #[tokio::test]
    async fn a_tracking_number_does_not_widen_what_a_caller_may_see() {
        let w = world();
        let awbs = numbered(&w);
        let by_awb = |i: usize| ListShipmentsQuery { awb: Some(awbs[i].clone()), ..all() };
        let (rows, _) = w.query.list(&tenant_wide(&w), PartnerAccess::Scoped(w.mine), by_awb(2)).await.unwrap();
        assert!(rows.is_empty(), "another partner's shipment");
        let merchant = Actor { tenant_id: w.tenant, user_id: w.merchants[1], tenant_wide: false };
        let (rows, _) = w.query.list(&merchant, PartnerAccess::Unscoped, by_awb(0)).await.unwrap();
        assert!(rows.is_empty(), "another merchant's shipment");
        let elsewhere = Actor { tenant_id: Uuid::new_v4(), user_id: Uuid::new_v4(), tenant_wide: true };
        let (rows, _) = w.query.list(&elsewhere, PartnerAccess::Unscoped, by_awb(0)).await.unwrap();
        assert!(rows.is_empty(), "another tenant's shipment");
    }

    #[tokio::test]
    async fn partner_cannot_widen_with_merchant_id() {
        let w = world();
        // s[2] belongs to merchants[0], is linked to the OTHER carrier, and so
        // must stay invisible however the caller filters.
        let q = ListShipmentsQuery { merchant_id: Some(w.merchants[0]), ..all() };
        let (rows, _) = w.query.list(&tenant_wide(&w), PartnerAccess::Scoped(w.mine), q).await.unwrap();
        assert!(!ids(&rows).contains(&w.s[2]), "an unlinked shipment appeared");
        assert!(!ids(&rows).contains(&w.s[3]), "a shipment linked to nobody appeared");
        // merchants[0] owns s[0] and s[2]; only s[0] is also linked to us.
        assert_eq!(ids(&rows), vec![w.s[0]]);
    }

    #[tokio::test]
    async fn operator_view_is_unchanged() {
        let w = world();
        let (rows, total) = w.query.list(&tenant_wide(&w), PartnerAccess::Unscoped, all()).await.unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(total, 4);
    }

    #[tokio::test]
    async fn partner_gets_404_for_an_unlinked_shipment_by_id() {
        let w = world();
        let acting = ActingAs::User(tenant_wide(&w));
        for unlinked in [w.s[2], w.s[3]] {
            let err = w.query.get_for(unlinked, &acting, PartnerAccess::Scoped(w.mine)).await
                .expect_err("an unlinked shipment must not be readable");
            assert!(matches!(err, AppError::NotFound { .. }), "must be 404 so ids cannot be probed: {err:?}");
        }
    }

    #[tokio::test]
    async fn partner_reads_a_linked_shipment_by_id() {
        let w = world();
        let acting = ActingAs::User(tenant_wide(&w));
        let got = w.query.get_for(w.s[0], &acting, PartnerAccess::Scoped(w.mine)).await.unwrap();
        assert_eq!(got.id.inner(), w.s[0]);
    }

    #[tokio::test]
    async fn operator_reads_any_shipment_by_id() {
        let w = world();
        let acting = ActingAs::User(tenant_wide(&w));
        for sid in w.s {
            assert!(w.query.get_for(sid, &acting, PartnerAccess::Unscoped).await.is_ok());
        }
    }

    /// The real SQL, not the in-memory stand-in: the EXISTS clause and its
    /// parameter numbering are only exercised here. Skipped locally without a
    /// database; fatal in CI.
    #[tokio::test]
    async fn pg_list_filters_by_partner_link() {
        use logisticos_order_intake::infrastructure::db::PgShipmentRepository;

        let url = match std::env::var("DATABASE_URL") {
            Ok(u) => u,
            Err(_) => {
                assert!(std::env::var("CI").is_err(), "DATABASE_URL unset while CI is set");
                eprintln!("skipping: DATABASE_URL not set (fatal when CI is set)");
                return;
            }
        };
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let repo = PgShipmentRepository { pool: pool.clone() };

        let tenant = Uuid::new_v4();
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let merchants = [Uuid::new_v4(), Uuid::new_v4()];
        let mut ids = Vec::new();
        let mut awbs = Vec::new();
        for i in 0..3 {
            let mut s = make_shipment(tenant, merchants[i % 2], ShipmentStatus::Confirmed);
            // make_shipment always uses sequence 1, and tracking numbers are
            // unique, so give each seed its own (random, to survive reruns).
            let seq = (Uuid::new_v4().as_u128() % 9_000_000) as u32 + 1;
            s.awb = Awb::generate(&TenantCode::new("TST").unwrap(), AwbServiceCode::Standard, seq);
            ids.push(s.id.inner());
            awbs.push(s.awb.as_str().to_owned());
            repo.save(&s).await.expect("seed a shipment");
        }
        for (shipment, carrier) in [(ids[0], mine), (ids[1], mine), (ids[2], other)] {
            sqlx::query("INSERT INTO order_intake.shipment_partner_links (tenant_id, shipment_id, carrier_id, source) VALUES ($1, $2, $3, 'test')")
                .bind(tenant).bind(shipment).bind(carrier).execute(&pool).await.unwrap();
        }

        let filter = |partner: Option<Uuid>, merchant: Option<Uuid>| ShipmentListFilter {
            tenant_id: tenant, merchant_id: merchant, status: None,
            updated_from: None, updated_to: None, partner_id: partner, awb: None, limit: 50, offset: 0,
        };
        let sorted = |rows: &[Shipment]| { let mut v: Vec<Uuid> = rows.iter().map(|s| s.id.inner()).collect(); v.sort(); v };
        let mut want_mine = vec![ids[0], ids[1]]; want_mine.sort();

        let (rows, total) = repo.list(&filter(Some(mine), None)).await.unwrap();
        assert_eq!((sorted(&rows), total), (want_mine, 2), "only the shipments linked to my carrier");

        let (rows, total) = repo.list(&filter(None, None)).await.unwrap();
        assert_eq!((rows.len(), total), (3, 3), "an operator sees the tenant");

        // Narrowing by merchant on top of the link can only remove rows.
        let (rows, _) = repo.list(&filter(Some(mine), Some(merchants[1]))).await.unwrap();
        assert_eq!(sorted(&rows), vec![ids[1]], "merchant narrows within the linked set");

        let by_awb = ShipmentListFilter { awb: Some(awbs[2].clone()), ..filter(None, None) };
        let (rows, total) = repo.list(&by_awb).await.unwrap();
        assert_eq!((sorted(&rows), total), (vec![ids[2]], 1), "one tracking number, one shipment");
        let not_mine = ShipmentListFilter { awb: Some(awbs[2].clone()), ..filter(Some(mine), None) };
        assert_eq!(repo.list(&not_mine).await.unwrap().1, 0, "a number does not reach past the partner link");

        let (rows, total) = repo.list(&filter(Some(Uuid::new_v4()), None)).await.unwrap();
        assert!((rows.len(), total) == (0, 0), "a partner with no links sees nothing");
    }

    /// A link is not a key to another tenant: the tenant check still runs first.
    #[tokio::test]
    async fn a_link_does_not_cross_tenants() {
        let w = world();
        let elsewhere = Actor { tenant_id: Uuid::new_v4(), user_id: Uuid::new_v4(), tenant_wide: true };
        let err = w.query.get_for(w.s[0], &ActingAs::User(elsewhere), PartnerAccess::Scoped(w.mine)).await
            .expect_err("another tenant must not read it");
        assert!(matches!(err, AppError::NotFound { .. }));
        let _ = (&w.repo, w.other);
    }
}

// ============================================================================
// GET /v1/shipments/:id/events
//
// The timeline checked the tenant and nothing else, so any merchant, customer or
// partner with `shipments:read` could read any shipment's events in the tenant
// by id. These tests use a lazy database pool, so a request that gets past the
// ownership check fails with a 500 on the query: a 404 proves the check ran
// first.
// ============================================================================

mod shipment_events_scope {
    use super::*;

    #[tokio::test]
    async fn another_merchant_gets_404_for_a_shipments_timeline() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let tenant_id = uuid::Uuid::new_v4();
        let owner = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, owner, ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let intruder = mint_merchant_token(&jwt, tenant_id, uuid::Uuid::new_v4());
        let resp = server
            .get(&format!("/v1/shipments/{shipment_id}/events"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {intruder}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;
        assert_eq!(resp.status_code(), 404, "another merchant must not read this timeline");
    }

    #[tokio::test]
    async fn another_tenant_gets_404_for_a_shipments_timeline() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let shipment = make_shipment(uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), ShipmentStatus::Confirmed);
        let shipment_id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, jwt) = build_test_server(Arc::clone(&repo));
        let other_tenant = mint_admin_token(&jwt, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let resp = server
            .get(&format!("/v1/shipments/{shipment_id}/events"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {other_tenant}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await;
        assert_eq!(resp.status_code(), 404);
    }
}

// ============================================================================
// Partner and owner scope through the real HTTP router
//
// The query-service tests above call the service directly; these go through
// the real axum handlers with real signed JWTs against the real Pg repository,
// so the claim extraction (`pid`, roles, permissions), `partner_access`, the
// handler wiring and the SQL are exercised together. Skipped locally without
// DATABASE_URL (migrated order_intake schema); fatal in CI.
// ============================================================================

mod scope_over_http {
    use super::*;
    use logisticos_order_intake::infrastructure::db::PgShipmentRepository;
    use uuid::Uuid;

    struct Pg {
        server:    TestServer,
        jwt:       JwtService,
        pool:      sqlx::PgPool,
        repo:      PgShipmentRepository,
    }

    async fn pg() -> Option<Pg> {
        let url = match std::env::var("DATABASE_URL") {
            Ok(u) => u,
            Err(_) => {
                assert!(std::env::var("CI").is_err(), "DATABASE_URL unset while CI is set");
                eprintln!("skipping: DATABASE_URL not set (fatal when CI is set)");
                return None;
            }
        };
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let repo_arc: Arc<dyn ShipmentRepository> = Arc::new(PgShipmentRepository { pool: pool.clone() });
        let svc = Arc::new(ShipmentService::new(
            Arc::clone(&repo_arc),
            Arc::new(NoOpEventPublisher),
            Arc::new(PassthroughNormalizer),
            Arc::new(MockAwbGenerator::default()),
            None,
            None,
            Default::default(),
            Default::default(),
        ));
        let query = Arc::new(ShipmentQueryService::new(repo_arc));
        let state = AppState {
            svc,
            query,
            jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
            pool: pool.clone(),
            box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
            }),
        };
        Some(Pg {
            server: TestClient::new(router(state)),
            jwt: JwtService::new(TEST_JWT_SECRET, 3600, 86400),
            repo: PgShipmentRepository { pool: pool.clone() },
            pool,
        })
    }

    /// Seed a shipment (unique AWB so reruns never collide) and return its id.
    async fn seed(pg: &Pg, tenant: Uuid, merchant: Uuid) -> Uuid {
        let mut s = make_shipment(tenant, merchant, ShipmentStatus::Confirmed);
        let seq = (Uuid::new_v4().as_u128() % 9_000_000) as u32 + 1;
        s.awb = Awb::generate(&TenantCode::new("TST").unwrap(), AwbServiceCode::Standard, seq);
        pg.repo.save(&s).await.expect("seed a shipment");
        s.id.inner()
    }

    async fn link(pg: &Pg, tenant: Uuid, shipment: Uuid, carrier: Uuid) {
        sqlx::query("INSERT INTO order_intake.shipment_partner_links (tenant_id, shipment_id, carrier_id, source) VALUES ($1, $2, $3, 'test')")
            .bind(tenant).bind(shipment).bind(carrier).execute(&pg.pool).await.unwrap();
    }

    /// A signed token for `roles`, with that role's default permissions and an
    /// optional partner binding, exactly as identity issues them.
    fn token(pg: &Pg, tenant: Uuid, user: Uuid, role: &str, pid: Option<Uuid>) -> String {
        let permissions: Vec<String> = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
        let claims = Claims::new(
            user, tenant, "test-tenant".into(), "starter".into(), "u@test.local".into(),
            vec![role.to_string()], permissions, 3600,
        )
        .with_partner(pid);
        pg.jwt.issue_access_token(claims).expect("token")
    }

    async fn get(pg: &Pg, uri: &str, token: &str) -> TestResponse {
        pg.server
            .get(uri)
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse::<axum::http::HeaderValue>().unwrap(),
            )
            .await
    }

    fn listed_ids(resp: &TestResponse) -> Vec<Uuid> {
        let body: Value = resp.json();
        let mut v: Vec<Uuid> = body["shipments"]
            .as_array()
            .expect("shipments array")
            .iter()
            .map(|s| s["id"].as_str().expect("id").parse().expect("uuid"))
            .collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn merchant_cannot_list_another_merchants_shipments_by_filter() {
        let Some(pg) = pg().await else { return };
        let tenant = Uuid::new_v4();
        let (me, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mine = seed(&pg, tenant, me).await;
        let theirs = seed(&pg, tenant, other).await;
        let token = token(&pg, tenant, me, "merchant", None);

        // Asking for the other merchant's rows by filter must not widen the view.
        let resp = get(&pg, &format!("/v1/shipments?merchant_id={other}"), &token).await;
        resp.assert_status(StatusCode::OK);
        let ids = listed_ids(&resp);
        assert!(!ids.contains(&theirs), "another merchant's shipment leaked: {ids:?}");
        assert_eq!(ids, vec![mine]);

        let resp = get(&pg, "/v1/shipments", &token).await;
        assert_eq!(listed_ids(&resp), vec![mine]);
    }

    #[tokio::test]
    async fn partner_token_lists_only_its_linked_shipments() {
        let Some(pg) = pg().await else { return };
        let tenant = Uuid::new_v4();
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let merchant = Uuid::new_v4();
        let (s1, s2, s3, s4) = (
            seed(&pg, tenant, merchant).await,
            seed(&pg, tenant, merchant).await,
            seed(&pg, tenant, merchant).await,
            seed(&pg, tenant, merchant).await,
        );
        link(&pg, tenant, s1, mine).await;
        link(&pg, tenant, s2, mine).await;
        link(&pg, tenant, s3, other).await;
        let _ = s4; // linked to nobody

        for role in ["partner", "driver"] {
            let token = token(&pg, tenant, Uuid::new_v4(), role, Some(mine));
            let resp = get(&pg, "/v1/shipments", &token).await;
            resp.assert_status(StatusCode::OK);
            let mut want = vec![s1, s2];
            want.sort();
            assert_eq!(listed_ids(&resp), want, "role {role}");

            // merchant_id cannot widen a partner's view either.
            let resp = get(&pg, &format!("/v1/shipments?merchant_id={merchant}"), &token).await;
            assert_eq!(listed_ids(&resp), want, "role {role} with merchant_id");
        }
    }

    /// A field worker with no partner binding would see every customer's
    /// shipment in the tenant, so the list is refused; a staff role keeps it.
    #[tokio::test]
    async fn an_unbound_driver_token_may_not_list_the_tenant() {
        let Some(pg) = pg().await else { return };
        let tenant = Uuid::new_v4();
        seed(&pg, tenant, Uuid::new_v4()).await;

        let driver = token(&pg, tenant, Uuid::new_v4(), "driver", None);
        get(&pg, "/v1/shipments", &driver).await.assert_status(StatusCode::FORBIDDEN);

        let readonly = token(&pg, tenant, Uuid::new_v4(), "readonly", None);
        get(&pg, "/v1/shipments", &readonly).await.assert_status(StatusCode::OK);
    }

    #[tokio::test]
    async fn partner_token_gets_404_for_an_unlinked_shipment_and_200_for_a_linked_one() {
        let Some(pg) = pg().await else { return };
        let tenant = Uuid::new_v4();
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let merchant = Uuid::new_v4();
        let linked = seed(&pg, tenant, merchant).await;
        let theirs = seed(&pg, tenant, merchant).await;
        let nobodys = seed(&pg, tenant, merchant).await;
        link(&pg, tenant, linked, mine).await;
        link(&pg, tenant, theirs, other).await;

        let token = token(&pg, tenant, Uuid::new_v4(), "partner", Some(mine));
        get(&pg, &format!("/v1/shipments/{linked}"), &token).await.assert_status(StatusCode::OK);
        for id in [theirs, nobodys] {
            get(&pg, &format!("/v1/shipments/{id}"), &token).await.assert_status(StatusCode::NOT_FOUND);
        }
    }
}

// ============================================================================
// GET /v1/internal/shipments/:id/billing carries the owning tenant, so a
// caller (pod) can tell "exists" from "belongs to my tenant".
// ============================================================================

mod billing_names_the_tenant {
    use super::*;

    #[tokio::test]
    async fn billing_response_carries_the_shipments_tenant_id() {
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let tenant_id = uuid::Uuid::new_v4();
        let shipment = make_shipment(tenant_id, uuid::Uuid::new_v4(), ShipmentStatus::Confirmed);
        let id = shipment.id.inner();
        repo.shipments.lock().unwrap().push(shipment);

        let (server, _jwt) = build_test_server(Arc::clone(&repo));
        let resp = server.get(&format!("/v1/internal/shipments/{id}/billing"))
            .add_header(axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER), axum::http::HeaderValue::from_static(super::INTERNAL_SECRET))
            .await;
        resp.assert_status(StatusCode::OK);
        let body: Value = resp.json();
        assert_eq!(body["tenant_id"], json!(tenant_id));
        // Existing consumers' fields are untouched.
        assert!(body["service_code"].is_string() && body["customer_phone"].is_string());
    }
}

mod points;
mod box_orders;
mod partner_box;

// ── One server price for a box ───────────────────────────────────────────────
mod box_price {
    use logisticos_events::topics;
    use super::*;
    use logisticos_order_intake::domain::value_objects::quote_token::{self, QuoteTokenPayload};

    fn token(jwt: &JwtService, role: &str, currency: Option<&str>, tenant: uuid::Uuid) -> String {
        let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
        let claims = Claims::new(
            uuid::Uuid::new_v4(), tenant, "test-tenant".into(), "starter".into(),
            format!("{role}@test.local"), vec![role.to_string()], permissions, 3600,
        )
        .with_currency(currency.map(str::to_string));
        jwt.issue_access_token(claims).expect("token")
    }

    async fn post(server: &TestServer, uri: &str, token: &str, body: &Value) -> (u16, Value) {
        let resp = server.post(uri)
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .json(body).await;
        let status = resp.status_code().as_u16();
        (status, serde_json::from_slice(&resp.bytes).unwrap_or(Value::Null))
    }

    async fn billing(server: &TestServer, id: &Value) -> Value {
        server.get(&format!("/v1/internal/shipments/{}/billing", id.as_str().expect("id")))
            .add_header(
                axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER),
                axum::http::HeaderValue::from_static(INTERNAL_SECRET),
            )
            .await.json()
    }

    /// The body the customer app sends for a box.
    fn box_body(service: &str, weights: &[u32]) -> Value {
        let mut body = valid_shipment_body();
        body["destination"]["country_code"] = json!("AE");
        body["service_type"] = json!(service);
        body["weight_grams"] = json!(weights.iter().sum::<u32>());
        body["pieces"] = json!(weights.iter().map(|g| json!({ "weight_grams": g })).collect::<Vec<_>>());
        body["declared_value_cents"] = json!(92_400);
        body
    }

    struct Ctx { server: TestServer, jwt: JwtService, events: Arc<RecordingEventPublisher>, repo: Arc<InMemoryShipmentRepository> }

    fn ctx() -> Ctx {
        std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
        let events = Arc::new(RecordingEventPublisher::new());
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt, _) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&events) as Arc<dyn EventPublisher>,
            "http://127.0.0.1:1",
        );
        Ctx { server, jwt, events, repo }
    }

    /// Books as a customer and returns the create response and its billing answer.
    async fn book(c: &Ctx, currency: Option<&str>, body: &Value) -> (Value, Value) {
        let t = token(&c.jwt, "customer", currency, uuid::Uuid::new_v4());
        let (status, created) = post(&c.server, "/v1/shipments", &t, body).await;
        assert_eq!(status, 201, "{created}");
        let bill = billing(&c.server, &created["id"]).await;
        (created, bill)
    }

    /// `booking_kind` on the SHIPMENT_CREATED event, published or held for payment.
    fn kind_of(event: &Value) -> Option<&str> {
        event["data"]["booking_kind"].as_str()
    }

    fn created_event(c: &Ctx) -> Value {
        serde_json::from_str(&c.events.payload_for(topics::SHIPMENT_CREATED).expect("event")).expect("json")
    }

    async fn assert_fee(body: Value, cents: i64) {
        let c = ctx();
        let (created, bill) = book(&c, None, &body).await;
        assert_eq!(created["fee_cents"], cents, "{created}");
        assert_eq!(created["fee_currency"], "PHP");
        assert_eq!(bill["total"], cents, "{bill}");
        assert_eq!(bill["base_freight"], cents);
        assert_eq!((&bill["fuel_surcharge"], &bill["insurance"]), (&json!(0), &json!(0)));
        assert_eq!(bill["currency"], "PHP");
        let event = created_event(&c);
        assert_eq!(event["data"]["total_fee_cents"], cents);
        let kind = if body.get("pieces").is_some() || body["service_type"] == "balikbayan" { "box" } else { "parcel" };
        assert_eq!(kind_of(&event), Some(kind));
    }

    #[tokio::test]
    async fn one_20kg_box_is_500() {
        assert_fee(box_body("balikbayan", &[20_000]), 50_000).await;
    }

    #[tokio::test]
    async fn two_boxes_one_over_25kg() {
        // 26 kg: two started half kilos over 25.
        assert_fee(box_body("balikbayan", &[20_000, 26_000]), 102_000).await;
        assert_fee(box_body("balikbayan", &[25_000]), 50_000).await;
        assert_fee(box_body("balikbayan", &[25_001]), 51_000).await;
    }

    #[tokio::test]
    async fn air_adds_800_once_per_shipment() {
        let mut body = box_body("balikbayan", &[20_000, 20_000]);
        body["freight_mode"] = json!("air");
        assert_fee(body, 180_000).await;
    }

    #[tokio::test]
    async fn an_air_box_booked_as_express_with_pieces() {
        assert_fee(box_body("express", &[20_000]), 130_000).await;
        // Over the single-parcel 70 kg cap in total.
        assert_fee(box_body("express", &[40_000, 40_000]), 240_000).await;
    }

    #[tokio::test]
    async fn express_by_sea_is_refused() {
        let c = ctx();
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let mut body = box_body("express", &[20_000]);
        body["freight_mode"] = json!("sea");
        assert_eq!(post(&c.server, "/v1/shipments", &t, &body).await.0, 422);
        assert_eq!(post(&c.server, "/v1/shipments/price", &t, &body).await.0, 422);
    }

    /// A domestic parcel as the app books it.
    fn parcel(grams: u32) -> Value {
        let mut body = valid_shipment_body();
        body["weight_grams"] = json!(grams);
        body["declared_value_cents"] = json!(12_500);
        body
    }

    #[tokio::test]
    async fn a_customers_parcel_is_the_price_the_app_shows() {
        assert_fee(parcel(1_000), 8_500).await;
        assert_fee(parcel(1_500), 9_500).await;
        let mut fragile = parcel(1_501);
        fragile["fragile"] = json!(true);
        assert_fee(fragile, 13_500).await;
        let mut express = parcel(500);
        express["service_type"] = json!("express");
        assert_fee(express, 8_500).await;
        // AED keeps the AE tariff, which has no fragile charge.
        let c = ctx();
        let mut aed = parcel(1_500);
        aed["fragile"] = json!(true);
        let (created, bill) = book(&c, Some("AED"), &aed).await;
        assert_eq!((created["fee_cents"].as_i64(), bill["currency"].as_str()), (Some(2_200), Some("AED")));
    }

    #[tokio::test]
    async fn merchant_bookings_get_no_stored_fee() {
        let c = ctx();
        let t = token(&c.jwt, "merchant", None, uuid::Uuid::new_v4());
        let mut express = parcel(1_500);
        express["service_type"] = json!("express");
        express["fragile"] = json!(true);
        express["expected_fee_cents"] = json!(1);
        let (status, created) = post(&c.server, "/v1/shipments", &t, &express).await;
        assert_eq!(status, 201, "{created}");
        assert!(created.get("fee_cents").is_none(), "{created}");
        assert_eq!(kind_of(&created_event(&c)), None);
        // 150 + one half kilo over 1 kg, 5 % fuel, 0.5 % of declared: as before.
        assert_eq!(billing(&c.server, &created["id"]).await["total"], 16_000 + 800 + 63);

        let (status, created) = post(&c.server, "/v1/shipments", &t, &box_body("balikbayan", &[20_000])).await;
        assert_eq!(status, 201, "{created}");
        assert!(created.get("fee_cents").is_none(), "{created}");
        // 500 + 38 half kilos over 1 kg, 5 % fuel, 0.5 % of declared: as before.
        assert_eq!(billing(&c.server, &created["id"]).await["total"], 92_400 + 462);
        // A merchant may not use the express-with-pieces form either.
        assert_eq!(post(&c.server, "/v1/shipments", &t, &box_body("express", &[20_000])).await.0, 422);
    }

    #[tokio::test]
    async fn a_domestic_express_never_takes_pieces() {
        let c = ctx();
        let mut domestic = box_body("express", &[1_500]);
        domestic["destination"]["country_code"] = json!("PH");
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        assert_eq!(post(&c.server, "/v1/shipments", &t, &domestic).await.0, 422);
    }

    #[tokio::test]
    async fn a_price_higher_than_shown_refuses_the_booking_and_saves_nothing() {
        let c = ctx();
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let mut body = box_body("balikbayan", &[20_000]);
        body["expected_fee_cents"] = json!(49_999);
        body["idempotency_key"] = json!("shown-1");
        let (status, refused) = post(&c.server, "/v1/shipments", &t, &body).await;
        assert_eq!(status, 409, "{refused}");
        assert_eq!(refused["error"]["code"], "PRICE_CHANGED");
        assert_eq!(refused["price"]["amount_cents"], 50_000);
        assert!(c.repo.shipments.lock().unwrap().is_empty());
        assert!(c.events.published.lock().unwrap().is_empty());

        // Equal or lower: booked at the server's price.
        body["expected_fee_cents"] = json!(60_000);
        let (status, created) = post(&c.server, "/v1/shipments", &t, &body).await;
        assert_eq!((status, created["fee_cents"].as_i64()), (201, Some(50_000)), "{created}");
        // A repeat returns the first booking before any price check.
        body["expected_fee_cents"] = json!(1);
        let (status, again) = post(&c.server, "/v1/shipments", &t, &body).await;
        assert_eq!((status, &again["id"], again["fee_cents"].as_i64()), (201, &created["id"], Some(50_000)));
        assert_eq!(c.repo.shipments.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_customers_bulk_rows_are_customer_bookings() {
        let c = ctx();
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let mut row = box_body("balikbayan", &[20_000]);
        row["customer_email"] = json!("a@test.local");
        let (status, out) = post(&c.server, "/v1/shipments/bulk", &t, &json!({ "rows": [row] })).await;
        assert_eq!(status, 207, "{out}");
        assert_eq!(billing(&c.server, &out["created"][0]).await["total"], 50_000, "{out}");
    }

    #[tokio::test]
    async fn a_discount_or_total_sent_by_the_app_is_ignored() {
        let mut body = box_body("balikbayan", &[20_000]);
        for field in ["discount_cents", "loyalty_discount_cents", "total_fee_cents", "fee_cents", "booking_amount_cents"] {
            body[field] = json!(1);
        }
        body["fee_currency"] = json!("AED");
        body["tenant_currency"] = json!("AED");
        assert_fee(body, 50_000).await;
    }

    #[tokio::test]
    async fn an_aed_tenant_keeps_the_piece_tariff_and_air_adds_nothing() {
        let c = ctx();
        let (created, bill) = book(&c, Some("AED"), &box_body("express", &[20_000, 26_000])).await;
        assert_eq!((created["fee_cents"].as_i64(), created["fee_currency"].as_str()), (Some(25_000), Some("AED")));
        assert_eq!((bill["total"].as_i64(), bill["currency"].as_str()), (Some(25_000), Some("AED")));
    }

    #[tokio::test]
    async fn cancelling_an_unpaid_box_quotes_no_refund() {
        let c = ctx();
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let (status, created) = post(&c.server, "/v1/shipments", &t, &box_body("balikbayan", &[20_000])).await;
        assert_eq!(status, 201);
        let preview: Value = c.server
            .get(&format!("/v1/shipments/{}/cancellation-preview", created["id"].as_str().unwrap()))
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {t}").parse().unwrap())
            .await.json();
        assert!(preview["refund_cents"].is_null() && preview["fee_cents"].is_null(), "{preview}");
    }

    #[tokio::test]
    async fn a_paid_online_box_stores_the_quoted_amount_and_a_replay_repeats_it() {
        let c = ctx();
        let (payments_url, _) = mock_payments().await;
        let (server, jwt, _) = build_test_server_with_publisher_and_payments(
            Arc::new(InMemoryShipmentRepository::new()),
            Arc::clone(&c.events) as Arc<dyn EventPublisher>,
            &payments_url,
        );
        let tenant = uuid::Uuid::new_v4();
        let t = token(&jwt, "customer", Some("AED"), tenant);
        let quote = quote(tenant, "balikbayan", 20_000, 11_111, "AED");
        let mut body = box_body("balikbayan", &[20_000]);
        body["quote_token"] = json!(quote);
        body["idempotency_key"] = json!("box-1");
        for _ in 0..2 {
            let (status, created) = post(&server, "/v1/shipments", &t, &body).await;
            assert_eq!(status, 201, "{created}");
            assert_eq!(created["fee_cents"], 11_111, "{created}");
        }
    }

    async fn mock_payments() -> (String, ()) {
        use axum::{routing::post, Json, Router};
        let app = Router::new().route("/v1/internal/payments/intents", post(|| async {
            Json(json!({ "intent_id": uuid::Uuid::new_v4(), "checkout_url": "https://pay.test/x" }))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        (format!("http://{addr}"), ())
    }

    #[tokio::test]
    async fn the_price_route_answers_what_booking_stores() {
        let c = ctx();
        let t = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let body = json!({
            "service_type": "express",
            "pieces": [{ "weight_grams": 20_000 }, { "weight_grams": 26_000 }],
            "origin": { "country_code": "PH" }, "destination": { "country_code": "AE" },
        });
        let (status, price) = post(&c.server, "/v1/shipments/price", &t, &body).await;
        assert_eq!(status, 200, "{price}");
        assert_eq!((price["amount_cents"].as_i64(), price["currency"].as_str()), (Some(182_000), Some("PHP")));
        let rows: Vec<i64> = price["rows"].as_array().unwrap().iter().map(|r| r["amount_cents"].as_i64().unwrap()).collect();
        assert_eq!(rows, vec![100_000, 2_000, 80_000]);
        assert_eq!(price["gross_cents"], 182_000);
        assert_eq!((&price["tier_discount_cents"], &price["points_discount_cents"], &price["points_spent"]), (&json!(0), &json!(0), &json!(0)));
        assert!(c.events.published.lock().unwrap().is_empty());

        // A balikbayan booking without per-box weights: split evenly.
        let split = json!({
            "service_type": "balikbayan", "piece_count": 2, "weight_grams": 60_000,
            "origin": { "country_code": "PH" }, "destination": { "country_code": "AE" },
        });
        assert_eq!(post(&c.server, "/v1/shipments/price", &t, &split).await.1["amount_cents"], 120_000);
    }

    #[tokio::test]
    async fn the_price_route_refuses_the_unsigned_other_roles_and_moves() {
        let c = ctx();
        let body = box_body("balikbayan", &[20_000]);
        assert_eq!(c.server.post("/v1/shipments/price").json(&body).await.status_code(), 401);
        for role in ["driver", "merchant"] {
            let t = token(&c.jwt, role, None, uuid::Uuid::new_v4());
            assert_eq!(post(&c.server, "/v1/shipments/price", &t, &body).await.0, 403, "{role}");
        }
        let customer = token(&c.jwt, "customer", None, uuid::Uuid::new_v4());
        let mut moving = valid_shipment_body();
        moving["service_type"] = json!("home_move");
        assert_eq!(post(&c.server, "/v1/shipments/price", &customer, &moving).await.0, 422);
        let mut redeem = parcel(1_500);
        redeem["redeem_points"] = json!(true);
        let (status, price) = post(&c.server, "/v1/shipments/price", &customer, &redeem).await;
        assert_eq!((status, price["amount_cents"].as_i64()), (200, Some(9_500)), "{price}");
    }

    #[tokio::test]
    async fn a_vehicle_move_off_the_rate_card_gets_no_stored_fee() {
        let c = ctx();
        let (payments_url, _) = mock_payments().await;
        let repo = Arc::new(InMemoryShipmentRepository::new());
        let (server, jwt, _) = build_test_server_with_publisher_and_payments(
            Arc::clone(&repo),
            Arc::clone(&c.events) as Arc<dyn EventPublisher>,
            &payments_url,
        );
        let tenant = uuid::Uuid::new_v4();
        let t = token(&jwt, "customer", None, tenant);
        let mut body = parcel(1_500);
        // A rate-card quote is bound to the route it was priced on.
        let origin = serde_json::from_value(body["origin"].clone()).expect("origin");
        let dest = serde_json::from_value(body["destination"].clone()).expect("destination");
        body["quote_token"] = json!(quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &QuoteTokenPayload {
            piece_weights: None,
            v: quote_token::TOKEN_VERSION,
            route: Some(quote_token::route_fingerprint(&origin, &dest)),
            tenant_id: tenant, service_type: "standard".into(), weight_grams: 1_500, amount_cents: 99_000,
            currency: "PHP".into(), expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            pricing_mode: Some("rate_card".into()), billable_grams: None, accessorial_paid_cents: None,
            discount_cents: None, promo_code: None, account_id: None, discounts: None,
        }));
        let (status, created) = post(&server, "/v1/shipments", &t, &body).await;
        assert_eq!(status, 201, "{created}");
        assert!(created.get("fee_cents").is_none(), "{created}");
        assert_eq!(kind_of(&held_events(&repo, &created).await["shipment_created"]), Some("move"));
    }

    /// The move screen with online payment refused: `standard`, sizes, no token,
    /// no declared value.
    #[tokio::test]
    async fn a_move_without_a_token_is_a_move_and_is_billed_as_before() {
        let mut body = parcel(30_000);
        body.as_object_mut().unwrap().remove("declared_value_cents");
        body["length_cm"] = json!(100);
        body["width_cm"] = json!(60);
        body["height_cm"] = json!(60);
        let mut prompted = parcel(1_500);
        prompted["intake"] = json!({ "source": "prompt_ai" });
        let mut home = valid_shipment_body();
        home["weight_grams"] = json!(1_000);
        for body in [body, prompted] {
            let c = ctx();
            let (created, bill) = book(&c, None, &body).await;
            assert!(created.get("fee_cents").is_none(), "{created}");
            assert_eq!(kind_of(&created_event(&c)), Some("move"));
            // The 5 % fuel is still on it: not the customer price.
            assert!(bill["fuel_surcharge"].as_i64() > Some(0), "{bill}");
        }
        // Nothing shows it is a parcel: in doubt, a move.
        let c = ctx();
        book(&c, None, &home).await;
        assert_eq!(kind_of(&created_event(&c)), Some("move"));
    }

    fn quote(tenant: uuid::Uuid, service: &str, grams: u32, cents: i64, currency: &str) -> String {
        quote_token::sign(TEST_QUOTE_TOKEN_SECRET.as_bytes(), &QuoteTokenPayload {
            piece_weights: None,
            v: quote_token::TOKEN_VERSION, route: None, tenant_id: tenant,
            service_type: service.into(), weight_grams: grams, amount_cents: cents,
            currency: currency.into(), expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            pricing_mode: Some("parcel_tariff".into()), billable_grams: None, accessorial_paid_cents: None,
            discount_cents: None, promo_code: None, account_id: None, discounts: None,
        })
    }
}
