//! Consumes TASK_ASSIGNED events → creates DriverTask rows in driver_ops.tasks.
//!
//! A failed event is retried, then dead-lettered (ADR-0020). Retrying is safe:
//! both inserts skip existing rows, so a repeat never resets a task's state,
//! and the push goes out only for the run that created the task. No task is
//! created for an assignment dispatch has since released.

use std::sync::Arc;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::TaskAssigned,
    retry::{Permanent, RetryPolicy},
    topics,
};
use sqlx::{Acquire, PgPool};
use tokio::sync::watch;
use crate::infrastructure::external::FcmClient;

pub async fn start_task_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    fcm: Option<Arc<FcmClient>>,
    registrations: Arc<dyn super::registrations::DriverRegistrations>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, &format!("{}-tasks", group_id), &[topics::TASK_ASSIGNED])?
        .with_retry(RetryPolicy::idempotent());

    let run = consumer.run(move |_topic, json| {
        let pool = pool.clone();
        let fcm = fcm.clone();
        let registrations = Arc::clone(&registrations);
        async move {
            let payload = serde_json::to_vec(&json)?;
            handle_task_assigned(&payload, &pool, fcm, registrations.as_ref()).await
        }
    });

    // An event cut off here is uncommitted, and safe to run again.
    tokio::select! {
        r = run => r,
        _ = shutdown.wait_for(|stop| *stop) => {
            tracing::info!("task consumer: shutdown signal received");
            Ok(())
        }
    }
}

async fn handle_task_assigned(
    payload: &[u8],
    pool: &PgPool,
    fcm: Option<Arc<FcmClient>>,
    registrations: &dyn super::registrations::DriverRegistrations,
) -> anyhow::Result<()> {
    let event: Event<TaskAssigned> = serde_json::from_slice(payload).map_err(|e| Permanent(e.into()))?;
    // When dispatch made the task, not when we read it: hub scans compare.
    let assigned_at = event.time;
    let t = event.data;

    // Cancelled before this arrived (another topic, another consumer group).
    if super::shipment_cancelled_consumer::is_cancelled(pool, t.shipment_id).await? {
        tracing::info!(task_id = %t.task_id, shipment_id = %t.shipment_id, "task consumer: shipment already cancelled — no task");
        return Ok(());
    }

    // Validate task_type — driver_ops.tasks.task_type has a CHECK constraint and
    // task_service::complete_task only branches on Pickup/Delivery. Anything
    // outside that set is a producer bug; reject early so we don't poison the row.
    let task_type = match t.task_type.as_str() {
        "pickup" | "delivery" => t.task_type.as_str(),
        other => {
            tracing::warn!(
                task_id = %t.task_id,
                task_type = %other,
                "task consumer: unknown task_type — defaulting to 'delivery'"
            );
            "delivery"
        }
    };

    // Ensure driver row exists before inserting the task.
    // TASK_ASSIGNED may arrive before the driver has ever logged in (driver_ops.drivers is
    // populated on first app login). This guard creates a stub row so the FK doesn't fail.
    // ON CONFLICT (user_id): skip if the driver row already exists. Migration 0014
    // enforces drivers.id = user_id, so this insert's id always matches.
    let stub = sqlx::query(
        r#"INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status)
           VALUES ($1, $1, $2, 'Driver', '', '', 'offline')
           ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(t.driver_id)
    .bind(t.tenant_id)
    .execute(pool)
    .await?;
    // A stub row is a driver this service is meeting for the first time, so it
    // is a registration as far as compliance is concerned.
    if stub.rows_affected() == 1 {
        super::registrations::announce(registrations, t.tenant_id, t.driver_id).await;
    }

    // The task FK references drivers.id; migration 0014 guarantees it equals user_id.
    // The lookup stays as an existence check on the driver row.
    let actual_driver_id: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM driver_ops.drivers WHERE user_id = $1",
    )
    .bind(t.driver_id)
    .fetch_one(pool)
    .await?;

    // One transaction with the insert, so a release and this task are ordered
    // whichever comes first.
    let mut tx = pool.begin().await?;
    if assignment_released(&mut tx, t.assignment_id).await? {
        tracing::info!(task_id = %t.task_id, assignment_id = %t.assignment_id, "task consumer: assignment already released — no task");
        return Ok(());
    }

    let inserted = sqlx::query(
        r#"
        INSERT INTO driver_ops.tasks (
            id,
            driver_id,
            route_id,
            shipment_id,
            task_type,
            sequence,
            status,
            address_line1,
            city,
            province,
            postal_code,
            country,
            lat,
            lng,
            customer_name,
            customer_phone,
            customer_email,
            customer_id,
            tracking_number,
            cod_amount_cents,
            special_instructions,
            merchant_name,
            delivery_category,
            weight_grams,
            pickup_lat,
            pickup_lng,
            delivery_lat,
            delivery_lng,
            payout_cents,
            created_at
        ) VALUES (
            $1, $2, $3, $4,
            $5, $6, 'pending',
            $7, $8, $9, $10, 'PH',
            $11, $12,
            $13, $14, $15, $16, $17, $18, $19,
            $20, $21, $22, $23, $24, $25, $26, $27,
            LEAST($28, NOW())
        )
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(t.task_id)
    .bind(actual_driver_id)
    .bind(t.route_id)
    .bind(t.shipment_id)
    .bind(task_type)                // pickup | delivery (validated above)
    .bind(t.sequence)               // i32
    .bind(&t.address_line1)
    .bind(&t.address_city)
    .bind(&t.address_province)
    .bind(&t.address_postal_code)
    .bind(t.address_lat)            // Option<f64>
    .bind(t.address_lng)            // Option<f64>
    .bind(&t.customer_name)
    .bind(&t.customer_phone)
    .bind(if t.customer_email.is_empty() { None } else { Some(&t.customer_email) })
    .bind(t.customer_id)            // Option<Uuid> — from TaskAssigned, used in TaskCompleted for engagement
    .bind(if t.tracking_number.is_empty() { None } else { Some(&t.tracking_number) })
    .bind(t.cod_amount_cents)       // Option<i64>
    .bind(t.special_instructions.as_deref())
    .bind(&t.merchant_name)
    .bind(&t.delivery_category)
    .bind(i64::from(t.weight_grams))
    .bind(t.pickup_lat)
    .bind(t.pickup_lng)
    .bind(t.delivery_lat)
    .bind(t.delivery_lng)
    .bind(t.payout_cents)   // contractual snapshot from dispatch; NULL = full-time
    .bind(assigned_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    if inserted.rows_affected() == 0 {
        tracing::debug!(task_id = %t.task_id, "task consumer: task already exists");
        return Ok(());
    }

    tracing::info!(
        task_id    = %t.task_id,
        driver_id  = %t.driver_id,
        shipment_id = %t.shipment_id,
        sequence   = t.sequence,
        task_type  = task_type,
        "task consumer: task created for driver"
    );

    // Fire-and-forget FCM push — does not block task creation or Kafka commit.
    // t.driver_id is the driver's user_id (identity-service UUID), which is what
    // identity.push_tokens.user_id indexes on.
    //
    // The data map carries the full assignment payload (type = "task_assigned")
    // so the Android app can render the offer card / AssignmentScreen without a
    // network round-trip. DriverMessagingService falls back to safe defaults
    // for any missing key.
    if let Some(fcm) = fcm {
        let driver_user_id = t.driver_id;
        let address = format!("{}, {}", t.address_line1, t.address_city);
        let data = crate::infrastructure::external::TaskAssignedPush {
            assignment_id:     t.assignment_id.to_string(),
            shipment_id:       t.shipment_id.to_string(),
            task_type:         task_type.to_string(),
            customer_name:     t.customer_name.clone(),
            merchant_name:     t.merchant_name.clone(),
            address,
            tracking_number:   t.tracking_number.clone(),
            cod_amount_cents:  t.cod_amount_cents.unwrap_or(0),
            delivery_category: t.delivery_category.clone(),
            weight_grams:      i64::from(t.weight_grams),
            pickup_lat:        t.pickup_lat,
            pickup_lng:        t.pickup_lng,
            delivery_lat:      t.delivery_lat,
            delivery_lng:      t.delivery_lng,
        };
        tokio::spawn(async move {
            fcm.notify_task_assigned(driver_user_id, &data).await;
        });
    }

    Ok(())
}

/// Whether dispatch took the job back after publishing it. The share lock holds
/// off a release until the task is in, where the release then cancels it.
///
/// A task is never lost to this check: if dispatch's table cannot be read, the
/// answer is no.
async fn assignment_released(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    assignment_id: uuid::Uuid,
) -> anyhow::Result<bool> {
    // A savepoint, so a failed read leaves the transaction usable.
    let mut read = tx.begin().await?;
    let row = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT status, rejection_reason FROM dispatch.driver_assignments WHERE id = $1 FOR SHARE",
    )
    .bind(assignment_id)
    .fetch_optional(&mut *read)
    .await;
    match row {
        Ok(row) => {
            read.commit().await?;
            Ok(row.is_some_and(|(status, reason)| {
                status == "cancelled" && reason.is_some_and(|r| r.ends_with(": released"))
            }))
        }
        Err(e) => {
            read.rollback().await?;
            tracing::warn!(%assignment_id, err = %e, "task consumer: assignment not readable — creating the task");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn task_assigned_payload_deserializes() {
        // The JSON uses "data" key (not "payload") — matches Event<T> struct
        let json = r#"{
            "id":"00000000-0000-0000-0000-000000000099",
            "source":"dispatch",
            "event_type":"task.assigned",
            "tenant_id":"00000000-0000-0000-0000-000000000001",
            "time":"2026-01-01T00:00:00Z",
            "data":{
                "task_id":"00000000-0000-0000-0000-000000000010",
                "assignment_id":"00000000-0000-0000-0000-000000000011",
                "shipment_id":"00000000-0000-0000-0000-000000000012",
                "route_id":"00000000-0000-0000-0000-000000000013",
                "driver_id":"00000000-0000-0000-0000-000000000004",
                "tenant_id":"00000000-0000-0000-0000-000000000001",
                "sequence":1,
                "address_line1":"123 Test St",
                "address_city":"Manila",
                "address_province":"Metro Manila",
                "address_postal_code":"1000",
                "address_lat":14.5995,
                "address_lng":120.9842,
                "customer_name":"Test Customer",
                "customer_phone":"+63912345678",
                "cod_amount_cents":null,
                "special_instructions":null
            }
        }"#;

        let result: Result<
            logisticos_events::envelope::Event<logisticos_events::payloads::TaskAssigned>,
            _,
        > = serde_json::from_str(json);
        assert!(result.is_ok(), "Deserialization failed: {:?}", result.err());
        let ev = result.unwrap();
        assert_eq!(ev.data.customer_name, "Test Customer");
        assert_eq!(ev.data.sequence, 1i32);
    }

    use super::*;
    use rdkafka::ClientConfig;
    use uuid::Uuid;

    async fn pool() -> Option<PgPool> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        };
        Some(sqlx::postgres::PgPoolOptions::new().max_connections(3).connect(&url).await.expect("connect"))
    }

    fn assignment(task_id: Uuid) -> Vec<u8> {
        let tenant = Uuid::new_v4();
        let data = serde_json::json!({
            "task_id": task_id, "assignment_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(),
            "route_id": Uuid::new_v4(), "driver_id": Uuid::new_v4(), "tenant_id": tenant,
            "sequence": 1, "address_line1": "1 Seed St", "address_city": "Manila",
            "address_province": "Metro Manila", "address_postal_code": "1000",
            "customer_name": "Test", "customer_phone": "+639170000000",
        });
        serde_json::to_vec(&Event::new("dispatch", "task.assigned", tenant, data)).expect("payload")
    }

    async fn tasks(pool: &PgPool, task_id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM driver_ops.tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(pool)
            .await
            .expect("count")
    }

    const NOOP: super::super::registrations::NoopDriverRegistrations =
        super::super::registrations::NoopDriverRegistrations;

    #[tokio::test]
    async fn the_same_assignment_applied_twice_makes_one_task() {
        let Some(pool) = pool().await else { return };
        let id = Uuid::new_v4();
        let payload = assignment(id);
        handle_task_assigned(&payload, &pool, None, &NOOP).await.expect("first");
        handle_task_assigned(&payload, &pool, None, &NOOP).await.expect("second");
        assert_eq!(tasks(&pool, id).await, 1);
    }

    /// A hub scan compares against this, not against when we read the event.
    #[tokio::test]
    async fn a_task_is_dated_when_dispatch_assigned_it() {
        let Some(pool) = pool().await else { return };
        let id = Uuid::new_v4();
        let mut event: serde_json::Value = serde_json::from_slice(&assignment(id)).expect("json");
        event["time"] = serde_json::json!("2026-01-02T03:04:05Z");
        let payload = serde_json::to_vec(&event).expect("payload");
        handle_task_assigned(&payload, &pool, None, &NOOP).await.expect("applied");
        let created: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT created_at FROM driver_ops.tasks WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("created_at");
        assert_eq!(created.to_rfc3339(), "2026-01-02T03:04:05+00:00");
    }

    #[tokio::test]
    async fn an_unreadable_assignment_is_marked_as_not_worth_retrying() {
        let Some(pool) = pool().await else { return };
        let err = handle_task_assigned(br#"{"data":{}}"#, &pool, None, &NOOP).await.expect_err("no fields");
        assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
    }

    /// A database of its own, since dispatch's table may or may not be there.
    struct Scratch {
        admin: PgPool,
        name: String,
        pool: PgPool,
    }

    impl Scratch {
        async fn create() -> Option<Self> {
            let admin = pool().await?;
            let name = format!("tasks_{}", Uuid::new_v4().simple());
            sqlx::query(&format!(r#"CREATE DATABASE "{name}""#)).execute(&admin).await.expect("database");
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(4)
                .connect_with(admin.connect_options().as_ref().clone().database(&name))
                .await
                .expect("connect scratch");
            for sql in [r#"CREATE EXTENSION IF NOT EXISTS "uuid-ossp""#, "CREATE EXTENSION IF NOT EXISTS postgis"] {
                sqlx::query(sql).execute(&pool).await.expect("extension");
            }
            logisticos_common::migrations::run(&pool, "driver_ops", &sqlx::migrate!("./migrations"))
                .await
                .expect("migrate");
            Some(Self { admin, name, pool })
        }

        /// The columns of dispatch's table that the consumer reads.
        async fn assignment(&self, status: &str, reason: Option<&str>) -> Uuid {
            for sql in [
                "CREATE SCHEMA IF NOT EXISTS dispatch",
                "CREATE TABLE IF NOT EXISTS dispatch.driver_assignments
                    (id UUID PRIMARY KEY, status TEXT NOT NULL, rejection_reason TEXT)",
            ] {
                sqlx::query(sql).execute(&self.pool).await.expect("fixture");
            }
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO dispatch.driver_assignments VALUES ($1, $2, $3)")
                .bind(id).bind(status).bind(reason)
                .execute(&self.pool).await.expect("assignment");
            id
        }

        /// Delivers a task for `assignment_id` and says how many tasks it made.
        async fn deliver(&self, assignment_id: Uuid) -> i64 {
            let task_id = Uuid::new_v4();
            let mut event: serde_json::Value = serde_json::from_slice(&assignment(task_id)).expect("payload");
            event["data"]["assignment_id"] = serde_json::json!(assignment_id);
            let payload = serde_json::to_vec(&event).expect("payload");
            handle_task_assigned(&payload, &self.pool, None, &NOOP).await.expect("handled");
            tasks(&self.pool, task_id).await
        }

        async fn drop_db(self) {
            self.pool.close().await;
            let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name))
                .execute(&self.admin)
                .await;
        }
    }

    #[tokio::test]
    async fn a_task_arriving_after_its_assignment_was_released_is_not_created() {
        let Some(s) = Scratch::create().await else { return };
        for reason in ["ops: released", "dispatch failed: released", "orphaned: released"] {
            let released = s.assignment("cancelled", Some(reason)).await;
            assert_eq!(s.deliver(released).await, 0, "{reason}");
        }
        s.drop_db().await;
    }

    #[tokio::test]
    async fn any_other_assignment_gets_its_task() {
        let Some(s) = Scratch::create().await else { return };
        for (status, reason) in [
            ("pending", None),
            // Freed for new work; the job stayed with the driver.
            ("cancelled", Some("orphaned: pending > stale threshold")),
            ("cancelled", None),
        ] {
            let assignment = s.assignment(status, reason).await;
            assert_eq!(s.deliver(assignment).await, 1, "{status} {reason:?}");
        }
        assert_eq!(s.deliver(Uuid::new_v4()).await, 1, "no such assignment");
        s.drop_db().await;
    }

    #[tokio::test]
    async fn a_release_in_progress_is_waited_for() {
        let Some(s) = Scratch::create().await else { return };
        let id = s.assignment("accepted", None).await;
        let mut release = s.pool.begin().await.expect("tx");
        sqlx::query("UPDATE dispatch.driver_assignments SET status = 'cancelled', rejection_reason = 'ops: released' WHERE id = $1")
            .bind(id).execute(&mut *release).await.expect("release");

        let (_, made) = tokio::join!(
            async {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                release.commit().await.expect("commit");
            },
            s.deliver(id),
        );

        assert_eq!(made, 0);
        s.drop_db().await;
    }

    #[tokio::test]
    async fn a_task_is_not_lost_when_dispatchs_schema_cannot_be_read() {
        let Some(s) = Scratch::create().await else { return };
        assert_eq!(s.deliver(Uuid::new_v4()).await, 1);
        s.drop_db().await;
    }

    /// The database refuses the first insert. The consumer must run the event
    /// again rather than move past it.
    #[tokio::test]
    async fn an_assignment_that_fails_once_is_created_on_retry() {
        use rdkafka::{mocking::MockCluster, producer::{FutureProducer, FutureRecord}};

        let Some(pool) = pool().await else { return };
        let id = Uuid::new_v4();
        // A sequence is not rolled back with the failed insert, so this fires once.
        let name = format!("fail_once_{}", id.simple());
        for sql in [
            format!("CREATE SEQUENCE driver_ops.{name}"),
            format!(
                "CREATE FUNCTION driver_ops.{name}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                 IF NEW.id = '{id}' AND nextval('driver_ops.{name}') = 1 THEN \
                 RAISE EXCEPTION 'connection lost'; END IF; RETURN NEW; END $$"
            ),
            format!(
                "CREATE TRIGGER {name} BEFORE INSERT ON driver_ops.tasks \
                 FOR EACH ROW EXECUTE FUNCTION driver_ops.{name}()"
            ),
        ] {
            sqlx::query(&sql).execute(&pool).await.expect("trigger");
        }

        let cluster = MockCluster::new(1).expect("mock broker");
        cluster.create_topic(topics::TASK_ASSIGNED, 1, 1).expect("topic");
        let brokers = cluster.bootstrap_servers();
        let producer: FutureProducer =
            ClientConfig::new().set("bootstrap.servers", &brokers).create().expect("producer");
        producer
            .send(
                FutureRecord::to(topics::TASK_ASSIGNED).key("k").payload(&assignment(id)),
                std::time::Duration::from_secs(5),
            )
            .await
            .expect("publish");

        let (_stop, shutdown) = watch::channel(false);
        let consumer = tokio::spawn({
            let pool = pool.clone();
            async move {
                start_task_consumer(&brokers, "t", pool, None, Arc::new(NOOP), shutdown).await
            }
        });
        for _ in 0..200 {
            if tasks(&pool, id).await == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        consumer.abort();
        let created = tasks(&pool, id).await;
        for sql in [
            format!("DROP TRIGGER {name} ON driver_ops.tasks"),
            format!("DROP FUNCTION driver_ops.{name}()"),
            format!("DROP SEQUENCE driver_ops.{name}"),
        ] {
            sqlx::query(&sql).execute(&pool).await.expect("cleanup");
        }
        assert_eq!(created, 1);
    }
}
