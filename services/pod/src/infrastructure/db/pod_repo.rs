use async_trait::async_trait;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;
use serde_json;
use crate::domain::{
    entities::{ProofOfDelivery, PodStatus, PodPhoto},
    events::OutboxEvent,
    repositories::{PodRepository, ProofConflict},
};
use super::outbox;

pub struct PgPodRepository {
    pool: PgPool,
}

impl PgPodRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct PodRow {
    id:                     Uuid,
    tenant_id:              Uuid,
    shipment_id:            Uuid,
    task_id:                Uuid,
    driver_id:              Uuid,
    status:                 String,
    signature_data:         Option<String>,
    recipient_name:         String,
    photos:                 serde_json::Value,   // JSONB array of PodPhoto
    capture_lat:            f64,
    capture_lng:            f64,
    geofence_verified:      bool,
    out_of_bounds_handover: bool,
    device_timestamp:       Option<chrono::DateTime<chrono::Utc>>,
    otp_verified:           bool,
    otp_id:                 Option<Uuid>,
    cod_collected_cents:    Option<i64>,
    requires_photo:         bool,
    requires_signature:     bool,
    pin_exception:          Option<String>,
    service_code:           Option<String>,
    due_cents:              Option<i64>,
    due_currency:           Option<String>,
    captured_at:            chrono::DateTime<chrono::Utc>,
    created_at:             chrono::DateTime<chrono::Utc>,
}

fn parse_status(s: &str) -> PodStatus {
    match s {
        "submitted" => PodStatus::Submitted,
        "verified"  => PodStatus::Verified,
        "disputed"  => PodStatus::Disputed,
        _           => PodStatus::Draft,
    }
}

fn status_str(s: PodStatus) -> &'static str {
    match s {
        PodStatus::Draft      => "draft",
        PodStatus::Submitted  => "submitted",
        PodStatus::Verified   => "verified",
        PodStatus::Disputed   => "disputed",
    }
}

impl From<PodRow> for ProofOfDelivery {
    fn from(r: PodRow) -> Self {
        let photos: Vec<PodPhoto> = serde_json::from_value(r.photos).unwrap_or_default();
        ProofOfDelivery {
            id:                     r.id,
            tenant_id:              r.tenant_id,
            shipment_id:            r.shipment_id,
            task_id:                r.task_id,
            driver_id:              r.driver_id,
            status:                 parse_status(&r.status),
            signature_data:         r.signature_data,
            recipient_name:         r.recipient_name,
            photos,
            capture_lat:            r.capture_lat,
            capture_lng:            r.capture_lng,
            geofence_verified:      r.geofence_verified,
            out_of_bounds_handover: r.out_of_bounds_handover,
            device_timestamp:       r.device_timestamp,
            otp_verified:           r.otp_verified,
            otp_id:                 r.otp_id,
            cod_collected_cents:    r.cod_collected_cents,
            requires_photo:         r.requires_photo,
            requires_signature:     r.requires_signature,
            pin_exception:          r.pin_exception,
            service_code:           r.service_code,
            due_cents:              r.due_cents,
            due_currency:           r.due_currency,
            captured_at:            r.captured_at,
            created_at:             r.created_at,
        }
    }
}

#[async_trait]
impl PodRepository for PgPodRepository {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfDelivery>> {
        let row = sqlx::query_as::<_, PodRow>(
            r#"SELECT id, tenant_id, shipment_id, task_id, driver_id, status,
                      signature_data, recipient_name, photos,
                      capture_lat, capture_lng, geofence_verified,
                      COALESCE(out_of_bounds_handover, false) AS out_of_bounds_handover,
                      device_timestamp,
                      otp_verified, otp_id, cod_collected_cents,
                      requires_photo, requires_signature, pin_exception,
                      service_code, due_cents, due_currency,
                      captured_at, created_at
               FROM pod.proofs WHERE id = $1 AND tenant_id = $2"#
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(ProofOfDelivery::from))
    }

    async fn find_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfDelivery>> {
        let row = sqlx::query_as::<_, PodRow>(
            r#"SELECT id, tenant_id, shipment_id, task_id, driver_id, status,
                      signature_data, recipient_name, photos,
                      capture_lat, capture_lng, geofence_verified,
                      COALESCE(out_of_bounds_handover, false) AS out_of_bounds_handover,
                      device_timestamp,
                      otp_verified, otp_id, cod_collected_cents,
                      requires_photo, requires_signature, pin_exception,
                      service_code, due_cents, due_currency,
                      captured_at, created_at
               FROM pod.proofs WHERE shipment_id = $1 AND tenant_id = $2
               ORDER BY created_at DESC LIMIT 1"#
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(ProofOfDelivery::from))
    }

    async fn save(&self, pod: &ProofOfDelivery) -> anyhow::Result<()> {
        if upsert(&self.pool, pod).await? == 0 {
            return Err(ProofConflict(pod.id).into());
        }
        Ok(())
    }

    async fn replace_draft(&self, draft: Uuid, pod: &ProofOfDelivery) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM pod.proofs WHERE id = $1 AND tenant_id = $2 AND shipment_id = $3 AND status = 'draft'",
        )
        .bind(draft)
        .bind(pod.tenant_id)
        .bind(pod.shipment_id)
        .execute(&mut *tx)
        .await?;
        // A submitted one is still there and conflicts here.
        if upsert(&mut *tx, pod).await? == 0 {
            return Err(ProofConflict(pod.id).into());
        }
        tx.commit().await?;
        Ok(())
    }

    async fn save_submitted(&self, pod: &ProofOfDelivery, event: &OutboxEvent) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        if upsert(&mut *tx, pod).await? == 0 {
            return Ok(false);
        }
        outbox::insert(&mut tx, event).await?;
        tx.commit().await?;
        Ok(true)
    }
}

async fn upsert<'e>(
    executor: impl PgExecutor<'e>,
    pod: &ProofOfDelivery,
) -> anyhow::Result<u64> {
    let status = status_str(pod.status);
    let photos = serde_json::to_value(&pod.photos)?;
    let sql = r#"INSERT INTO pod.proofs AS p
               (id, tenant_id, shipment_id, task_id, driver_id, status,
                signature_data, recipient_name, photos,
                capture_lat, capture_lng, geofence_verified,
                out_of_bounds_handover, device_timestamp,
                otp_verified, otp_id, cod_collected_cents,
                requires_photo, requires_signature,
                captured_at, created_at, pin_exception,
                service_code, due_cents, due_currency)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25)
           ON CONFLICT (id) DO UPDATE SET
               status                 = EXCLUDED.status,
               signature_data         = EXCLUDED.signature_data,
               photos                 = EXCLUDED.photos,
               out_of_bounds_handover = EXCLUDED.out_of_bounds_handover,
               device_timestamp       = EXCLUDED.device_timestamp,
               otp_verified           = EXCLUDED.otp_verified,
               otp_id                 = EXCLUDED.otp_id,
               cod_collected_cents    = EXCLUDED.cod_collected_cents,
               pin_exception          = EXCLUDED.pin_exception
           WHERE p.status = 'draft'"#;
    let done = sqlx::query(sql)
    .bind(pod.id)
    .bind(pod.tenant_id)
    .bind(pod.shipment_id)
    .bind(pod.task_id)
    .bind(pod.driver_id)
    .bind(status)
    .bind(&pod.signature_data)
    .bind(&pod.recipient_name)
    .bind(photos)
    .bind(pod.capture_lat)
    .bind(pod.capture_lng)
    .bind(pod.geofence_verified)
    .bind(pod.out_of_bounds_handover)
    .bind(pod.device_timestamp)
    .bind(pod.otp_verified)
    .bind(pod.otp_id)
    .bind(pod.cod_collected_cents)
    .bind(pod.requires_photo)
    .bind(pod.requires_signature)
    .bind(pod.captured_at)
    .bind(pod.created_at)
    .bind(&pod.pin_exception)
    .bind(&pod.service_code)
    .bind(pod.due_cents)
    .bind(&pod.due_currency)
    .execute(executor)
    .await.map_err(|e| super::save_failure(e, pod.id))?;
    Ok(done.rows_affected())
}
