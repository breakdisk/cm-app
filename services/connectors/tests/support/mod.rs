//! An inbox without a database, for tests about something else. The real one
//! is tested in `shop_orders_db.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use logisticos_connectors::domain::{
    entities::{IncomingOrder, OpenOrder},
    repositories::OrderInbox,
};
use logisticos_errors::AppResult;

#[derive(Default)]
pub struct NoDatabase {
    held: AtomicUsize,
}

impl NoDatabase {
    /// Waits until every stored order has had its attempt.
    #[allow(dead_code)]
    pub async fn settled(&self) {
        for _ in 0..500 {
            if self.held.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a stored order was never tried");
    }

    fn done(&self) -> AppResult<()> {
        self.held.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

#[async_trait]
impl OrderInbox for NoDatabase {
    async fn store(&self, _: &IncomingOrder) -> AppResult<bool> {
        self.held.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }
    async fn claim_due(&self, _: i64) -> AppResult<Vec<IncomingOrder>> { Ok(vec![]) }
    async fn booked(&self, _: Uuid, _: &str) -> AppResult<()> { self.done() }
    async fn try_later(&self, _: Uuid, _: &str, _: Duration) -> AppResult<()> { self.done() }
    async fn needs_attention(&self, _: Uuid, _: &str) -> AppResult<()> { self.done() }
    async fn open_orders(&self, _: Uuid) -> AppResult<Vec<OpenOrder>> { Ok(vec![]) }
    async fn retry(&self, _: Uuid, _: Uuid) -> AppResult<bool> { Ok(false) }
    async fn dismiss(&self, _: Uuid, _: Uuid) -> AppResult<bool> { Ok(false) }
}
