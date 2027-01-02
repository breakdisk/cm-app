//! Goes back to shop orders that were not booked the first time.

use std::sync::Arc;
use std::time::Duration;

use super::ConnectorService;

const TICK: Duration = Duration::from_secs(30);
/// An attempt can take 15 seconds, and a whole batch has to fit in the lease.
const BATCH: i64 = 20;

/// Runs until the process ends.
pub async fn run(svc: Arc<ConnectorService>) {
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        sweep(&svc).await;
    }
}

/// Everything that is due now.
pub async fn sweep(svc: &ConnectorService) {
    loop {
        let due = match svc.inbox.claim_due(BATCH).await {
            Ok(due) if due.is_empty() => return,
            Ok(due) => due,
            Err(e) => {
                tracing::error!(error = ?e, "could not look for waiting shop orders");
                return;
            }
        };
        tracing::info!(count = due.len(), "trying waiting shop orders again");
        for order in due {
            svc.process(order).await;
        }
    }
}
