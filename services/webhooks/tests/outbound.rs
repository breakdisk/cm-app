//! A webhook URL is typed in by a tenant: it must only ever reach the public
//! internet, and a delivery must not carry the driver's position.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    http::{header, StatusCode, Uri},
    routing::any,
    Router,
};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_outbound::OutboundClient;
use logisticos_webhooks::application::services::{
    CreateWebhookCommand, UpdateWebhookCommand, WebhookService,
};
use logisticos_webhooks::domain::entities::{DeliveryAttempt, Webhook, WebhookStatus};
use logisticos_webhooks::domain::repositories::{DeliveryRepository, WebhookRepository};
use logisticos_webhooks::infrastructure::messaging::dispatcher::handle;

#[derive(Default)]
struct Memory {
    webhooks: Mutex<Vec<Webhook>>,
    deliveries: Mutex<Vec<DeliveryAttempt>>,
}

#[async_trait]
impl WebhookRepository for Memory {
    async fn save(&self, w: &Webhook) -> anyhow::Result<()> {
        let mut all = self.webhooks.lock().unwrap();
        all.retain(|x| x.id != w.id);
        all.push(w.clone());
        Ok(())
    }
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<Webhook>> {
        Ok(self.webhooks.lock().unwrap().iter().find(|w| w.id == id).cloned())
    }
    async fn list_by_tenant(&self, _: Uuid) -> anyhow::Result<Vec<Webhook>> {
        Ok(self.webhooks.lock().unwrap().clone())
    }
    async fn delete(&self, _: Uuid) -> anyhow::Result<()> {
        Ok(())
    }
    async fn find_subscribers(&self, _: Uuid, _: &str) -> anyhow::Result<Vec<Webhook>> {
        Ok(self.webhooks.lock().unwrap().clone())
    }
    async fn record_attempt(&self, _: Uuid, _: bool, _: i32) -> anyhow::Result<()> {
        Ok(())
    }
}

#[async_trait]
impl DeliveryRepository for Memory {
    async fn save(&self, a: &DeliveryAttempt) -> anyhow::Result<()> {
        self.deliveries.lock().unwrap().push(a.clone());
        Ok(())
    }
    async fn list_by_webhook(&self, _: Uuid, _: i64) -> anyhow::Result<Vec<DeliveryAttempt>> {
        Ok(self.deliveries.lock().unwrap().clone())
    }
}

/// A local receiver: keeps each body it is sent and answers `status`.
async fn receiver(
    status: u16,
    location: Option<String>,
    reply: String,
) -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    let app = Router::new().fallback(any(move |body: axum::body::Bytes| {
        log.lock().unwrap().push(body.to_vec());
        let (location, reply) = (location.clone(), reply.clone());
        async move {
            let mut headers = axum::http::HeaderMap::new();
            if let Some(l) = location {
                headers.insert(header::LOCATION, l.parse().unwrap());
            }
            (axum::http::StatusCode::from_u16(status).unwrap(), headers, reply)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, received)
}

const TIMEOUT: Duration = Duration::from_secs(5);

async fn subscribed(url: String) -> Arc<Memory> {
    subscribed_all(vec![url]).await
}

/// One webhook per URL, found by the dispatcher in this order.
async fn subscribed_all(urls: Vec<String>) -> Arc<Memory> {
    let memory = Arc::new(Memory::default());
    let now = chrono::Utc::now();
    for url in urls {
        let webhook = Webhook {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            url,
            events: vec!["*".into()],
            secret: "secret".into(),
            status: WebhookStatus::Active,
            description: None,
            success_count: 0,
            fail_count: 0,
            last_delivery_at: None,
            last_status_code: None,
            created_at: now,
            updated_at: now,
        };
        WebhookRepository::save(memory.as_ref(), &webhook).await.unwrap();
    }
    memory
}

/// Several receivers on one address, told apart by path. `/quick*` answers at
/// once, `/slow` only after two quick ones were reached, `/fail` answers 500.
async fn receivers() -> SocketAddr {
    let quick = Arc::new(Semaphore::new(0));
    let app = Router::new().fallback(any(move |uri: Uri| {
        let quick = quick.clone();
        async move {
            match uri.path() {
                "/slow" => quick.acquire_many(2).await.unwrap().forget(),
                "/fail" => return StatusCode::INTERNAL_SERVER_ERROR,
                _ => quick.add_permits(1),
            }
            StatusCode::OK
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// The (attempt, status) pairs stored for the webhook with this path.
fn attempts_for(memory: &Memory, path: &str) -> Vec<(i32, i32)> {
    let id = memory
        .webhooks
        .lock()
        .unwrap()
        .iter()
        .find(|w| w.url.ends_with(path))
        .unwrap()
        .id;
    memory
        .deliveries
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.webhook_id == id)
        .map(|a| (a.attempt, a.status_code))
        .collect()
}

async fn dispatch(memory: &Memory, client: &OutboundClient) {
    let event = json!({
        "event_type": "delivery.completed",
        "tenant_id": Uuid::new_v4(),
        "data": { "shipment_id": "s1", "gps_lat": 14.5, "gps_lng": 121.0,
                  "address": { "gps_lat": 1.0 } },
    });
    handle(&serde_json::to_vec(&event).unwrap(), memory, memory, client)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_delivery_goes_out_and_is_stored_without_the_driver_position() {
    let (addr, received) = receiver(200, None, "ok".into()).await;
    let memory = subscribed(format!("http://{addr}/hook")).await;

    dispatch(&memory, &OutboundClient::allowing(TIMEOUT, addr).unwrap()).await;

    // Only the top level is the driver's position; the rest is left alone.
    let expected = json!({ "shipment_id": "s1", "address": { "gps_lat": 1.0 } });
    let sent: Value = serde_json::from_slice(&received.lock().unwrap()[0]).unwrap();
    assert_eq!(sent["data"], expected);
    let stored = memory.deliveries.lock().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].payload, expected);
    assert_eq!(stored[0].status_code, 200);
    assert_eq!(stored[0].response_body.as_deref(), Some("ok"));
}

#[tokio::test]
async fn a_reply_with_a_character_across_byte_4096_is_cut_not_fatal() {
    let reply = format!("{}é and more", "a".repeat(4095));
    let (addr, _) = receiver(200, None, reply).await;
    let memory = subscribed(format!("http://{addr}/")).await;

    dispatch(&memory, &OutboundClient::allowing(TIMEOUT, addr).unwrap()).await;

    let stored = memory.deliveries.lock().unwrap();
    assert_eq!(stored[0].response_body.as_deref(), Some("a".repeat(4095).as_str()));
}

#[tokio::test]
async fn a_refused_address_is_recorded_once_and_not_retried() {
    let (addr, received) = receiver(200, None, "ok".into()).await;
    let memory = subscribed(format!("http://{addr}/")).await;

    dispatch(&memory, &OutboundClient::new(TIMEOUT).unwrap()).await;

    assert!(received.lock().unwrap().is_empty());
    let stored = memory.deliveries.lock().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].status_code, 0);
    let error = stored[0].response_body.as_deref().unwrap();
    assert!(error.contains("not a public address"), "{error}");
}

#[tokio::test]
async fn a_refused_redirect_is_recorded_once_and_not_retried() {
    let (inside, inside_received) = receiver(200, None, "ok".into()).await;
    let (addr, received) = receiver(307, Some(format!("http://{inside}/")), String::new()).await;
    let memory = subscribed(format!("http://{addr}/")).await;

    dispatch(&memory, &OutboundClient::allowing(TIMEOUT, addr).unwrap()).await;

    assert_eq!(received.lock().unwrap().len(), 1);
    assert!(inside_received.lock().unwrap().is_empty());
    let stored = memory.deliveries.lock().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].status_code, 0);
    let error = stored[0].response_body.as_deref().unwrap();
    assert!(error.contains("not a public address"), "{error}");
}

#[tokio::test]
async fn a_slow_receiver_does_not_delay_the_others() {
    let addr = receivers().await;
    let urls = ["/slow", "/quick-a", "/quick-b"].map(|p| format!("http://{addr}{p}"));
    let memory = subscribed_all(urls.to_vec()).await;

    dispatch(&memory, &OutboundClient::allowing(TIMEOUT, addr).unwrap()).await;

    // Sent one after another, `/slow` would time out waiting for the other two.
    // All three are stored by the time `handle` returns.
    for path in ["/slow", "/quick-a", "/quick-b"] {
        assert_eq!(attempts_for(&memory, path), [(0, 200)], "{path}");
    }
}

#[tokio::test]
async fn a_failing_receiver_does_not_stop_the_others() {
    let addr = receivers().await;
    let urls = ["/fail", "/quick-a", "/quick-b"].map(|p| format!("http://{addr}{p}"));
    let memory = subscribed_all(urls.to_vec()).await;

    dispatch(&memory, &OutboundClient::allowing(TIMEOUT, addr).unwrap()).await;

    assert_eq!(attempts_for(&memory, "/fail"), [(0, 500), (1, 500), (2, 500)]);
    assert_eq!(attempts_for(&memory, "/quick-a"), [(0, 200)]);
    assert_eq!(attempts_for(&memory, "/quick-b"), [(0, 200)]);
}

const BAD_URLS: [&str; 4] = [
    "http://127.0.0.1/hook",
    "http://identity:8001/v1/users",
    "https://user:pw@example.com/",
    "ftp://example.com/",
];

#[tokio::test]
async fn a_bad_url_is_refused_at_create_and_update() {
    let memory = Arc::new(Memory::default());
    let service = WebhookService::new(memory.clone());
    let tenant = Uuid::new_v4();
    let create = |url: &str| CreateWebhookCommand {
        url: url.into(),
        events: vec!["*".into()],
        description: None,
    };

    for url in BAD_URLS {
        let refused = service.create(tenant, create(url)).await;
        assert!(matches!(refused, Err(AppError::Validation(_))), "{url}: {refused:?}");
    }
    assert!(memory.webhooks.lock().unwrap().is_empty());

    let saved = service.create(tenant, create("https://example.com/hook")).await.unwrap();
    for url in BAD_URLS {
        let update = UpdateWebhookCommand {
            url: Some(url.into()),
            events: None,
            status: None,
            description: None,
        };
        let refused = service.update(tenant, saved.id, update).await;
        assert!(matches!(refused, Err(AppError::Validation(_))), "{url}: {refused:?}");
    }
    assert_eq!(memory.webhooks.lock().unwrap()[0].url, "https://example.com/hook");
}
