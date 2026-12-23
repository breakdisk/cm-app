//! An event that arrives twice is handled once (`repeats::handle_once`).
//! Needs Postgres: skipped locally without DATABASE_URL, fatal in CI.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_engagement::application::services::repeats::handle_once;
use logisticos_engagement::infrastructure::db::NotificationDb;

const TOPIC: &str = "test.repeats.a";
const OTHER_TOPIC: &str = "test.repeats.b";

async fn database() -> Option<(sqlx::PgPool, NotificationDb)> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO engagement, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");

    // As in vendor_alert.rs: CI migrates with sqlx-cli first, and
    // engagement's 0001 cannot be run a second time.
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

fn event(id: Uuid) -> Value {
    json!({ "id": id, "data": {} })
}

/// Delivers `payload` and counts it in `sent` if it was handled.
async fn deliver(db: &NotificationDb, topic: &str, payload: &Value, sent: &AtomicUsize) {
    handle_once(db, topic, payload, async {
        sent.fetch_add(1, Ordering::SeqCst);
    })
    .await;
}

#[tokio::test]
async fn the_same_event_twice_is_sent_once() {
    let Some((_, db)) = database().await else { return };
    let (sent, e) = (AtomicUsize::new(0), event(Uuid::new_v4()));
    deliver(&db, TOPIC, &e, &sent).await;
    deliver(&db, TOPIC, &e, &sent).await;
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_same_id_on_another_topic_is_sent() {
    let Some((_, db)) = database().await else { return };
    let (sent, e) = (AtomicUsize::new(0), event(Uuid::new_v4()));
    deliver(&db, TOPIC, &e, &sent).await;
    deliver(&db, OTHER_TOPIC, &e, &sent).await;
    assert_eq!(sent.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn two_different_ids_are_both_sent() {
    let Some((_, db)) = database().await else { return };
    let sent = AtomicUsize::new(0);
    deliver(&db, TOPIC, &event(Uuid::new_v4()), &sent).await;
    deliver(&db, TOPIC, &event(Uuid::new_v4()), &sent).await;
    assert_eq!(sent.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_event_without_a_usable_id_is_sent_every_time() {
    let Some((_, db)) = database().await else { return };
    for e in [json!({ "data": {} }), json!({ "id": "order-7" }), event(Uuid::nil())] {
        let sent = AtomicUsize::new(0);
        deliver(&db, TOPIC, &e, &sent).await;
        deliver(&db, TOPIC, &e, &sent).await;
        assert_eq!(sent.load(Ordering::SeqCst), 2, "{e}");
    }
}

#[tokio::test]
async fn a_failing_lookup_still_sends() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let db = NotificationDb::new(pool);
    let (sent, e) = (AtomicUsize::new(0), event(Uuid::new_v4()));
    deliver(&db, TOPIC, &e, &sent).await;
    deliver(&db, TOPIC, &e, &sent).await;
    assert_eq!(sent.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn old_rows_are_pruned_and_recent_ones_kept() {
    let Some((pool, db)) = database().await else { return };
    let (old, recent) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, age_days) in [(old, 31), (recent, 29)] {
        sqlx::query(
            "INSERT INTO engagement.processed_events (topic, event_id, processed_at)
             VALUES ($1, $2, NOW() - make_interval(days => $3))",
        )
        .bind(TOPIC).bind(id).bind(age_days)
        .execute(&pool).await.expect("insert");
    }

    db.prune_processed().await.expect("prune");

    assert!(!db.was_processed(TOPIC, old).await.expect("lookup"));
    assert!(db.was_processed(TOPIC, recent).await.expect("lookup"));
}
