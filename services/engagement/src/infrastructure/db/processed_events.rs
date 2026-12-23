//! Which events have already been acted on (`engagement.processed_events`).

use uuid::Uuid;

use super::NotificationDb;

impl NotificationDb {
    pub async fn was_processed(&self, topic: &str, event_id: Uuid) -> anyhow::Result<bool> {
        let found = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM engagement.processed_events
                             WHERE topic = $1 AND event_id = $2)",
        )
        .bind(topic)
        .bind(event_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(found)
    }

    pub async fn record_processed(&self, topic: &str, event_id: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO engagement.processed_events (topic, event_id)
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(topic)
        .bind(event_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Deletes rows older than 30 days and says how many went.
    pub async fn prune_processed(&self) -> anyhow::Result<u64> {
        let done = sqlx::query(
            "DELETE FROM engagement.processed_events
              WHERE processed_at < NOW() - INTERVAL '30 days'",
        )
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }
}
