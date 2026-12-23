//! `PgSpellStore` against a real database, in a scratch database of its own.
//! Skipped locally without DATABASE_URL, fatal in CI.

use logisticos_business_logic::application::inactivity::{SpellProgress, SpellStore};
use logisticos_business_logic::infrastructure::db::PgSpellStore;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use uuid::Uuid;

/// A pool as the service builds one, on the given database.
async fn service_pool(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO business_logic, public").execute(&mut *conn).await?;
            Ok(())
        }))
        .connect_with(options)
        .await
        .expect("connect scratch")
}

#[tokio::test]
async fn progress_outlives_the_process_and_is_kept_per_tenant_rule_and_spell() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return;
    };
    let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .expect("connect admin");
    let name = format!("bl_{}", Uuid::new_v4().simple());
    sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
        .execute(&admin)
        .await
        .expect("create scratch database");
    let options = base.database(&name);

    let first = service_pool(options.clone()).await;
    logisticos_common::migrations::run(&first, "business_logic", &sqlx::migrate!("./migrations"))
        .await
        .expect("migrate business_logic");

    let (tenant, rule, spell) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let part = SpellProgress { actions_done: 1, completed: false };
    let done = SpellProgress { actions_done: 2, completed: true };
    let store = PgSpellStore::new(first.clone());
    assert_eq!(store.progress(tenant, rule, spell).await.expect("read"), SpellProgress::default());
    store.save(tenant, rule, spell, part).await.expect("save");
    first.close().await;

    let second = service_pool(options).await;
    let store = PgSpellStore::new(second.clone());
    assert_eq!(store.progress(tenant, rule, spell).await.expect("read"), part, "after a restart");
    store.save(tenant, rule, spell, done).await.expect("save again");
    assert_eq!(store.progress(tenant, rule, spell).await.expect("read"), done);
    for (t, r, s) in [
        (Uuid::new_v4(), rule, spell),
        (tenant, Uuid::new_v4(), spell),
        (tenant, rule, Uuid::new_v4()),
    ] {
        assert_eq!(store.progress(t, r, s).await.expect("read"), SpellProgress::default());
    }

    second.close().await;
    sqlx::query(&format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#))
        .execute(&admin)
        .await
        .expect("drop scratch database");
}
