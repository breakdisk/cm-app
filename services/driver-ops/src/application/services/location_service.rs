use std::{collections::HashSet, sync::Arc};
use chrono::{DateTime, Duration, Utc};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Coordinates, DriverId, TenantId};
use logisticos_events::{producer::KafkaProducer, topics, envelope::Event, payloads::DriverAvailable};
use uuid::Uuid;

use crate::{
    application::commands::{TrailPoint, UpdateLocationCommand},
    domain::{
        entities::{hos_clock, Driver, DriverLocation, DriverStatus, DriverType, HosClock, HosPolicy},
        events::DriverLocationUpdated,
        repositories::{DriverRepository, DutySessionRepository, LocationRepository},
        value_objects::STALE_LOCATION_THRESHOLD_MINUTES,
    },
};

/// Most breadcrumbs one upload may carry; the driver app sends up to 200.
const MAX_TRAIL_POINTS: usize = 1000;
const TRAIL_MAX_AGE_DAYS: i64 = 7;
const TRAIL_CLOCK_SKEW_MINUTES: i64 = 2;

/// The points worth keeping. A bad one is dropped, never refused: the app
/// resends a refused batch unchanged, which would block its trail for good.
fn usable_trail(driver_id: Uuid, tenant_id: Uuid, points: Vec<TrailPoint>, now: DateTime<Utc>) -> Vec<DriverLocation> {
    let oldest = now - Duration::days(TRAIL_MAX_AGE_DAYS);
    let newest = now + Duration::minutes(TRAIL_CLOCK_SKEW_MINUTES);
    let mut seen = HashSet::new();
    points
        .into_iter()
        .map(|p| DriverLocation {
            driver_id,
            tenant_id,
            lat: p.lat,
            lng: p.lng,
            accuracy_m: p.accuracy_m,
            speed_kmh: p.speed_kmh,
            heading: p.heading,
            battery_pct: None,
            recorded_at: p.recorded_at,
            received_at: now,
        })
        .filter(|l| {
            // `contains` is false for NaN and infinities.
            (-90.0..=90.0).contains(&l.lat)
                && (-180.0..=180.0).contains(&l.lng)
                && l.is_plausible_speed()
                && (oldest..=newest).contains(&l.recorded_at)
        })
        // Microseconds: what the database stores.
        .filter(|l| seen.insert(l.recorded_at.timestamp_micros()))
        .collect()
}

pub struct LocationService {
    driver_repo: Arc<dyn DriverRepository>,
    location_repo: Arc<dyn LocationRepository>,
    kafka: Arc<KafkaProducer>,
    duty_repo: Arc<dyn DutySessionRepository>,
    hos_policy: HosPolicy,
}

impl LocationService {
    pub fn new(
        driver_repo: Arc<dyn DriverRepository>,
        location_repo: Arc<dyn LocationRepository>,
        kafka: Arc<KafkaProducer>,
        duty_repo: Arc<dyn DutySessionRepository>,
        hos_policy: HosPolicy,
    ) -> Self {
        Self { driver_repo, location_repo, kafka, duty_repo, hos_policy }
    }

    pub async fn update_location(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        cmd: UpdateLocationCommand,
    ) -> AppResult<()> {
        let location = DriverLocation {
            driver_id: driver_id.inner(),
            tenant_id: tenant_id.inner(),
            lat: cmd.lat,
            lng: cmd.lng,
            accuracy_m: cmd.accuracy_m,
            speed_kmh: cmd.speed_kmh,
            heading: cmd.heading,
            battery_pct: cmd.battery_pct,
            recorded_at: cmd.recorded_at,
            received_at: chrono::Utc::now(),
        };

        // Business rule: reject stale GPS fixes (offline backfill older than 5 minutes)
        if location.is_stale() {
            tracing::warn!(driver_id = %driver_id, "Rejected stale GPS location");
            return Err(AppError::BusinessRule(format!(
                "Location fix is more than {} minutes old",
                STALE_LOCATION_THRESHOLD_MINUTES
            )));
        }

        // Business rule: reject implausible speeds (GPS multipath noise)
        if !location.is_plausible_speed() {
            tracing::warn!(
                driver_id = %driver_id,
                speed = ?cmd.speed_kmh,
                "Rejected implausible speed"
            );
            return Err(AppError::BusinessRule("Location rejected: implausible speed".into()));
        }

        // Persist to time-series table
        self.location_repo.record(&location).await.map_err(AppError::Internal)?;

        // Update driver's denormalised position in the drivers table (best-effort).
        let driver_row = self.driver_repo
            .find_by_user_id(driver_id.inner()).await.map_err(AppError::Internal)?;
        if let Some(mut driver) = driver_row {

            driver.update_location(Coordinates { lat: cmd.lat, lng: cmd.lng });
            self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        }

        // Publish event — dispatch service caches this for proximity scoring,
        // merchant portal map subscribes via WebSocket relay.
        let event = Event::new("driver-ops", "driver.location_updated", tenant_id.inner(), DriverLocationUpdated {
            driver_id: driver_id.inner(),
            tenant_id: tenant_id.inner(),
            lat: cmd.lat,
            lng: cmd.lng,
            speed_kmh: cmd.speed_kmh,
            heading: cmd.heading,
            recorded_at: cmd.recorded_at,
        });
        self.kafka.publish_event(topics::DRIVER_LOCATION_UPDATED, &event).await
            .map_err(AppError::Internal)?;

        Ok(())
    }

    /// Stores breadcrumbs as history only: they say where the driver was, so
    /// the current position, events and the live roster are left alone.
    pub async fn record_trail(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        points: Vec<TrailPoint>,
    ) -> AppResult<()> {
        if points.len() > MAX_TRAIL_POINTS {
            return Err(AppError::Validation(format!("At most {MAX_TRAIL_POINTS} locations per request")));
        }
        let sent = points.len();
        let trail = usable_trail(driver_id.inner(), tenant_id.inner(), points, Utc::now());
        if trail.len() < sent {
            tracing::warn!(driver_id = %driver_id, sent, skipped = sent - trail.len(), "Skipped unusable or repeated breadcrumbs");
        }
        if !trail.is_empty() {
            self.location_repo.record_trail(&trail).await.map_err(AppError::Internal)?;
        }
        Ok(())
    }

    pub async fn go_online(&self, driver_id: &DriverId, tenant_id: &TenantId) -> AppResult<()> {
        let mut driver = self.find_or_create_driver(driver_id, tenant_id).await?;

        // HOS gate. Only on the transition onto duty: an app re-sending
        // go-online on reconnect while already on duty (possibly mid-job) is not
        // refused here; the sweep decides about them, and it never touches a
        // driver holding work.
        if self.hos_policy.enforce && driver.status == DriverStatus::Offline {
            let clock = self.hours_of_service(driver_id, tenant_id).await?;
            if self.hos_policy.bars(&clock) {
                return Err(AppError::BusinessRule(format!(
                    "HOS_LIMIT_REACHED: {} of {} on-duty minutes used in the last {} hours",
                    clock.on_duty_minutes, clock.limit_minutes, clock.window_hours,
                )));
            }
        }

        // Always run go_online() — never short-circuit on `status == Available`.
        // A driver row may legitimately be Available but have `is_active=false`
        // (e.g. an ops override that bulk-deactivated stale drivers). The short
        // circuit caused those drivers to stay invisible to dispatch forever
        // because `is_active` never got reconciled on subsequent logins.
        // go_online() is idempotent; the only cost is one extra UPDATE.
        driver.go_online();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        tracing::info!(driver_id = %driver_id, is_active = driver.is_active, "Driver went online");

        // Hours of service: open a duty session unless one is already open.
        self.open_duty(tenant_id.inner(), driver_id.inner()).await;

        // Notify dispatch to retry any pending queue items for this tenant.
        let event = Event::new("driver-ops", "driver.available", tenant_id.inner(), DriverAvailable {
            driver_id:    driver_id.inner(),
            tenant_id:    tenant_id.inner(),
            available_at: chrono::Utc::now().to_rfc3339(),
        });
        if let Err(e) = self.kafka.publish_event(topics::DRIVER_AVAILABLE, &event).await {
            tracing::warn!(driver_id = %driver_id, err = %e, "Failed to publish DRIVER_AVAILABLE (non-fatal)");
        }

        Ok(())
    }

    pub async fn go_offline(&self, driver_id: &DriverId) -> AppResult<()> {
        // If driver row doesn't exist there's nothing to go offline from — return Ok.
        let Some(mut driver) = self.driver_repo
            .find_by_user_id(driver_id.inner()).await.map_err(AppError::Internal)?
        else {
            return Ok(());
        };
        if driver.active_route_id.is_some() {
            return Err(AppError::BusinessRule(
                "Cannot go offline while assigned to an active route".into()
            ));
        }
        driver.go_offline();
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        tracing::info!(driver_id = %driver_id, "Driver went offline");

        self.close_duty(driver.tenant_id.inner(), driver_id.inner()).await;
        Ok(())
    }

    /// The driver's hours-of-service clock over the policy's rolling window.
    pub async fn hours_of_service(&self, driver_id: &DriverId, tenant_id: &TenantId) -> AppResult<HosClock> {
        let now = Utc::now();
        let sessions = self.duty_repo
            .list_overlapping(tenant_id.inner(), driver_id.inner(), now - self.hos_policy.window())
            .await
            .map_err(AppError::Internal)?;
        Ok(hos_clock(&sessions, self.hos_policy, now))
    }

    /// With `HOS__ENFORCE` on: take every over-limit driver who holds no work
    /// off duty. Returns how many were. A no-op while enforcement is off.
    pub async fn enforce_hos(&self) -> AppResult<usize> {
        if !self.hos_policy.enforce {
            return Ok(0);
        }
        let idle = self.duty_repo.list_on_duty_without_work().await.map_err(AppError::Internal)?;
        let mut forced = 0;
        for (tenant_id, driver_id) in idle {
            let (tenant, driver) = (TenantId::from_uuid(tenant_id), DriverId::from_uuid(driver_id));
            let clock = match self.hours_of_service(&driver, &tenant).await {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(%driver_id, err = %e, "HOS sweep: could not read the clock; skipped");
                    continue;
                }
            };
            if !self.hos_policy.bars(&clock) {
                continue;
            }
            // go_offline re-checks the active route, so a route assigned since
            // the listing still keeps the driver on duty.
            match self.go_offline(&driver).await {
                Ok(()) => {
                    forced += 1;
                    tracing::info!(
                        %driver_id, on_duty_minutes = clock.on_duty_minutes,
                        limit_minutes = clock.limit_minutes, "HOS sweep: driver taken off duty",
                    );
                }
                Err(e) => tracing::info!(%driver_id, err = %e, "HOS sweep: driver left on duty"),
            }
        }
        Ok(forced)
    }

    // The clock is display-only, so a failed duty write is logged and never
    // stops a driver going on or off duty.
    async fn open_duty(&self, tenant_id: Uuid, driver_id: Uuid) {
        if let Err(e) = self.duty_repo.open(tenant_id, driver_id, Utc::now()).await {
            tracing::warn!(driver_id = %driver_id, err = %e, "Failed to open duty session (non-fatal)");
        }
    }

    async fn close_duty(&self, tenant_id: Uuid, driver_id: Uuid) {
        if let Err(e) = self.duty_repo.close_open(tenant_id, driver_id, Utc::now()).await {
            tracing::warn!(driver_id = %driver_id, err = %e, "Failed to close duty session (non-fatal)");
        }
    }

    /// Returns the driver row, creating a minimal stub on first login if one doesn't exist yet.
    async fn find_or_create_driver(&self, user_id: &DriverId, tenant_id: &TenantId) -> AppResult<Driver> {
        if let Some(d) = self.driver_repo.find_by_user_id(user_id.inner()).await.map_err(AppError::Internal)? {
            return Ok(d);
        }
        let now = chrono::Utc::now();
        let driver = Driver {
            id:                      user_id.clone(),
            tenant_id:               tenant_id.clone(),
            user_id:                 user_id.inner(),
            first_name:              "Driver".into(),
            last_name:               String::new(),
            phone:                   String::new(),
            status:                  DriverStatus::Offline,
            current_location:        None,
            last_location_at:        None,
            vehicle_id:              None,
            active_route_id:         None,
            is_active:               true,
            driver_type:             DriverType::FullTime,
            per_delivery_rate_cents: 0,
            cod_commission_rate_bps: 0,
            zone:                    None,
            vehicle_type:            None,
            carrier_id:              None,
            hub_id:                  None,
            created_at:              now,
            updated_at:              now,
        };
        self.driver_repo.save(&driver).await.map_err(AppError::Internal)?;
        tracing::info!(driver_id = %user_id, "Auto-created driver profile on first login");
        Ok(driver)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(lat: f64, lng: f64, at: DateTime<Utc>) -> TrailPoint {
        TrailPoint { lat, lng, accuracy_m: None, speed_kmh: None, heading: None, recorded_at: at }
    }

    fn kept(points: Vec<TrailPoint>, now: DateTime<Utc>) -> usize {
        usable_trail(Uuid::new_v4(), Uuid::new_v4(), points, now).len()
    }

    #[test]
    fn positions_off_the_map_are_skipped() {
        let now = Utc::now();
        for (lat, lng) in [(90.1, 0.0), (-90.1, 0.0), (0.0, 180.1), (0.0, -180.1), (f64::NAN, 0.0), (0.0, f64::INFINITY)] {
            assert_eq!(kept(vec![point(lat, lng, now)], now), 0, "{lat},{lng}");
        }
        assert_eq!(kept(vec![point(90.0, -180.0, now)], now), 1);
    }

    #[test]
    fn times_outside_the_window_are_skipped() {
        let now = Utc::now();
        for (at, expected) in [
            (now - Duration::days(7), 1),
            (now - Duration::days(7) - Duration::seconds(1), 0),
            (now + Duration::minutes(2), 1),
            (now + Duration::minutes(2) + Duration::seconds(1), 0),
        ] {
            assert_eq!(kept(vec![point(14.5, 121.0, at)], now), expected, "{at}");
        }
    }

    #[test]
    fn an_implausible_speed_is_skipped_without_losing_the_rest() {
        let now = Utc::now();
        let mut fast = point(14.5, 121.0, now);
        fast.speed_kmh = Some(201.0);
        assert_eq!(kept(vec![fast, point(14.5, 121.0, now - Duration::seconds(1))], now), 1);
    }

    #[test]
    fn a_time_repeated_in_one_batch_is_kept_once() {
        let now = Utc::now();
        assert_eq!(kept(vec![point(14.5, 121.0, now), point(14.6, 121.1, now)], now), 1);
    }
}
