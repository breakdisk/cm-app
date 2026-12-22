//! A scratch database holding dispatch's and driver-ops' real schemas, as in
//! production where the two share one database.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

// Each test binary uses its own part of this.
#![allow(dead_code)]

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use uuid::Uuid;

pub fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

static MIGRATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct Scratch {
    admin: PgPool,
    name: String,
    pub pool: PgPool,
}

impl Scratch {
    pub async fn create(url: &str) -> Self {
        let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .expect("connect admin");
        let name = format!("rqs_{}", Uuid::new_v4().simple());
        sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
            .execute(&admin)
            .await
            .expect("create scratch database");

        // Migration 0009 runs ALTER ROLE, which is cluster-global.
        let _serial = MIGRATE_LOCK.lock().await;
        // driver-ops first, with public on the path, then dispatch with the
        // service's own search_path.
        let setup = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(base.clone().database(&name).disable_statement_logging())
            .await
            .expect("connect scratch");
        for sql in [
            r#"CREATE EXTENSION IF NOT EXISTS "uuid-ossp""#,
            "CREATE EXTENSION IF NOT EXISTS pgcrypto",
            "CREATE EXTENSION IF NOT EXISTS postgis",
            "CREATE SCHEMA IF NOT EXISTS dispatch",
        ] {
            sqlx::query(sql).execute(&setup).await.expect("prepare");
        }
        logisticos_common::migrations::run(&setup, "driver_ops", &sqlx::migrate!("../driver-ops/migrations"))
            .await
            .expect("migrate driver_ops");
        setup.close().await;

        let pool = PgPoolOptions::new()
            .max_connections(8)
            .after_connect(|c, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path TO dispatch, driver_ops, public")
                        .execute(&mut *c)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(base.database(&name).disable_statement_logging())
            .await
            .expect("connect scratch");
        logisticos_common::migrations::run(&pool, "dispatch", &sqlx::migrate!("./migrations"))
            .await
            .expect("migrate dispatch");

        Self { admin, name, pool }
    }

    pub async fn drop_db(self) {
        self.pool.close().await;
        let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name))
            .execute(&self.admin)
            .await;
    }
}

pub async fn queue_row(pool: &PgPool, tenant: Uuid, shipment: Uuid, status: &str) {
    sqlx::query(
        "INSERT INTO dispatch.dispatch_queue
            (id, tenant_id, shipment_id, customer_id, customer_name, customer_phone,
             dest_address_line1, dest_city, service_type, status, dispatched_at)
         VALUES (gen_random_uuid(), $1, $2, gen_random_uuid(), 'c', 'p', 'a', 'b', 'standard', $3,
                 CASE WHEN $3 = 'dispatched' THEN NOW() - INTERVAL '45 minutes' END)",
    )
    .bind(tenant)
    .bind(shipment)
    .bind(status)
    .execute(pool)
    .await
    .expect("queue row");
}

pub async fn task(pool: &PgPool, tenant: Uuid, driver: Uuid, route: Uuid, shipment: Uuid, kind: &str, status: &str) {
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status)
         VALUES ($1, $1, $2, 'D', '', '', 'offline') ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(driver)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("driver");
    sqlx::query(
        "INSERT INTO driver_ops.tasks
            (driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
             customer_name, customer_phone)
         VALUES ($1, $2, $3, $4, CASE WHEN $4 = 'pickup' THEN 1 ELSE 2 END, $5, 'a', 'b', 'c', 'p')",
    )
    .bind(driver)
    .bind(route)
    .bind(shipment)
    .bind(kind)
    .bind(status)
    .execute(pool)
    .await
    .expect("task");
}

pub async fn task_statuses(pool: &PgPool, shipment: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT status FROM driver_ops.tasks WHERE shipment_id = $1 ORDER BY sequence, status")
        .bind(shipment)
        .fetch_all(pool)
        .await
        .expect("task statuses")
}

pub async fn queue_state(pool: &PgPool, shipment: Uuid) -> (String, i32) {
    sqlx::query_as("SELECT status, auto_dispatch_attempts FROM dispatch.dispatch_queue WHERE shipment_id = $1")
        .bind(shipment)
        .fetch_one(pool)
        .await
        .expect("queue state")
}
