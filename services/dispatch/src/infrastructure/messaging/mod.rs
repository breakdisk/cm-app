// Kafka consumer for dispatch.
// Subscribes to:
//   - shipment.created  → auto-batch shipments into route candidates
//   - driver.location_updated → update driver position cache for proximity scoring
pub use logisticos_events::consumer::KafkaConsumer;

pub mod compliance_consumer;
pub mod driver_available_consumer;
pub mod hub_dispatch_consumer;
pub mod job_dropped_consumer;
pub mod partner_consumers;
pub mod shipment_cancelled_consumer;
pub mod shipment_consumer;
pub mod shipment_rescheduled_consumer;
pub mod task_outcome_consumer;
pub mod user_consumer;

pub use driver_available_consumer::start_driver_available_consumer;
pub use hub_dispatch_consumer::start_hub_dispatch_consumer;
pub use job_dropped_consumer::start_job_dropped_consumer;
pub use partner_consumers::start_partner_consumer;
pub use shipment_cancelled_consumer::start_shipment_cancelled_consumer;
pub use shipment_consumer::start_shipment_consumer;
pub use shipment_rescheduled_consumer::start_shipment_rescheduled_consumer;
pub use task_outcome_consumer::start_task_outcome_consumer;
pub use user_consumer::start_user_consumer;

/// `KafkaConsumer::run` never returns, so shutdown is raced against it. A
/// handler cut off here has not committed, and runs again on the next start.
async fn until_shutdown(
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    consume: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    tokio::select! {
        _ = shutdown.changed() => Ok(()),
        r = consume => r,
    }
}
