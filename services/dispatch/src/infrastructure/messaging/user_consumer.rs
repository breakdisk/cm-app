//! Consumes USER_CREATED events → inserts drivers into driver_profiles.

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::UserCreated,
    retry::{Permanent, RetryPolicy},
    topics::USER_CREATED,
};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::watch;

use crate::infrastructure::db::driver_profiles_repo::{DriverProfileRow, DriverProfilesRepository, PgDriverProfilesRepository};

pub async fn start_user_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, &format!("{group_id}-users"), &[USER_CREATED])?
        // Safe to run again: one insert that leaves an existing profile alone.
        .with_retry(RetryPolicy::idempotent());
    let repo = Arc::new(PgDriverProfilesRepository::new(pool));

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let repo = Arc::clone(&repo);
        async move { handle_user_created(json, &*repo).await }
    }))
    .await
}

pub async fn handle_user_created(
    json: serde_json::Value,
    repo: &dyn DriverProfilesRepository,
) -> anyhow::Result<()> {
    let event: Event<UserCreated> = serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let d = event.data;

    // Only cache driver-role users
    if !d.roles.iter().any(|r| r == "driver") {
        return Ok(());
    }

    let row = DriverProfileRow {
        id:         d.user_id,
        tenant_id:  d.tenant_id,
        email:      d.email,
        first_name: String::new(),  // UserCreated doesn't carry name fields
        last_name:  String::new(),
    };
    repo.upsert(&row).await?;
    tracing::info!(user_id = %d.user_id, "Driver profile cached in dispatch");
    Ok(())
}
