//! What this service sends when it reads from CDP on a tenant's behalf, and
//! sends through engagement.

use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Json, Router,
};
use logisticos_outbound::OutboundClient;
use rdkafka::{producer::FutureProducer, ClientConfig};
use serde_json::{json, Value};
use uuid::Uuid;

use super::HttpActionExecutor;
use crate::application::services::{build_context, ActionExecutor, SegmentChecker};

#[derive(Clone, Debug)]
struct Seen {
    method:     String,
    path:       String,
    query:      String,
    has_secret: bool,
    has_token:  bool,
}

/// One server standing in for CDP and engagement. CDP's internal routes
/// answer; engagement answers `engagement_status`.
async fn stack(engagement_status: StatusCode) -> (HttpActionExecutor, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let app = Router::new().fallback(move |req: Request<Body>| {
        let log = Arc::clone(&log);
        async move {
            let path = req.uri().path().to_owned();
            log.lock().expect("lock").push(Seen {
                method:     req.method().to_string(),
                path:       path.clone(),
                query:      req.uri().query().unwrap_or_default().to_owned(),
                has_secret: req.headers().contains_key(logisticos_auth::internal::HEADER),
                has_token:  req.headers().contains_key("authorization"),
            });
            let (status, body): (StatusCode, Value) = if path == "/v1/internal/segments/membership" {
                (StatusCode::OK, json!({ "segment_ids": [] }))
            } else if path.starts_with("/v1/internal/customers/") {
                (StatusCode::OK, json!({ "email": "c@example.com", "phone": "+639170000000" }))
            } else if path == "/v1/notifications" {
                (engagement_status, json!({}))
            } else {
                (StatusCode::UNAUTHORIZED, json!({}))
            };
            (status, Json(body))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });

    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", "127.0.0.1:1")
        .create()
        .expect("producer");
    let executor = HttpActionExecutor {
        http:           reqwest::Client::new(),
        outbound:       OutboundClient::new(std::time::Duration::from_secs(1)).expect("client"),
        engagement_url: url.clone(),
        order_url:      String::new(),
        dispatch_url:   String::new(),
        marketing_url:  String::new(),
        cdp_url:        url,
        producer,
    };
    (executor, seen)
}

fn assert_internal_read(seen: &Seen, path: &str, tenant: Uuid) {
    assert_eq!((seen.method.as_str(), seen.path.as_str()), ("GET", path));
    assert!(seen.query.contains(&format!("tenant_id={tenant}")), "{}", seen.query);
    assert!(seen.has_secret && !seen.has_token, "{seen:?}");
}

#[tokio::test]
async fn segment_membership_is_asked_for_the_rules_tenant() {
    let (executor, seen) = stack(StatusCode::OK).await;
    let (tenant, customer) = (Uuid::new_v4(), Uuid::new_v4());

    executor.segment_ids_for_customer(tenant, customer).await.expect("membership");

    let seen = seen.lock().expect("lock").clone();
    assert_internal_read(&seen[0], "/v1/internal/segments/membership", tenant);
    assert!(seen[0].query.contains(&format!("customer_id={customer}")));
}

async fn notify(engagement_status: StatusCode) -> (anyhow::Result<()>, Vec<Seen>, Uuid, Uuid) {
    let (executor, seen) = stack(engagement_status).await;
    let (tenant, customer) = (Uuid::new_v4(), Uuid::new_v4());
    let ctx = build_context(tenant, "logisticos.driver.delivery.failed", &json!({ "customer_id": customer }));

    let result = executor.notify_customer(tenant, customer, "sms", "template", &ctx).await;

    let seen = seen.lock().expect("lock").clone();
    (result, seen, tenant, customer)
}

#[tokio::test]
async fn a_customers_contact_is_read_within_the_rules_tenant() {
    let (result, seen, tenant, customer) = notify(StatusCode::ACCEPTED).await;

    result.expect("sent");
    assert_internal_read(&seen[0], &format!("/v1/internal/customers/{customer}"), tenant);
    assert_eq!(seen[1].path, "/v1/notifications");
}

#[tokio::test]
async fn a_notification_engagement_refuses_is_not_reported_as_sent() {
    let (result, ..) = notify(StatusCode::METHOD_NOT_ALLOWED).await;

    let err = result.expect_err("refused");
    assert!(err.to_string().contains("405"), "{err}");
}

#[tokio::test]
async fn a_service_that_never_answers_is_given_up_on() {
    // Bound, so the connection is accepted, and never read from.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/", listener.local_addr().expect("addr"));
    let client = super::service_client().expect("client");

    let call = tokio::time::timeout(std::time::Duration::from_secs(20), client.get(url).send()).await;

    let err = call.expect("the client waited indefinitely").expect_err("nothing answered");
    assert!(err.is_timeout(), "{err}");
}
