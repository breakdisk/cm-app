//! The idempotency key sent with a triggered campaign, so that the same rule
//! firing for the same occasion cannot send it twice.

use std::sync::{Arc, Mutex};

use axum::{routing::post, Json, Router};
use logisticos_outbound::OutboundClient;
use rdkafka::{producer::FutureProducer, ClientConfig};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{inactive_context, record_occurrence, HttpActionExecutor, WEBHOOK_TIMEOUT};
use crate::application::services::{build_context, ActionExecutor};
use crate::domain::entities::rule::RuleContext;

/// A stand-in for marketing that keeps every body posted to it.
async fn marketing() -> (HttpActionExecutor, Arc<Mutex<Vec<Value>>>) {
    let posted = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&posted);
    let app = Router::new().route(
        "/v1/internal/campaigns/:id/trigger-for-recipient",
        post(move |Json(body): Json<Value>| {
            seen.lock().expect("lock").push(body);
            async { "" }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });

    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", "127.0.0.1:1")
        .create()
        .expect("producer");
    let executor = HttpActionExecutor {
        http:           reqwest::Client::new(),
        outbound:       OutboundClient::new(WEBHOOK_TIMEOUT).expect("outbound client"),
        engagement_url: String::new(),
        internal_secret: String::new(),
        order_url:      String::new(),
        dispatch_url:   String::new(),
        marketing_url:  url,
        cdp_url:        String::new(),
        producer,
    };
    (executor, posted)
}

fn context() -> RuleContext {
    build_context(
        Uuid::new_v4(),
        logisticos_events::topics::DELIVERY_COMPLETED,
        &json!({ "customer_id": Uuid::new_v4() }),
    )
}

#[tokio::test]
async fn the_same_rule_and_occasion_post_the_same_key() {
    let (executor, posted) = marketing().await;
    let (rule, campaign) = (Uuid::new_v4(), Uuid::new_v4());
    let mut ctx = context();
    ctx.occurrence = Some(Uuid::new_v4());

    for _ in 0..2 {
        executor.trigger_campaign(rule, "r", campaign, &ctx).await.expect("post");
    }

    let posted = posted.lock().expect("lock");
    let key: Uuid = posted[0]["idempotency_key"]
        .as_str()
        .unwrap_or_else(|| panic!("no idempotency key: {}", posted[0]))
        .parse()
        .expect("key is a uuid");
    assert_eq!(posted[1]["idempotency_key"], key.to_string());
}

#[tokio::test]
async fn another_occasion_or_rule_posts_another_key_and_none_without_an_occasion() {
    let (executor, posted) = marketing().await;
    let (rule, campaign) = (Uuid::new_v4(), Uuid::new_v4());
    let mut first = context();
    first.occurrence = Some(Uuid::new_v4());
    let mut later = first.clone();
    later.occurrence = Some(Uuid::new_v4());

    executor.trigger_campaign(rule, "r", campaign, &first).await.expect("post");
    executor.trigger_campaign(rule, "r", campaign, &later).await.expect("post");
    executor.trigger_campaign(Uuid::new_v4(), "r", campaign, &first).await.expect("post");
    executor.trigger_campaign(rule, "r", campaign, &context()).await.expect("post");

    let posted = posted.lock().expect("lock");
    let keys: Vec<Option<&str>> = posted.iter().map(|b| b["idempotency_key"].as_str()).collect();
    assert_ne!(keys[0], keys[1], "another occasion");
    assert_ne!(keys[0], keys[2], "another rule");
    assert_eq!(keys[3], None, "no occasion, no key: marketing sends every time");
}

/// Kafka redelivers at the same offset, and a republished envelope keeps its id
/// at a new one.
#[test]
fn an_event_is_the_same_occasion_however_it_arrives_again() {
    let id = Uuid::new_v4();
    assert_eq!(record_occurrence(Some(id), "t", 0, 1), record_occurrence(Some(id), "t", 2, 9));

    let flat = record_occurrence(None, "t", 0, 1);
    assert_eq!(flat, record_occurrence(None, "t", 0, 1));
    assert_ne!(flat, record_occurrence(None, "t", 0, 2));
    assert_ne!(flat, record_occurrence(None, "t", 1, 1));
    assert_ne!(flat, record_occurrence(None, "u", 0, 1));
}

/// The hourly check finds the same inactive customer every time.
#[test]
fn an_inactive_customer_is_one_occasion_until_they_ship_again() {
    let (tenant, customer) = (Uuid::new_v4(), Uuid::new_v4());
    let profile = |last: &str| json!({ "external_customer_id": customer, "last_shipment_at": last });
    let occasion = |last: &str| {
        let ctx = inactive_context(tenant, 30, &profile(last)).expect("context");
        assert_eq!(ctx.customer_id, Some(customer));
        ctx.occurrence.expect("occasion")
    };

    assert_eq!(occasion("2026-09-01T00:00:00Z"), occasion("2026-09-01T00:00:00Z"));
    assert_ne!(occasion("2026-09-01T00:00:00Z"), occasion("2026-11-15T00:00:00Z"));
    assert!(inactive_context(tenant, 30, &json!({})).is_none());
}
