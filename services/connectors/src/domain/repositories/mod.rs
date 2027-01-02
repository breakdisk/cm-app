use async_trait::async_trait;
use logisticos_errors::AppResult;
use uuid::Uuid;

use std::time::Duration;

use crate::domain::entities::{ConnectorCredentials, IncomingOrder, OpenOrder, PickupAddress};

#[async_trait]
pub trait CredentialsRepository: Send + Sync {
    /// Find active credentials for a tenant+platform combination.
    async fn find(
        &self,
        tenant_id: Uuid,
        platform: &str,
    ) -> AppResult<Option<ConnectorCredentials>>;

    /// Insert or update credentials (upsert on tenant_id + platform).
    async fn upsert(&self, creds: &ConnectorCredentials) -> AppResult<()>;

    /// Soft-delete by marking is_active = false.
    async fn delete(&self, tenant_id: Uuid, platform: &str) -> AppResult<()>;

    /// Take ownership of up to `limit` connectors whose catalog sync is due.
    ///
    /// **Claiming, not listing.** The row's `last_synced_at` is stamped in the
    /// same statement that selects it, under `FOR UPDATE SKIP LOCKED`, so two
    /// replicas sweeping at the same instant cannot both take the same
    /// connector. That matters more than it sounds: a double claim fetches a
    /// merchant's shop twice simultaneously, and the cost of that lands on
    /// *their* server.
    ///
    /// Deliberately across all tenants — an unattended sweep is an operator
    /// concern, and scoping it per tenant would mean it only runs for tenants
    /// someone remembered to enumerate.
    async fn claim_due_syncs(&self, limit: i64) -> AppResult<Vec<ConnectorCredentials>>;

    /// Record how a claimed sync went. `None` clears a previous error, so a
    /// stale message cannot outlive the fault it described.
    async fn record_sync_result(&self, id: Uuid, error: Option<&str>) -> AppResult<()>;

    /// List all active connectors for a tenant (for the credentials management UI).
    async fn list_for_tenant(&self, tenant_id: Uuid) -> AppResult<Vec<ConnectorCredentials>>;

    /// `false` when the company has no such active connection.
    async fn set_pickup_address(
        &self,
        tenant_id: Uuid,
        platform: &str,
        address: &PickupAddress,
    ) -> AppResult<bool>;
}

/// Shop orders between "received" and "booked".
///
/// Handing an order out moves its next attempt ahead by [`LEASE`], so two
/// replicas never work on one order, and an attempt that dies is repeated.
#[async_trait]
pub trait OrderInbox: Send + Sync {
    /// Keeps the order and hands it to the caller. `false` when this shop has
    /// sent it before, in which case the caller must leave it alone.
    async fn store(&self, order: &IncomingOrder) -> AppResult<bool>;

    async fn claim_due(&self, limit: i64) -> AppResult<Vec<IncomingOrder>>;

    /// Also removes the buyer's details.
    async fn booked(&self, id: Uuid, awb: &str) -> AppResult<()>;

    async fn try_later(&self, id: Uuid, reason: &str, after: Duration) -> AppResult<()>;

    async fn needs_attention(&self, id: Uuid, reason: &str) -> AppResult<()>;

    /// Orders of the company that are not booked yet, newest first.
    async fn open_orders(&self, tenant_id: Uuid) -> AppResult<Vec<OpenOrder>>;

    /// `false` unless it is the company's and needs attention.
    async fn retry(&self, tenant_id: Uuid, id: Uuid) -> AppResult<bool>;

    /// For an order someone has dealt with by hand. Same answer as [`Self::retry`].
    async fn dismiss(&self, tenant_id: Uuid, id: Uuid) -> AppResult<bool>;
}

/// Longer than a whole batch can take.
pub const LEASE: Duration = Duration::from_secs(600);
