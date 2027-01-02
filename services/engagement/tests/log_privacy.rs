//! No code, phone number or email address reaches the logs.

mod support;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use support::{capture_logs, lines_with, logs};

use logisticos_engagement::api::http::webhook::{webhook_router, WebhookState};
use logisticos_engagement::application::services::event_consumer::{notify_for_event, EngagementPublisher};
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::infrastructure::channels::{log_adapter::LogChannelAdapter, ChannelAdapter};
use logisticos_engagement::infrastructure::db::consent::ConsentDb;
use logisticos_engagement::infrastructure::db::NotificationDb;
use logisticos_events::topics::OTP_REQUESTED;

/// Answers the way Twilio refuses a number: by quoting it.
struct Refusing;

#[async_trait]
impl ChannelAdapter for Refusing {
    async fn send(&self, to: &str, _: &str, _: Option<&str>, _: Option<&Value>) -> Result<String, String> {
        Err(format!(r#"{{"code":21211,"message":"The 'To' number {to} is not valid."}}"#))
    }
}

struct Discard;

#[async_trait]
impl EngagementPublisher for Discard {
    async fn publish(&self, _: &str, _: &str, _: &[u8]) -> anyhow::Result<()> {
        Ok(())
    }
}

/// A pool that never connects.
fn no_database() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool")
}

fn service(adapter: Arc<dyn ChannelAdapter>) -> NotificationService {
    NotificationService::new(adapter.clone(), adapter.clone(), adapter.clone(), adapter.clone(), adapter)
}

async fn send_code(adapter: Arc<dyn ChannelAdapter>, phone: &str, email: &str, code: &str) {
    let event = json!({
        "tenant_id": uuid::Uuid::nil(),
        "data": { "email": email, "phone_number": phone, "otp_code": code },
    });
    notify_for_event(OTP_REQUESTED, &event, &NotificationDb::new(no_database()), &service(adapter)).await;
}

/// The stand-in for a channel without credentials used to print the message.
#[tokio::test]
async fn a_sign_in_code_that_is_not_really_sent_is_not_logged_either() {
    capture_logs();
    let adapter = Arc::new(LogChannelAdapter::new("test"));
    send_code(adapter.clone(), "+639170000101", "", "482913").await;
    send_code(adapter, "", "ana.reyes@example.com", "482914").await;

    let logs = logs();
    assert!(logs.contains("LogChannelAdapter") && logs.contains("Notification sent"), "nothing was sent:\n{logs}");
    assert!(logs.contains("***0101") && logs.contains("a***@example.com"), "{logs}");
    for secret in ["482913", "482914", "639170000101", "ana.reyes"] {
        assert_eq!(lines_with(secret), Vec::<String>::new(), "{secret}");
    }
}

#[tokio::test]
async fn a_provider_that_quotes_the_number_does_not_get_it_logged() {
    capture_logs();
    send_code(Arc::new(Refusing), "+639170000202", "", "482915").await;

    assert!(!lines_with("21211").is_empty(), "the provider's reason is worth keeping:\n{}", logs());
    assert_eq!(lines_with("639170000202"), Vec::<String>::new());
}

/// Meta's message id is the sender's number in base64, so it stays out too.
#[tokio::test]
async fn an_inbound_whatsapp_message_and_a_receipt_do_not_name_the_sender() {
    capture_logs();
    let app = webhook_router(WebhookState {
        app_secret: String::new(),
        verify_token: String::new(),
        twilio_token: String::new(),
        publisher: Arc::new(Discard),
        db: Arc::new(NotificationDb::new(no_database())),
        consents: ConsentDb::new(no_database()),
        whatsapp: Arc::new(Refusing),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/v1/webhooks/whatsapp", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    let body = json!({ "entry": [{ "changes": [{ "field": "messages", "value": {
        "messages": [{ "id": "wamid.INBOUND303", "from": "639170000303", "type": "text", "text": { "body": "hi" } }],
        "statuses": [{ "id": "wamid.RECEIPT303", "status": "delivered" }],
    } }] }] });
    let status = reqwest::Client::new().post(url).body(body.to_string()).send().await.expect("response").status();

    assert_eq!(status.as_u16(), 200);
    let logs = logs();
    assert!(logs.contains("WhatsApp inbound") && logs.contains("DB lookup failed for receipt"), "{logs}");
    for private in ["639170000303", "wamid."] {
        assert_eq!(lines_with(private), Vec::<String>::new(), "{private}");
    }
}
