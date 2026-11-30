//! A store is texted about its own new order (ADR-0017 tier 2), end to end
//! through `notify_for_event`: payload in, channel sends out.
//!
//! Most of these hand the consumer a database that does not answer. That is
//! deliberate: a text must still go out when the audit table is down. The
//! at-most-once rule needs a real Postgres and is skipped locally without
//! DATABASE_URL, fatal in CI.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_engagement::application::services::event_consumer::notify_for_event;
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::infrastructure::channels::ChannelAdapter;
use logisticos_engagement::infrastructure::db::NotificationDb;
use logisticos_events::topics::OMNIDELIV_VENDOR_LEG_RECEIVED;

const PHONE: &str = "+639171234567";

/// Records what it was asked to send; fails the first `fail_first` sends.
struct Channel {
    sent:       Mutex<Vec<(String, String)>>,
    fail_first: Mutex<u32>,
}

impl Channel {
    fn new() -> Arc<Self> {
        Self::failing_first(0)
    }
    fn failing_first(n: u32) -> Arc<Self> {
        Arc::new(Self { sent: Mutex::new(vec![]), fail_first: Mutex::new(n) })
    }
    fn sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChannelAdapter for Channel {
    async fn send(
        &self, recipient: &str, body: &str, _s: Option<&str>, _d: Option<&Value>,
    ) -> Result<String, String> {
        {
            let mut left = self.fail_first.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err("provider down".into());
            }
        }
        self.sent.lock().unwrap().push((recipient.into(), body.into()));
        Ok("provider-id".into())
    }
}

struct Rig {
    whatsapp: Arc<Channel>,
    sms:      Arc<Channel>,
    email:    Arc<Channel>,
    push:     Arc<Channel>,
    svc:      NotificationService,
}

fn rig_with(whatsapp: Arc<Channel>) -> Rig {
    let (sms, email, push) = (Channel::new(), Channel::new(), Channel::new());
    let svc = NotificationService::new(
        whatsapp.clone(), sms.clone(), email.clone(), push.clone(), Channel::new(),
    );
    Rig { whatsapp, sms, email, push, svc }
}

fn rig() -> Rig {
    rig_with(Channel::new())
}

/// A pool that never connects.
fn no_database() -> NotificationDb {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    NotificationDb::new(pool)
}

/// What omnideliv publishes for a store with a verified phone.
fn received() -> Value {
    json!({
        "tenant_id":              Uuid::new_v4(),
        "vendor_id":              Uuid::new_v4(),
        "order_id":               "0f8fad5b-d9cb-469f-a165-70867728950e",
        "leg_id":                 Uuid::new_v4(),
        "goods_subtotal_cents":   12_500,
        "status":                 "pending",
        "vendor_name":            "Kanto Freestyle",
        "contact_phone":          PHONE,
        "contact_phone_verified": true,
    })
}

async fn deliver(r: &Rig, db: &NotificationDb, event: &Value) {
    notify_for_event(OMNIDELIV_VENDOR_LEG_RECEIVED, event, db, &r.svc).await;
}

async fn assert_silent(event: Value, why: &str) {
    let r = rig();
    deliver(&r, &no_database(), &event).await;
    for c in [&r.whatsapp, &r.sms, &r.email, &r.push] {
        assert!(c.sent().is_empty(), "{why}: sent {:?}", c.sent());
    }
}

#[tokio::test]
async fn a_verified_store_is_reached_by_whatsapp_and_sms_and_nothing_else() {
    let r = rig();
    deliver(&r, &no_database(), &received()).await;

    for c in [&r.whatsapp, &r.sms] {
        let sent = c.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, PHONE);
    }
    assert!(r.email.sent().is_empty());
    // FCM is out of scope, and a vendor id is not a device-token key.
    assert!(r.push.sent().is_empty());
}

#[tokio::test]
async fn the_message_names_the_store_and_the_reference_its_console_shows() {
    let r = rig();
    deliver(&r, &no_database(), &received()).await;

    let body = &r.sms.sent()[0].1;
    assert!(body.contains("Kanto Freestyle"), "{body}");
    assert!(body.contains("#0f8fad5b"), "{body}");
    assert!(!body.contains("{{"), "an unrendered placeholder reached a phone: {body}");
    // Plain ASCII wording: one curly dash turns a 160-character SMS segment
    // into 70 and doubles what every order costs to announce.
    assert!(body.is_ascii() && body.len() <= 160, "{} chars: {body}", body.len());
}

#[tokio::test]
async fn an_unverified_phone_is_never_sent_to() {
    let mut e = received();
    e["contact_phone_verified"] = json!(false);
    assert_silent(e, "explicitly unverified").await;

    let mut e = received();
    e.as_object_mut().unwrap().remove("contact_phone_verified");
    assert_silent(e, "a phone with no verified flag").await;

    let mut e = received();
    e["contact_phone_verified"] = Value::Null;
    assert_silent(e, "a null verified flag").await;
}

#[tokio::test]
async fn a_message_from_before_the_phone_existed_is_dropped_quietly() {
    // What is already on the topic when this ships.
    let old = json!({
        "tenant_id": Uuid::new_v4(), "vendor_id": Uuid::new_v4(),
        "order_id": Uuid::new_v4(), "leg_id": Uuid::new_v4(),
        "goods_subtotal_cents": 12_500, "status": "pending",
    });
    assert_silent(old, "pre-0033 message").await;
}

#[tokio::test]
async fn a_verified_flag_with_no_usable_phone_sends_nothing() {
    for phone in [Value::Null, json!(""), json!("   "), json!("09171234567"), json!("+63;DROP")] {
        let mut e = received();
        e["contact_phone"] = phone.clone();
        assert_silent(e, &format!("phone {phone}")).await;
    }
}

#[tokio::test]
async fn a_leg_that_is_no_longer_waiting_is_not_announced() {
    // Redelivered after the store answered: the status rides on the message.
    for status in ["accepted", "rejected", "ready", "picked_up"] {
        let mut e = received();
        e["status"] = json!(status);
        assert_silent(e, status).await;
    }
}

#[tokio::test]
async fn a_malformed_message_sends_nothing_and_does_not_panic() {
    for (field, bad) in [
        ("leg_id", json!("not-a-uuid")),
        ("vendor_id", Value::Null),
        ("tenant_id", json!(7)),
    ] {
        let mut e = received();
        e[field] = bad;
        assert_silent(e, field).await;
    }
}

#[tokio::test]
async fn a_very_long_store_name_does_not_become_a_very_long_sms() {
    let r = rig();
    let mut e = received();
    e["vendor_name"] = json!("K".repeat(500));
    deliver(&r, &no_database(), &e).await;

    let body = &r.sms.sent()[0].1;
    assert!(body.len() <= 160, "{} chars", body.len());
}

#[tokio::test]
async fn a_message_with_no_store_name_still_reads_as_a_sentence() {
    let r = rig();
    let mut e = received();
    e["vendor_name"] = Value::Null;
    deliver(&r, &no_database(), &e).await;

    assert!(r.sms.sent()[0].1.contains("your store"), "{}", r.sms.sent()[0].1);
}

// ---- against Postgres ------------------------------------------------------

async fn database() -> Option<(sqlx::PgPool, NotificationDb)> {
    let url = match std::env::var("DATABASE_URL") {
        Ok(u) => u,
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        }
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO engagement, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");

    // CI migrates with sqlx-cli before the tests, recording it in `public`.
    // Engagement's 0001 is not re-runnable (and is applied in production, so
    // cannot be edited), so a schema that tool already built is used as it is.
    let built_elsewhere: bool = sqlx::query_scalar(
        "SELECT to_regclass('engagement.notifications') IS NOT NULL
            AND to_regclass('engagement._sqlx_migrations') IS NULL",
    )
    .fetch_one(&pool).await.expect("inspect schema");
    if !built_elsewhere {
        logisticos_common::migrations::run(&pool, "engagement", &sqlx::migrate!("./migrations"))
            .await.expect("migrate");
    }
    Some((pool.clone(), NotificationDb::new(pool)))
}

#[tokio::test]
async fn a_re_alerted_leg_is_texted_once() {
    // The unanswered-leg sweep republishes `leg.received` every minute for six
    // minutes. The console rings each time; the phone must not.
    let Some((pool, db)) = database().await else { return };
    let r = rig();
    let e = received();
    for _ in 0..7 {
        deliver(&r, &db, &e).await;
    }

    assert_eq!(r.whatsapp.sent().len(), 1);
    assert_eq!(r.sms.sent().len(), 1);

    // And it is on the record, filed under the store it went to.
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM engagement.notifications
          WHERE customer_id = $1 AND template_id = 'vendor_order_received' AND status = 'sent'",
    )
    .bind(e["vendor_id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 2);
}

#[tokio::test]
async fn two_legs_for_the_same_store_are_each_announced() {
    let Some((_pool, db)) = database().await else { return };
    let r = rig();
    let first = received();
    let mut second = first.clone();
    second["leg_id"] = json!(Uuid::new_v4());

    deliver(&r, &db, &first).await;
    deliver(&r, &db, &second).await;

    assert_eq!(r.sms.sent().len(), 2);
}

#[tokio::test]
async fn a_failed_channel_is_retried_by_the_next_re_alert_alone() {
    // The re-alert is the retry. WhatsApp failed, so it goes again; SMS already
    // arrived, so it does not.
    let Some((_pool, db)) = database().await else { return };
    let r = rig_with(Channel::failing_first(1));
    let e = received();

    deliver(&r, &db, &e).await;
    assert_eq!((r.whatsapp.sent().len(), r.sms.sent().len()), (0, 1));

    deliver(&r, &db, &e).await;
    deliver(&r, &db, &e).await;
    assert_eq!((r.whatsapp.sent().len(), r.sms.sent().len()), (1, 1));
}
