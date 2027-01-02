//! Shop orders follow the company state. The real router, with stand-ins for
//! identity and order-intake on local ports.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::Engine as _;
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tower::ServiceExt;
use uuid::Uuid;

use logisticos_auth::jwt::JwtService;
use logisticos_connectors::{
    api::http::{router, AppState},
    application::ConnectorService,
    domain::{
        entities::{ConnectorCredentials, PickupAddress, Platform},
        repositories::CredentialsRepository,
    },
    infrastructure::{company_check::CompanyCheck, order_intake_client::OrderIntakeClient},
};
use logisticos_errors::{AppError, AppResult};
use logisticos_outbound::OutboundClient;

mod support;

const SHOP_SECRET: &str = "test-shop-secret";
const INTERNAL: &str = "test-internal-secret";
const SHOPS: [&str; 2] = ["shopify", "woocommerce"];
const MINUTE: Duration = Duration::from_secs(60);

struct Shops;

#[async_trait]
impl CredentialsRepository for Shops {
    async fn find(&self, tenant_id: Uuid, platform: &str) -> AppResult<Option<ConnectorCredentials>> {
        Ok(Some(ConnectorCredentials {
            id: Uuid::new_v4(),
            tenant_id,
            merchant_id: Uuid::new_v4(),
            tenant_slug: "demo".into(),
            platform: Platform::from_str(platform).expect("platform"),
            webhook_secret: SHOP_SECRET.into(),
            config: json!({ "origin_address": {
                "line1": "1 Test Street", "city": "Makati",
                "province": "Metro Manila", "postal_code": "1200", "country_code": "PH"
            } }),
            is_active: true,
            last_synced_at: None,
            sync_interval_mins: None,
            created_at: Utc::now(),
        }))
    }
    async fn list_for_tenant(&self, _: Uuid) -> AppResult<Vec<ConnectorCredentials>> { Ok(vec![]) }
    async fn upsert(&self, _: &ConnectorCredentials) -> AppResult<()> { Ok(()) }
    async fn delete(&self, _: Uuid, _: &str) -> AppResult<()> { Ok(()) }
    async fn claim_due_syncs(&self, _: i64) -> AppResult<Vec<ConnectorCredentials>> { Ok(vec![]) }
    async fn record_sync_result(&self, _: Uuid, _: Option<&str>) -> AppResult<()> { Ok(()) }
    async fn set_pickup_address(&self, _: Uuid, _: &str, _: &PickupAddress) -> AppResult<bool> { Ok(true) }
}

#[derive(Clone, Copy)]
enum Answer {
    State(&'static str, bool),
    UnknownCompany,
    BareNotFound,
    Broken,
    Unreadable,
    Silent,
}

struct Identity {
    answer: Mutex<Answer>,
    asked: AtomicUsize,
    secret_sent: AtomicBool,
}

impl Identity {
    fn set(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }
    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

async fn standing(State(identity): State<Arc<Identity>>, Path(_): Path<Uuid>, headers: HeaderMap) -> Response {
    identity.asked.fetch_add(1, Ordering::SeqCst);
    let sent = headers.get("x-internal-secret").and_then(|v| v.to_str().ok()) == Some(INTERNAL);
    identity.secret_sent.store(sent, Ordering::SeqCst);
    let answer = *identity.answer.lock().unwrap();
    match answer {
        Answer::State(state, takes_new_work) => {
            Json(json!({ "state": state, "takes_new_work": takes_new_work })).into_response()
        }
        Answer::UnknownCompany => {
            AppError::NotFound { resource: "Company", id: "x".into() }.into_response()
        }
        Answer::BareNotFound => StatusCode::NOT_FOUND.into_response(),
        Answer::Broken => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Answer::Unreadable => "not json".into_response(),
        Answer::Silent => {
            tokio::time::sleep(Duration::from_secs(10)).await;
            StatusCode::OK.into_response()
        }
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{address}")
}

struct World {
    app: Router,
    identity: Arc<Identity>,
    shipments: Arc<AtomicUsize>,
    inbox: Arc<support::NoDatabase>,
}

/// `keep` is how long an answer is reused, `retry` how long a failure is.
async fn world(answer: Answer, keep: Duration, retry: Duration) -> World {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL);
    let identity = Arc::new(Identity {
        answer: Mutex::new(answer),
        asked: AtomicUsize::new(0),
        secret_sent: AtomicBool::new(false),
    });
    let identity_url = serve(
        Router::new()
            .route("/v1/internal/companies/:id/standing", get(standing))
            .with_state(Arc::clone(&identity)),
    )
    .await;

    let shipments = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&shipments);
    let intake_url = serve(Router::new().route(
        "/v1/internal/shipments",
        post(move |_: Json<Value>| async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Json(json!({ "id": Uuid::new_v4(), "awb": "CM-TEST-1" }))
        }),
    ))
    .await;

    let inbox = Arc::new(support::NoDatabase::default());
    let app = router(AppState {
        svc: Arc::new(ConnectorService::new(
            Arc::new(Shops),
            Arc::clone(&inbox) as _,
            Arc::new(OrderIntakeClient::new(intake_url)),
            Arc::new(CompanyCheck::with_timings(identity_url, keep, retry)),
        )),
        jwt: Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400)),
        public_url: "http://localhost".into(),
        omnideliv: None,
        http: OutboundClient::new(Duration::from_secs(1)).expect("client"),
    });
    World { app, identity, shipments, inbox }
}

impl World {
    /// Delivers a signed new-order webhook for `company`.
    async fn order(&self, shop: &str, company: Uuid) -> StatusCode {
        self.deliver(shop, company, SHOP_SECRET).await
    }

    async fn deliver(&self, shop: &str, company: Uuid, secret: &str) -> StatusCode {
        let address = json!({
            "first_name": "Test", "last_name": "Buyer", "phone": "000",
            "address1": "2 Test Street", "address_1": "2 Test Street", "city": "Pasig"
        });
        let (body, topic_header, topic, signature_header) = match shop {
            "shopify" => (
                json!({ "id": 1, "name": "#1001", "total_price": "10.00", "shipping_address": address }),
                "X-Shopify-Topic",
                "orders/create",
                "X-Shopify-Hmac-Sha256",
            ),
            _ => (
                json!({ "id": 1, "number": "1001", "status": "processing", "payment_method": "cod",
                        "total": "10.00", "billing": address, "shipping": address }),
                "X-WC-Webhook-Topic",
                "order.created",
                "X-WC-Webhook-Signature",
            ),
        };
        let body = body.to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("key");
        mac.update(body.as_bytes());
        let signature = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let request = Request::builder()
            .method("POST")
            .uri(format!("/v1/connectors/{shop}/{company}/webhook"))
            .header(topic_header, topic)
            .header(signature_header, signature)
            .body(Body::from(body))
            .expect("request");
        let status = self.app.clone().oneshot(request).await.expect("response").status();
        self.inbox.settled().await;
        status
    }

    fn shipments(&self) -> usize {
        self.shipments.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_company_that_takes_new_work_gets_its_shipment() {
    for shop in SHOPS {
        let world = world(Answer::State("active", true), MINUTE, MINUTE).await;
        assert_eq!(world.order(shop, Uuid::new_v4()).await, StatusCode::OK);
        assert_eq!(world.shipments(), 1, "{shop}");
        assert!(world.identity.secret_sent.load(Ordering::SeqCst), "{shop}");
    }
}

#[tokio::test]
async fn a_company_that_takes_no_new_work_gets_none_and_the_shop_is_still_answered_ok() {
    for shop in SHOPS {
        for state in ["restricted", "closed", "under_review"] {
            let world = world(Answer::State(state, false), MINUTE, MINUTE).await;
            assert_eq!(world.order(shop, Uuid::new_v4()).await, StatusCode::OK, "{shop} {state}");
            assert_eq!(world.shipments(), 0, "{shop} {state}");
        }
    }
}

#[tokio::test]
async fn an_unknown_company_gets_no_shipment() {
    for shop in SHOPS {
        let world = world(Answer::UnknownCompany, MINUTE, MINUTE).await;
        assert_eq!(world.order(shop, Uuid::new_v4()).await, StatusCode::OK);
        assert_eq!(world.shipments(), 0, "{shop}");
    }
}

#[tokio::test]
async fn an_answer_is_reused_for_the_same_company_only() {
    let world = world(Answer::State("active", true), MINUTE, MINUTE).await;
    let company = Uuid::new_v4();
    world.order("shopify", company).await;
    world.order("woocommerce", company).await;
    assert_eq!(world.identity.asked(), 1);
    world.order("shopify", Uuid::new_v4()).await;
    assert_eq!(world.identity.asked(), 2);
}

#[tokio::test]
async fn a_restricted_company_stays_restricted_while_identity_fails() {
    for failure in [Answer::Broken, Answer::Unreadable, Answer::BareNotFound] {
        let world = world(Answer::State("restricted", false), Duration::ZERO, Duration::ZERO).await;
        let company = Uuid::new_v4();
        world.order("shopify", company).await;
        world.identity.set(failure);
        assert_eq!(world.order("shopify", company).await, StatusCode::OK);
        assert_eq!(world.identity.asked(), 2);
        assert_eq!(world.shipments(), 0);
    }
}

#[tokio::test]
async fn with_no_earlier_answer_a_failing_identity_lets_the_order_through() {
    for failure in [Answer::Broken, Answer::Unreadable, Answer::BareNotFound] {
        let world = world(failure, MINUTE, MINUTE).await;
        assert_eq!(world.order("shopify", Uuid::new_v4()).await, StatusCode::OK);
        assert_eq!(world.shipments(), 1);
    }
}

#[tokio::test]
async fn after_a_failure_identity_is_left_alone_for_a_while() {
    let world = world(Answer::Broken, MINUTE, MINUTE).await;
    let company = Uuid::new_v4();
    world.order("shopify", company).await;
    world.order("shopify", company).await;
    assert_eq!(world.identity.asked(), 1);
    assert_eq!(world.shipments(), 2);
}

#[tokio::test]
async fn and_is_asked_again_afterwards() {
    let world = world(Answer::Broken, MINUTE, Duration::ZERO).await;
    let company = Uuid::new_v4();
    world.order("shopify", company).await;
    world.identity.set(Answer::State("restricted", false));
    let asked = world.identity.asked();
    world.order("shopify", company).await;
    assert_eq!(world.identity.asked(), asked + 1);
    assert_eq!(world.shipments(), 1);
}

#[tokio::test]
async fn a_silent_identity_is_not_waited_for_long() {
    let world = world(Answer::Silent, MINUTE, MINUTE).await;
    let started = Instant::now();
    assert_eq!(world.order("shopify", Uuid::new_v4()).await, StatusCode::OK);
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(1) && waited < Duration::from_secs(5), "{waited:?}");
    assert_eq!(world.shipments(), 1);
}

#[tokio::test]
async fn an_unsigned_order_is_refused_before_identity_is_asked() {
    for shop in SHOPS {
        let world = world(Answer::State("active", true), MINUTE, MINUTE).await;
        let status = world.deliver(shop, Uuid::new_v4(), "not-the-secret").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{shop}");
        assert_eq!(world.identity.asked(), 0, "{shop}");
    }
}

#[tokio::test]
async fn a_late_failure_does_not_replace_an_answer_that_came_in_the_meantime() {
    let world = world(Answer::Silent, MINUTE, MINUTE).await;
    let company = Uuid::new_v4();
    let late = world.order("shopify", company);
    let answered = async {
        while world.identity.asked() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        world.identity.set(Answer::State("restricted", false));
        world.order("shopify", company).await
    };
    let (late, answered) = tokio::join!(late, answered);
    assert_eq!((late, answered), (StatusCode::OK, StatusCode::OK));

    assert_eq!(world.order("shopify", company).await, StatusCode::OK);
    assert_eq!(world.identity.asked(), 2, "the answer is still kept");
    assert_eq!(world.shipments(), 0);
}
