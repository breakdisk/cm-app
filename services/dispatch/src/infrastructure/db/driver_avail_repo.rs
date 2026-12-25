use async_trait::async_trait;
use sqlx::PgPool;
use logisticos_types::{Coordinates, DriverId, TenantId};
use crate::domain::repositories::{DriverAvailabilityRepository, AvailableDriver};

/// Reads from the `driver_ops.drivers` and `driver_ops.driver_locations` tables
/// (cross-schema read — driver-ops schema is visible in the same PostgreSQL instance).
/// In a true microservices deployment this would call the driver-ops API or read
/// from an event-replicated materialized view.
pub struct PgDriverAvailabilityRepository {
    pool: PgPool,
}

impl PgDriverAvailabilityRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct AvailableDriverRow {
    driver_id:         uuid::Uuid,
    first_name:        String,
    last_name:         String,
    vehicle_type:      Option<String>,
    lat:               f64,
    lng:               f64,
    distance_meters:   f64,
    active_stop_count: i64,
    carrier_id:        Option<uuid::Uuid>,
}

#[async_trait]
impl DriverAvailabilityRepository for PgDriverAvailabilityRepository {
    async fn find_available_near(
        &self,
        tenant_id: &TenantId,
        coords: Coordinates,
        radius_km: f64,
    ) -> anyhow::Result<Vec<AvailableDriver>> {
        // Uses PostGIS ST_DWithin for spatial proximity filtering.
        // Joins with dispatch.driver_assignments to exclude drivers with active routes.
        // stop_count comes from dispatch.route_stops for loaded-driver awareness.
        // Use driver_latest_locations view (DISTINCT ON driver_id, ordered by recorded_at DESC)
        // to get each driver's most recent GPS fix. All FK references use d.user_id (identity
        // user UUID); driver_ops migration 0014 enforces drivers.id = user_id.
        let rows = sqlx::query_as::<_, AvailableDriverRow>(
            r#"
            SELECT
                d.user_id               AS driver_id,
                d.first_name,
                d.last_name,
                d.vehicle_type,
                d.carrier_id,
                COALESCE(dl.lat, 0.0)   AS lat,
                COALESCE(dl.lng, 0.0)   AS lng,
                CASE
                    WHEN dl.driver_id IS NOT NULL THEN
                        ST_Distance(
                            geography(ST_SetSRID(ST_MakePoint(dl.lng, dl.lat), 4326)),
                            ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography
                        )
                    ELSE 999999999.0
                END                     AS distance_meters,
                COALESCE(stop_counts.cnt, 0) AS active_stop_count
            FROM driver_ops.drivers d
            -- LEFT JOIN so drivers with no recent GPS fix are still returned
            -- (they appear last in scoring due to 999999999 m distance).
            LEFT JOIN driver_ops.driver_latest_locations dl
                   ON dl.driver_id = d.user_id
                  AND dl.recorded_at > NOW() - INTERVAL '10 minutes'
            LEFT JOIN (
                SELECT da.driver_id, COUNT(rs.id) AS cnt
                FROM dispatch.driver_assignments da
                JOIN dispatch.routes r ON r.id = da.route_id
                JOIN dispatch.route_stops rs ON rs.route_id = r.id
                WHERE da.status IN ('pending', 'accepted')
                  AND r.status = 'in_progress'
                GROUP BY da.driver_id
            ) stop_counts ON stop_counts.driver_id = d.user_id
            WHERE d.tenant_id = $1
              AND d.is_active = true
              AND d.status = 'available'
              AND (
                  dl.driver_id IS NULL
                  OR ST_DWithin(
                      geography(ST_SetSRID(ST_MakePoint(dl.lng, dl.lat), 4326)),
                      ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography,
                      $4
                  )
              )
              -- A store's riders take only their own store's jobs
              AND NOT EXISTS (
                  SELECT 1 FROM dispatch.store_projection sp
                  WHERE sp.carrier_id = d.carrier_id AND sp.tenant_id = d.tenant_id
              )
              -- Exclude drivers already assigned to an active route
              AND NOT EXISTS (
                  SELECT 1 FROM dispatch.driver_assignments da2
                  WHERE da2.driver_id = d.user_id
                    AND da2.status IN ('pending', 'accepted')
              )
            ORDER BY distance_meters ASC
            "#
        )
        .bind(tenant_id.inner())
        .bind(coords.lng)  // ST_MakePoint(lng, lat) — PostGIS convention
        .bind(coords.lat)
        .bind(radius_km * 1000.0)  // Convert km to meters for ST_DWithin geography
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| AvailableDriver {
            driver_id: DriverId::from_uuid(r.driver_id),
            name: format!("{} {}", r.first_name, r.last_name),
            distance_km: r.distance_meters / 1000.0,
            location: Coordinates { lat: r.lat, lng: r.lng },
            active_stop_count: r.active_stop_count as u32,
            vehicle_type: r.vehicle_type,
            carrier_id: r.carrier_id,
        }).collect())
    }

    async fn gig_rate_cents(&self, driver_id: &DriverId) -> anyhow::Result<Option<i64>> {
        let row: Option<(String, i32)> = sqlx::query_as(
            "SELECT driver_type, per_delivery_rate_cents
             FROM driver_ops.drivers WHERE user_id = $1",
        )
        .bind(driver_id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(t, rate)| (t == "part_time").then_some(i64::from(rate))))
    }

    async fn carrier_id(&self, driver_id: &DriverId) -> anyhow::Result<Option<uuid::Uuid>> {
        // Keyed on user_id, which is what dispatch holds as a driver id (ADR-0015).
        let carrier: Option<Option<uuid::Uuid>> = sqlx::query_scalar(
            "SELECT carrier_id FROM driver_ops.drivers WHERE user_id = $1",
        )
        .bind(driver_id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(carrier.flatten())
    }
    async fn marketplace_driver(&self, driver_id: &DriverId) -> anyhow::Result<Option<crate::domain::repositories::MarketplaceDriverRow>> {
        // Keyed on user_id, which is what dispatch holds as a driver id (ADR-0015).
        let row: Option<(uuid::Uuid, Option<uuid::Uuid>, bool)> = sqlx::query_as(
            "SELECT tenant_id, carrier_id, is_active FROM driver_ops.drivers WHERE user_id = $1",
        )
        .bind(driver_id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(tenant_id, carrier_id, is_active)| crate::domain::repositories::MarketplaceDriverRow {
            tenant_id, carrier_id, is_active,
        }))
    }

    async fn profile_tenant(&self, driver_id: &DriverId) -> anyhow::Result<Option<uuid::Uuid>> {
        Ok(sqlx::query_scalar("SELECT tenant_id FROM dispatch.driver_profiles WHERE id = $1")
            .bind(driver_id.inner())
            .fetch_optional(&self.pool)
            .await?)
    }
}
