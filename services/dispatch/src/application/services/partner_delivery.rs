//! Store delivery: the repository, and publishing what it recorded.

use std::sync::Arc;

use logisticos_events::producer::KafkaProducer;
use sqlx::PgPool;

use super::stop_sequencer::{NearestNeighbour, StopSequencer};
use crate::infrastructure::db::{outbox, PgDispatchQueueRepository, PgPartnerJobRepository};

pub struct PartnerDelivery {
    pub jobs: PgPartnerJobRepository,
    /// For stop and return, which writes to the same outbox.
    pub queue: PgDispatchQueueRepository,
    pub sequencer: Arc<dyn StopSequencer>,
    pool: PgPool,
    kafka: Arc<KafkaProducer>,
}

impl PartnerDelivery {
    pub fn new(pool: PgPool, kafka: Arc<KafkaProducer>) -> Self {
        Self {
            jobs: PgPartnerJobRepository::new(pool.clone()),
            queue: PgDispatchQueueRepository::new(pool.clone()),
            sequencer: Arc::new(NearestNeighbour),
            pool,
            kafka,
        }
    }

    /// Publishes waiting events now. A failure is left to the next pass.
    pub async fn flush(&self) {
        if let Err(e) = outbox::relay(&self.pool, &self.kafka).await {
            tracing::warn!(err = %e, "outbox: relay failed, will retry");
        }
    }

    /// Publishes in the background: a request never waits on the broker.
    pub fn kick(&self) {
        let (pool, kafka) = (self.pool.clone(), Arc::clone(&self.kafka));
        tokio::spawn(async move {
            if let Err(e) = outbox::relay(&pool, &kafka).await {
                tracing::warn!(err = %e, "outbox: relay failed, will retry");
            }
        });
    }

    /// The relay loop: catches whatever a request or consumer did not publish.
    pub async fn run_relay(&self) {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        let mut ticks: u32 = 0;
        loop {
            tick.tick().await;
            self.flush().await;
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(1800) {
                if let Err(e) = outbox::prune(&self.pool).await {
                    tracing::warn!(err = %e, "outbox: prune failed");
                }
            }
        }
    }
}
