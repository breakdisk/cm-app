//! Template variables are data, never markup: escaped in HTML email bodies,
//! left as typed everywhere else, and substituted in one pass so that a value
//! is never read as part of the template.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_engagement::api::http::inbox::entry_for;
use logisticos_engagement::application::services::event_consumer::notify_for_event;
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::domain::entities::notification::NotificationPriority;
use logisticos_engagement::domain::entities::template::{NotificationChannel, NotificationTemplate, TemplatePurpose};
use logisticos_engagement::infrastructure::channels::ChannelAdapter;
use logisticos_engagement::infrastructure::db::NotificationDb;
use logisticos_events::topics;

fn template(channel: NotificationChannel, subject: Option<&str>, body: &str, variables: &[&str]) -> NotificationTemplate {
    NotificationTemplate {
        id:          Uuid::new_v4(),
        tenant_id:   None,
        template_id: "t".into(),
        channel,
        language:    "en".into(),
        subject:     subject.map(str::to_owned),
        body:        body.into(),
        variables:   variables.iter().map(|v| (*v).to_owned()).collect(),
        is_active:   true,
        purpose:     TemplatePurpose::Order,
    }
}

fn subject_for(channel: NotificationChannel, subject: &str, vars: &Value) -> String {
    NotificationService::build_from_template(
        &template(channel, Some(subject), "body", &[]),
        Uuid::new_v4(),
        Uuid::new_v4(),
        "someone".into(),
        vars,
        NotificationPriority::Normal,
    )
    .expect("builds")
    .subject
    .expect("has a subject")
}

// ---------------------------------------------------------------------------
// Bodies
// ---------------------------------------------------------------------------

#[test]
fn markup_in_a_value_is_text_in_an_email_body() {
    let tpl = template(NotificationChannel::Email, None, "<p>Hi {{customer_name}}</p>", &["customer_name"]);

    let body = tpl.render(&json!({ "customer_name": r#"<a href="x">O'Neil & co</a>"# })).unwrap();

    assert_eq!(body, "<p>Hi &lt;a href=&quot;x&quot;&gt;O&#39;Neil &amp; co&lt;/a&gt;</p>");
}

#[test]
fn a_value_that_looks_like_a_placeholder_is_not_expanded() {
    for channel in [NotificationChannel::Email, NotificationChannel::Sms] {
        let tpl = template(channel, None, "{{customer_name}} / {{otp_code}}", &["customer_name", "otp_code"]);

        let body = tpl
            .render(&json!({ "customer_name": "{{otp_code}}", "otp_code": "123456" }))
            .unwrap();

        assert_eq!(body, "{{otp_code}} / 123456", "{channel:?}");
    }
}

#[test]
fn channels_that_are_not_html_get_values_as_typed() {
    let raw = "Tom & Jerry <Unit 4> \"rear\"";
    for channel in [NotificationChannel::Sms, NotificationChannel::WhatsApp, NotificationChannel::Push] {
        let tpl = template(channel, None, "Reason: {{failed_reason}}", &["failed_reason"]);

        let body = tpl.render(&json!({ "failed_reason": raw })).unwrap();

        assert_eq!(body, format!("Reason: {raw}"), "{channel:?}");
    }
}

#[test]
fn a_link_with_a_query_string_stays_a_link() {
    let tpl = template(NotificationChannel::Email, None, r#"<a href="{{tracking_url}}">Track</a>"#, &["tracking_url"]);

    let body = tpl
        .render(&json!({ "tracking_url": "https://track.example/a?x=1&y=2" }))
        .unwrap();

    // `&amp;` is how an ampersand is written inside an attribute; the mail
    // client follows the link with a bare `&`.
    assert_eq!(body, r#"<a href="https://track.example/a?x=1&amp;y=2">Track</a>"#);
}

#[test]
fn braces_around_a_placeholder_and_unknown_placeholders_are_kept() {
    let tpl = template(NotificationChannel::Sms, None, "{{{name}}} {{other}} {{name}} {{", &["name"]);

    let body = tpl.render(&json!({ "name": "Ana" })).unwrap();

    assert_eq!(body, "{Ana} {{other}} Ana {{");
}

#[test]
fn the_campaign_inbox_reads_an_escaped_email_as_it_was_typed() {
    let tpl = template(NotificationChannel::Email, None, "<p>Hi {{name}}</p>", &["name"]);
    let body = tpl.render(&json!({ "name": "<b> & 'co'" })).unwrap();

    let (_, inbox_body) = entry_for(None, "Campaign", &body);

    assert_eq!(inbox_body, "Hi <b> & 'co'");
}

// ---------------------------------------------------------------------------
// Subjects
// ---------------------------------------------------------------------------

#[test]
fn a_subject_is_plain_text_on_one_line() {
    let subject = subject_for(
        NotificationChannel::Email,
        "Welcome,\n {{business_name}}!",
        &json!({ "business_name": "Ben & <Sons>\r\nBcc: x@example.com" }),
    );

    assert_eq!(subject, "Welcome, Ben & <Sons>Bcc: x@example.com!");
}

#[test]
fn a_value_in_a_subject_is_not_expanded() {
    let subject = subject_for(
        NotificationChannel::Email,
        "{{a}} {{b}}",
        &json!({ "a": "{{b}}", "b": "{{a}}" }),
    );

    assert_eq!(subject, "{{b}} {{a}}");
}

// ---------------------------------------------------------------------------
// Through the Kafka consumer, which builds its templates inline
// ---------------------------------------------------------------------------

/// Records `(subject, body)` of every send.
#[derive(Default)]
struct Channel {
    sent: Mutex<Vec<(Option<String>, String)>>,
}

#[async_trait]
impl ChannelAdapter for Channel {
    async fn send(
        &self, _r: &str, body: &str, subject: Option<&str>, _d: Option<&Value>,
    ) -> Result<String, String> {
        self.sent.lock().unwrap().push((subject.map(str::to_owned), body.into()));
        Ok("provider-id".into())
    }
}

/// Delivers one event and returns what went to (sms, email). The database never
/// answers, which the consumer tolerates.
async fn deliver(topic: &str, event: Value) -> (Vec<(Option<String>, String)>, Vec<(Option<String>, String)>) {
    let (sms, email) = (Arc::new(Channel::default()), Arc::new(Channel::default()));
    let svc = NotificationService::new(
        Arc::new(Channel::default()),
        sms.clone(),
        email.clone(),
        Arc::new(Channel::default()),
        Arc::new(Channel::default()),
    );
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");

    notify_for_event(topic, &event, &NotificationDb::new(pool), &svc).await;

    let sms = sms.sent.lock().unwrap().clone();
    let email = email.sent.lock().unwrap().clone();
    (sms, email)
}

#[tokio::test]
async fn a_merchant_name_reaches_the_welcome_email_as_text() {
    let (_, email) = deliver(
        topics::TENANT_FINALIZED,
        json!({
            "tenant_id":   Uuid::new_v4(),
            "owner_email": "owner@example.com",
            "name":        "<img src=x> {{merchant_portal_url}}",
        }),
    )
    .await;

    let (subject, body) = email.first().expect("a welcome email");
    assert_eq!(
        subject.as_deref(),
        Some("Welcome to CargoMarket, <img src=x> {{merchant_portal_url}}!"),
    );
    assert!(
        body.contains("account for &lt;img src=x&gt; {{merchant_portal_url}} is now active"),
        "{body}",
    );
}

#[tokio::test]
async fn a_failure_reason_reaches_the_sms_as_typed() {
    let (sms, _) = deliver(
        topics::DELIVERY_FAILED,
        json!({
            "tenant_id":      Uuid::new_v4(),
            "shipment_id":    Uuid::new_v4(),
            "customer_phone": "+639171234567",
            "reason":         "Gate shut & dog <loose>",
        }),
    )
    .await;

    let (_, body) = sms.first().expect("a text");
    assert!(body.contains("Reason: Gate shut & dog <loose>\n"), "{body}");
}
