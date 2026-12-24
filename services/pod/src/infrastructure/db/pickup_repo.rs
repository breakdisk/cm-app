use async_trait::async_trait;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;
use crate::domain::{
    entities::{ProofOfPickup, PopStatus},
    events::OutboxEvent,
    repositories::{PickupRepository, ProofConflict},
};
use super::outbox;

pub struct PgPickupRepository {
    pool: PgPool,
}

impl PgPickupRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct PopRow {
    id:                     Uuid,
    tenant_id:              Uuid,
    shipment_id:            Uuid,
    task_id:                Uuid,
    driver_id:              Uuid,
    status:                 String,
    capture_lat:            f64,
    capture_lng:            f64,
    geofence_verified:      bool,
    out_of_bounds_handover: bool,
    photo_s3_key:           Option<String>,
    photo_size_bytes:       Option<i64>,
    actual_weight_g:        Option<i64>,
    declared_weight_g:      Option<i64>,
    barcode_scanned:        bool,
    scanned_barcode:        Option<String>,
    service_code:           String,
    declared_value_cents:   Option<i64>,
    cash_collected_cents:   Option<i64>,
    due_cents:              Option<i64>,
    due_currency:           Option<String>,
    verified_length_cm:     Option<f64>,
    verified_width_cm:      Option<f64>,
    verified_height_cm:     Option<f64>,
    verified_cbm:           Option<f64>,
    volumetric_weight_kg:   Option<f64>,
    box_quantity:           Option<i32>,
    dimension_integrity:    Option<String>,
    device_timestamp:       Option<chrono::DateTime<chrono::Utc>>,
    captured_at:            chrono::DateTime<chrono::Utc>,
    created_at:             chrono::DateTime<chrono::Utc>,
}

impl From<PopRow> for ProofOfPickup {
    fn from(r: PopRow) -> Self {
        ProofOfPickup {
            id:                     r.id,
            tenant_id:              r.tenant_id,
            shipment_id:            r.shipment_id,
            task_id:                r.task_id,
            driver_id:              r.driver_id,
            status:                 if r.status == "submitted" { PopStatus::Submitted } else { PopStatus::Draft },
            capture_lat:            r.capture_lat,
            capture_lng:            r.capture_lng,
            geofence_verified:      r.geofence_verified,
            out_of_bounds_handover: r.out_of_bounds_handover,
            photo_s3_key:           r.photo_s3_key,
            photo_size_bytes:       r.photo_size_bytes.map(|v| v as u64),
            actual_weight_g:        r.actual_weight_g,
            declared_weight_g:      r.declared_weight_g,
            barcode_scanned:        r.barcode_scanned,
            scanned_barcode:        r.scanned_barcode,
            service_code:           r.service_code,
            declared_value_cents:   r.declared_value_cents,
            cash_collected_cents:   r.cash_collected_cents,
            due_cents:              r.due_cents,
            due_currency:           r.due_currency,
            verified_length_cm:     r.verified_length_cm,
            verified_width_cm:      r.verified_width_cm,
            verified_height_cm:     r.verified_height_cm,
            verified_cbm:           r.verified_cbm,
            volumetric_weight_kg:   r.volumetric_weight_kg,
            box_quantity:           r.box_quantity,
            dimension_integrity:    r.dimension_integrity,
            device_timestamp:       r.device_timestamp,
            captured_at:            r.captured_at,
            created_at:             r.created_at,
        }
    }
}

const SELECT_COLS: &str = r#"
    id, tenant_id, shipment_id, task_id, driver_id, status,
    capture_lat, capture_lng, geofence_verified, out_of_bounds_handover,
    photo_s3_key, photo_size_bytes,
    actual_weight_g, declared_weight_g,
    barcode_scanned, scanned_barcode,
    COALESCE(service_code, 'standard') AS service_code,
    declared_value_cents, cash_collected_cents, due_cents, due_currency,
    verified_length_cm, verified_width_cm, verified_height_cm,
    verified_cbm, volumetric_weight_kg, box_quantity, dimension_integrity,
    device_timestamp, captured_at, created_at
"#;

#[async_trait]
impl PickupRepository for PgPickupRepository {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        let sql = format!("SELECT {SELECT_COLS} FROM pod.proofs_of_pickup WHERE id = $1 AND tenant_id = $2");
        let row = sqlx::query_as::<_, PopRow>(&sql)
            .bind(id)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(ProofOfPickup::from))
    }

    async fn find_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM pod.proofs_of_pickup \
             WHERE shipment_id = $1 AND tenant_id = $2 ORDER BY created_at DESC LIMIT 1"
        );
        let row = sqlx::query_as::<_, PopRow>(&sql)
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(ProofOfPickup::from))
    }

    async fn find_completed_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        // The unique partial index `uq_pop_tenant_shipment_submitted` on (tenant_id, shipment_id)
        // WHERE status = 'submitted' guarantees at most one row matches.
        let sql = format!(
            "SELECT {SELECT_COLS} FROM pod.proofs_of_pickup \
             WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'submitted' LIMIT 1"
        );
        let row = sqlx::query_as::<_, PopRow>(&sql)
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(ProofOfPickup::from))
    }

    async fn save(&self, pop: &ProofOfPickup) -> anyhow::Result<()> {
        if upsert(&self.pool, pop).await? == 0 {
            return Err(ProofConflict(pop.id).into());
        }
        Ok(())
    }

    async fn save_submitted(&self, pop: &ProofOfPickup, event: &OutboxEvent) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        if upsert(&mut *tx, pop).await? == 0 {
            return Ok(false);
        }
        outbox::insert(&mut tx, event).await?;
        tx.commit().await?;
        Ok(true)
    }
}

async fn upsert<'e>(
    executor: impl PgExecutor<'e>,
    pop: &ProofOfPickup,
) -> anyhow::Result<u64> {
    let status = if pop.status == PopStatus::Submitted { "submitted" } else { "draft" };
    let sql = r#"INSERT INTO pod.proofs_of_pickup AS p
               (id, tenant_id, shipment_id, task_id, driver_id, status,
                capture_lat, capture_lng, geofence_verified, out_of_bounds_handover,
                photo_s3_key, photo_size_bytes,
                actual_weight_g, declared_weight_g,
                barcode_scanned, scanned_barcode,
                service_code, declared_value_cents,
                verified_length_cm, verified_width_cm, verified_height_cm,
                verified_cbm, volumetric_weight_kg, box_quantity, dimension_integrity,
                device_timestamp, captured_at, created_at, cash_collected_cents,
                due_cents, due_currency)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,
                   $19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31)
           ON CONFLICT (id) DO UPDATE SET
               status                 = EXCLUDED.status,
               photo_s3_key           = EXCLUDED.photo_s3_key,
               photo_size_bytes       = EXCLUDED.photo_size_bytes,
               actual_weight_g        = EXCLUDED.actual_weight_g,
               declared_weight_g      = EXCLUDED.declared_weight_g,
               barcode_scanned        = EXCLUDED.barcode_scanned,
               scanned_barcode        = EXCLUDED.scanned_barcode,
               out_of_bounds_handover = EXCLUDED.out_of_bounds_handover,
               service_code           = EXCLUDED.service_code,
               declared_value_cents   = EXCLUDED.declared_value_cents,
               cash_collected_cents   = EXCLUDED.cash_collected_cents,
               due_cents              = EXCLUDED.due_cents,
               due_currency           = EXCLUDED.due_currency,
               verified_length_cm     = EXCLUDED.verified_length_cm,
               verified_width_cm      = EXCLUDED.verified_width_cm,
               verified_height_cm     = EXCLUDED.verified_height_cm,
               verified_cbm           = EXCLUDED.verified_cbm,
               volumetric_weight_kg   = EXCLUDED.volumetric_weight_kg,
               box_quantity           = EXCLUDED.box_quantity,
               dimension_integrity    = EXCLUDED.dimension_integrity,
               device_timestamp       = EXCLUDED.device_timestamp
           WHERE p.status = 'draft'"#;
    let done = sqlx::query(sql)
    .bind(pop.id)
    .bind(pop.tenant_id)
    .bind(pop.shipment_id)
    .bind(pop.task_id)
    .bind(pop.driver_id)
    .bind(status)
    .bind(pop.capture_lat)
    .bind(pop.capture_lng)
    .bind(pop.geofence_verified)
    .bind(pop.out_of_bounds_handover)
    .bind(&pop.photo_s3_key)
    .bind(pop.photo_size_bytes.map(|v| v as i64))
    .bind(pop.actual_weight_g)
    .bind(pop.declared_weight_g)
    .bind(pop.barcode_scanned)
    .bind(&pop.scanned_barcode)
    .bind(&pop.service_code)
    .bind(pop.declared_value_cents)
    .bind(pop.verified_length_cm)
    .bind(pop.verified_width_cm)
    .bind(pop.verified_height_cm)
    .bind(pop.verified_cbm)
    .bind(pop.volumetric_weight_kg)
    .bind(pop.box_quantity)
    .bind(&pop.dimension_integrity)
    .bind(pop.device_timestamp)
    .bind(pop.captured_at)
    .bind(pop.created_at)
    .bind(pop.cash_collected_cents)
    .bind(pop.due_cents)
    .bind(&pop.due_currency)
    .execute(executor)
    .await.map_err(|e| super::save_failure(e, pop.id))?;
    Ok(done.rows_affected())
}
