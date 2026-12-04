use std::sync::Arc;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{DriverId, TenantId};
use uuid::Uuid;

use crate::infrastructure::messaging::registrations::{announce, DriverRegistrations, NoopDriverRegistrations};
use crate::{
    application::commands::{RegisterDriverCommand, UpdateDriverCommand},
    domain::{
        entities::{Driver, DriverStatus, DriverType},
        repositories::{DriverRepository, DutySessionRepository},
    },
};

pub struct DriverService {
    driver_repo: Arc<dyn DriverRepository>,
    duty_repo: Arc<dyn DutySessionRepository>,
    registrations: Arc<dyn DriverRegistrations>,
}

impl DriverService {
    pub fn new(driver_repo: Arc<dyn DriverRepository>, duty_repo: Arc<dyn DutySessionRepository>) -> Self {
        Self { driver_repo, duty_repo, registrations: Arc::new(NoopDriverRegistrations) }
    }

    /// Announce new drivers to compliance (`driver.registered`). Without it a
    /// driver gets a compliance profile only when their app opens the
    /// compliance screen.
    pub fn with_registrations(mut self, registrations: Arc<dyn DriverRegistrations>) -> Self {
        self.registrations = registrations;
        self
    }

    /// Register a new driver profile linked to an identity service user.
    /// The user must already exist in identity.users — driver-ops trusts the caller to verify this.
    pub async fn register(&self, tenant_id: TenantId, cmd: RegisterDriverCommand) -> AppResult<Driver> {
        // Idempotency: if a driver profile already exists for this user, return it
        if let Some(existing) = self.driver_repo.find_by_user_id(cmd.user_id).await.map_err(AppError::Internal)? {
            return Ok(existing);
        }

        let now = chrono::Utc::now();
        let driver = Driver {
            id: DriverId::from_uuid(cmd.user_id),
            tenant_id,
            user_id: cmd.user_id,
            first_name: cmd.first_name,
            last_name: cmd.last_name,
            phone: cmd.phone,
            status: DriverStatus::Offline,
            current_location: None,
            last_location_at: None,
            vehicle_id: cmd.vehicle_id,
            active_route_id: None,
            is_active: true,
            driver_type: DriverType::FullTime,
            per_delivery_rate_cents: 0,
            cod_commission_rate_bps: 0,
            zone: None,
            vehicle_type: None,
            carrier_id: cmd.carrier_id,
            hub_id:     None,
            created_at: now,
            updated_at: now,
        };

        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        tracing::info!(driver_id = %driver.id, user_id = %driver.user_id, "Driver registered");
        // Only on creation: the idempotent hit above returned early, and that
        // driver was announced when they were created (or is the backfill's job).
        announce(self.registrations.as_ref(), driver.tenant_id.inner(), driver.user_id).await;
        Ok(driver)
    }

    /// Partner-portal profile update: commission/rate/zone/vehicle/contact fields.
    pub async fn update(&self, tenant_id: &TenantId, driver_id: &DriverId, cmd: UpdateDriverCommand) -> AppResult<Driver> {
        let mut driver = self.get(driver_id).await?;
        if driver.tenant_id.inner() != tenant_id.inner() {
            return Err(AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() });
        }
        if let Some(v) = cmd.first_name              { driver.first_name = v; }
        if let Some(v) = cmd.last_name               { driver.last_name  = v; }
        if let Some(v) = cmd.phone                   { driver.phone      = v; }
        if let Some(v) = cmd.driver_type             { driver.driver_type = v; }
        if let Some(v) = cmd.per_delivery_rate_cents { driver.per_delivery_rate_cents = v; }
        if let Some(v) = cmd.cod_commission_rate_bps { driver.cod_commission_rate_bps = v; }
        if let Some(v) = cmd.zone                    { driver.zone = Some(v); }
        if let Some(v) = cmd.vehicle_type            { driver.vehicle_type = Some(v); }
        if let Some(v) = cmd.is_active               { driver.is_active = v; }
        if cmd.carrier_id.is_some()                  { driver.carrier_id = cmd.carrier_id; }
        if cmd.remove_hub_id == Some(true)           { driver.hub_id = None; }
        else if cmd.hub_id.is_some()                 { driver.hub_id = cmd.hub_id; }
        driver.updated_at = chrono::Utc::now();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        Ok(driver)
    }

    pub async fn list_by_tenant(&self, tenant_id: &TenantId) -> AppResult<Vec<Driver>> {
        self.driver_repo.list_by_tenant(tenant_id).await.map_err(AppError::Internal)
    }

    pub async fn get(&self, driver_id: &DriverId) -> AppResult<Driver> {
        self.driver_repo.find_by_id(driver_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() })
    }

    /// Looks up a driver by their identity `user_id` (the UUID from the JWT).
    /// Used by `GET /v1/drivers/me` where we know the caller's user_id but not
    /// the internal driver_id (which equals user_id only for modern registrations).
    pub async fn find_by_user_id(&self, user_id: uuid::Uuid) -> AppResult<Option<Driver>> {
        self.driver_repo.find_by_user_id(user_id).await.map_err(AppError::Internal)
    }

    /// Decline counter + rating aggregate for the driver-app performance strip.
    pub async fn get_performance(
        &self,
        user_id: uuid::Uuid,
    ) -> AppResult<Option<crate::domain::repositories::DriverPerformance>> {
        self.driver_repo.get_performance(user_id).await.map_err(AppError::Internal)
    }

    /// Gig acceptance-rate inputs: (impression-verified offers seen, claimed).
    pub async fn get_offer_stats(&self, user_id: uuid::Uuid) -> AppResult<Option<(i64, i64)>> {
        self.driver_repo.get_offer_stats(user_id).await.map_err(AppError::Internal)
    }

    /// Admin hard-delete — permanently removes the driver profile.
    ///
    /// Guards:
    /// - Driver must belong to the calling tenant (tenant isolation).
    /// - Driver must have no active route (prevents mid-trip orphan).
    /// - Driver must be Offline or inactive (blocks deleting an en-route courier).
    ///
    /// This does NOT delete the corresponding identity.users row — that lives
    /// in the identity service and must be deactivated there separately if needed.
    /// Task history is preserved via cascade-SET NULL in the DB foreign key.
    pub async fn delete_driver(
        &self,
        tenant_id: &TenantId,
        driver_id: &DriverId,
    ) -> AppResult<()> {
        let driver = self.get(driver_id).await?;

        if driver.tenant_id.inner() != tenant_id.inner() {
            return Err(AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() });
        }
        if driver.active_route_id.is_some() {
            return Err(AppError::BusinessRule(
                "Cannot delete a driver with an active route — cancel their route first".into(),
            ));
        }
        if !matches!(driver.status, DriverStatus::Offline) {
            return Err(AppError::BusinessRule(
                "Cannot delete an online driver — set them offline first".into(),
            ));
        }

        let deleted = self.driver_repo.delete(driver_id).await.map_err(AppError::Internal)?;
        if !deleted {
            return Err(AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() });
        }
        tracing::info!(driver_id = %driver_id, tenant_id = %tenant_id, "Driver hard-deleted by admin");
        Ok(())
    }

    /// Called by Kafka consumer when dispatch assigns a route to a driver.
    pub async fn assign_route(&self, driver_id: &DriverId, route_id: Uuid) -> AppResult<()> {
        let mut driver = self.get(driver_id).await?;
        if !driver.can_accept_route() {
            return Err(AppError::BusinessRule(
                "Driver is not available for route assignment".into()
            ));
        }
        driver.active_route_id = Some(route_id);
        driver.status = DriverStatus::EnRoute;
        driver.updated_at = chrono::Utc::now();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        Ok(())
    }

    /// Called when all tasks on a route are completed.
    pub async fn clear_route(&self, driver_id: &DriverId) -> AppResult<()> {
        let mut driver = self.get(driver_id).await?;
        driver.active_route_id = None;
        driver.status = DriverStatus::Available;
        driver.updated_at = chrono::Utc::now();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        Ok(())
    }

    /// Admin override — set a driver's status directly. Used by the Dispatch
    /// Console (and ops scripts) to take a driver out of the auto-dispatch
    /// pool without requiring the driver to toggle in their own app.
    ///
    /// Reachable only with FLEET_MANAGE permission (admin role). We guard
    /// the en-route case explicitly: forcing offline a driver who's mid-route
    /// would orphan an in-progress assignment, so the admin must cancel the
    /// route first. For idle drivers (Available/Offline) the transition is
    /// immediate.
    pub async fn set_status(
        &self,
        tenant_id: &TenantId,
        driver_id: &DriverId,
        new_status: DriverStatus,
        actor_id: Uuid,
    ) -> AppResult<Driver> {
        let mut driver = self.get(driver_id).await?;
        if driver.tenant_id.inner() != tenant_id.inner() {
            return Err(AppError::NotFound { resource: "Driver", id: driver_id.inner().to_string() });
        }

        // Refuse to flip a driver mid-route — the active route would be
        // stranded with no driver. Admin must cancel the route first
        // (separate dispatch endpoint).
        if driver.active_route_id.is_some() && new_status != DriverStatus::EnRoute {
            return Err(AppError::BusinessRule(
                "Driver has an active route — cancel the route before changing status".into()
            ));
        }

        let prior = driver.status;
        driver.status = new_status;
        driver.updated_at = chrono::Utc::now();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;

        // Hours of service follow a forced status the same way they follow the
        // app's duty toggle. The clock is display-only, so a failed write is
        // logged rather than failing the override.
        let now = chrono::Utc::now();
        let duty = match (prior, new_status) {
            (DriverStatus::Offline, to) if to != DriverStatus::Offline =>
                self.duty_repo.open(tenant_id.inner(), driver_id.inner(), now).await.map(|_| ()),
            (from, DriverStatus::Offline) if from != DriverStatus::Offline =>
                self.duty_repo.close_open(tenant_id.inner(), driver_id.inner(), now).await.map(|_| ()),
            _ => Ok(()),
        };
        if let Err(e) = duty {
            tracing::warn!(driver_id = %driver_id, err = %e, "Failed to record duty session (non-fatal)");
        }

        tracing::info!(
            driver_id = %driver_id,
            actor_id  = %actor_id,
            from      = ?prior,
            to        = ?new_status,
            "Admin set driver status"
        );
        Ok(driver)
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;
    use std::sync::Mutex;
    use chrono::{DateTime, Utc};
    use crate::domain::entities::DutySession;

    #[derive(Default)]
    struct Drivers(Mutex<Vec<Driver>>);

    #[async_trait::async_trait]
    impl DriverRepository for Drivers {
        async fn find_by_id(&self, id: &DriverId) -> anyhow::Result<Option<Driver>> {
            Ok(self.0.lock().unwrap().iter().find(|d| d.id == *id).cloned())
        }
        async fn find_by_user_id(&self, user_id: Uuid) -> anyhow::Result<Option<Driver>> {
            Ok(self.0.lock().unwrap().iter().find(|d| d.user_id == user_id).cloned())
        }
        async fn list_by_tenant(&self, _t: &TenantId) -> anyhow::Result<Vec<Driver>> { Ok(vec![]) }
        async fn save(&self, driver: &Driver) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(driver.clone());
            Ok(())
        }
        async fn delete(&self, _id: &DriverId) -> anyhow::Result<bool> { Ok(false) }
    }

    struct NoDuty;

    #[async_trait::async_trait]
    impl DutySessionRepository for NoDuty {
        async fn open(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> anyhow::Result<bool> { Ok(false) }
        async fn close_open(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> anyhow::Result<bool> { Ok(false) }
        async fn list_overlapping(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> anyhow::Result<Vec<DutySession>> { Ok(vec![]) }
        async fn list_on_duty_without_work(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Recorded { sent: Mutex<Vec<(Uuid, Uuid)>>, fail: bool }

    #[async_trait::async_trait]
    impl DriverRegistrations for Recorded {
        async fn publish_registered(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<()> {
            self.sent.lock().unwrap().push((tenant_id, user_id));
            if self.fail { anyhow::bail!("broker down") }
            Ok(())
        }
    }

    fn cmd(user_id: Uuid) -> RegisterDriverCommand {
        RegisterDriverCommand {
            user_id, first_name: "Ana".into(), last_name: "Cruz".into(),
            phone: "09171234567".into(), vehicle_id: None, carrier_id: None,
        }
    }

    fn service(rec: Arc<Recorded>) -> DriverService {
        DriverService::new(Arc::new(Drivers::default()), Arc::new(NoDuty)).with_registrations(rec)
    }

    /// The gap this closes: compliance hears about a driver when they are
    /// created, with the identity user as the driver id.
    #[tokio::test]
    async fn a_new_driver_is_announced_once_and_a_repeat_register_is_not() {
        let rec = Arc::new(Recorded::default());
        let svc = service(Arc::clone(&rec));
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        svc.register(TenantId::from_uuid(tenant), cmd(user)).await.unwrap();
        svc.register(TenantId::from_uuid(tenant), cmd(user)).await.unwrap();

        assert_eq!(*rec.sent.lock().unwrap(), vec![(tenant, user)]);
    }

    /// The driver row is already saved; a broker outage must not turn that
    /// into a failed registration.
    #[tokio::test]
    async fn a_failed_announcement_does_not_fail_the_registration() {
        let rec = Arc::new(Recorded { fail: true, ..Default::default() });
        let svc = service(Arc::clone(&rec));
        let user = Uuid::new_v4();

        let driver = svc.register(TenantId::from_uuid(Uuid::new_v4()), cmd(user)).await.unwrap();

        assert_eq!(driver.user_id, user);
        assert_eq!(rec.sent.lock().unwrap().len(), 1);
    }
}
