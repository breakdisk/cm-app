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
use crate::application::services::{build_context, execute_actions, ActionExecutor, SegmentChecker};
use crate::domain::entities::rule::RuleAction;

#[derive(Clone, Debug)]
struct Seen {
    method:     String,
    path:       String,
    query:      String,
    has_secret: bool,
    has_token:  bool,
    body:       Value,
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
            let (req, body) = req.into_parts();
            let body = axum::body::to_bytes(body, 64 * 1024).await.expect("body");
            log.lock().expect("lock").push(Seen {
                method:     req.method.to_string(),
                path:       path.clone(),
                query:      req.uri.query().unwrap_or_default().to_owned(),
                has_secret: req.headers.contains_key(logisticos_auth::internal::HEADER),
                has_token:  req.headers.contains_key("authorization"),
                body:       serde_json::from_slice(&body).unwrap_or(Value::Null),
            });
            let (status, body): (StatusCode, Value) = if path == "/v1/internal/segments/membership" {
                (StatusCode::OK, json!({ "segment_ids": [] }))
            } else if path.starts_with("/v1/internal/customers/") {
                (StatusCode::OK, json!({ "email": "c@example.com", "phone": "+639170000000" }))
            } else if path == "/v1/internal/notifications/send" {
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
        internal_secret: "s3cret".into(),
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

    let result = executor.notify_customer(Uuid::new_v4(), tenant, customer, "sms", "template", &ctx).await;

    let seen = seen.lock().expect("lock").clone();
    (result, seen, tenant, customer)
}

#[tokio::test]
async fn a_customers_contact_is_read_within_the_rules_tenant() {
    let (result, seen, tenant, customer) = notify(StatusCode::ACCEPTED).await;

    result.expect("sent");
    assert_internal_read(&seen[0], &format!("/v1/internal/customers/{customer}"), tenant);
    let send = &seen[1];
    assert_eq!((send.method.as_str(), send.path.as_str()), ("POST", "/v1/internal/notifications/send"));
    assert!(send.has_secret && !send.has_token, "{send:?}");
    assert_eq!(send.body["tenant_id"], json!(tenant));
    assert_eq!(send.body["customer_id"], json!(customer));
    assert_eq!((&send.body["channel"], &send.body["template_id"]), (&json!("sms"), &json!("template")));
    assert_eq!(send.body["recipient"], "+639170000000");
    assert_eq!(send.body["variables"]["customer_id"], json!(customer));
}

/// The id engagement refuses to send twice: the same for one event, rule and
/// action however often it is processed, and different for any other.
#[tokio::test]
async fn a_notification_is_named_after_its_event_rule_and_action() {
    let (executor, seen) = stack(StatusCode::ACCEPTED).await;
    let notify = RuleAction::NotifyCustomer { channel: "sms".into(), template_id: "t".into() };
    let mut rule = crate::domain::entities::rule::failed_delivery_rule(Uuid::new_v4());
    rule.actions = vec![notify.clone(), notify];
    let mut ctx = build_context(rule.tenant_id, "logisticos.driver.delivery.failed", &json!({
        "customer_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(),
    }));
    let event = Uuid::new_v4();
    for occurrence in [event, event, Uuid::new_v4()] {
        ctx.occurrence = Some(occurrence);
        execute_actions(&rule, &ctx, &executor).await.expect("sent");
    }
    let mut other = rule.clone();
    other.id = Uuid::new_v4();
    ctx.occurrence = Some(event);
    execute_actions(&other, &ctx, &executor).await.expect("sent");

    let ids: Vec<String> = seen.lock().expect("lock").iter()
        .filter(|s| s.method == "POST")
        .map(|s| s.body["id"].as_str().expect("id").to_owned())
        .collect();
    assert_eq!(ids.len(), 8);
    assert_eq!(ids[0..2], ids[2..4], "a redelivered event");
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(distinct.len(), 6, "{ids:?}");
}

#[tokio::test]
async fn a_notification_engagement_refuses_is_not_reported_as_sent() {
    let (result, ..) = notify(StatusCode::METHOD_NOT_ALLOWED).await;

    let err = result.expect_err("refused");
    assert!(err.to_string().contains("405"), "{err}");
}

#[tokio::test]
async fn with_no_secret_configured_nobody_is_called() {
    let (mut executor, seen) = stack(StatusCode::ACCEPTED).await;
    executor.internal_secret.clear();
    let ctx = build_context(Uuid::new_v4(), "logisticos.driver.delivery.failed", &json!({}));

    let result = executor
        .notify_customer(Uuid::new_v4(), ctx.tenant_id, Uuid::new_v4(), "sms", "template", &ctx)
        .await;

    let err = result.expect_err("no secret");
    assert!(err.to_string().contains("secret"), "{err}");
    assert!(seen.lock().expect("lock").is_empty());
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
