use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use logisticos_events::payloads::ShipmentStatusChanged;
use logisticos_types::TenantId;

use crate::domain::{entities::TrackingRecord, repositories::{NewFeedback, TrackingRepository}};

#[derive(sqlx::FromRow)]
struct TrackingRow {
    shipment_id:         Uuid,
    tenant_id:           Uuid,
    tracking_number:     String,
    current_status:      String,
    status_history:      serde_json::Value,
    origin_address:      String,
    destination_address: String,
    driver_id:           Option<Uuid>,
    driver_name:         Option<String>,
    driver_phone:        Option<String>,
    driver_position:     Option<serde_json::Value>,
    estimated_delivery:  Option<chrono::DateTime<chrono::Utc>>,
    delivered_at:        Option<chrono::DateTime<chrono::Utc>>,
    pod_id:              Option<Uuid>,
    recipient_name:      Option<String>,
    attempt_number:      i16,
    next_attempt_at:     Option<chrono::DateTime<chrono::Utc>>,
    reschedule_count:    i32,
    created_at:          chrono::DateTime<chrono::Utc>,
    updated_at:          chrono::DateTime<chrono::Utc>,
    owner_id:            Option<Uuid>,
    status_version:      i64,
    failure_reason:      Option<String>,
}

macro_rules! select_tracking {
    ($tail:literal) => {
        concat!(
            "SELECT shipment_id, tenant_id, tracking_number, current_status, \
                    status_history, origin_address, destination_address, \
                    driver_id, driver_name, driver_phone, \
                    driver_position, estimated_delivery, delivered_at, \
                    pod_id, recipient_name, attempt_number, next_attempt_at, \
                    reschedule_count, created_at, updated_at, owner_id, \
                    status_version, failure_reason \
             FROM tracking.shipment_tracking ",
            $tail
        )
    };
}

impl TryFrom<TrackingRow> for TrackingRecord {
    type Error = anyhow::Error;

    fn try_from(r: TrackingRow) -> Result<Self, Self::Error> {
        use crate::domain::entities::TrackingStatus;
        let status: TrackingStatus = serde_json::from_value(serde_json::Value::String(r.current_status))?;
        let status_history = serde_json::from_value(r.status_history)?;
        let driver_position = r.driver_position.map(serde_json::from_value).transpose()?;

        Ok(TrackingRecord {
            shipment_id:         r.shipment_id,
            tenant_id:           TenantId::from_uuid(r.tenant_id),
            tracking_number:     r.tracking_number,
            owner_id:            r.owner_id,
            current_status:      status,
            status_history,
            origin_address:      r.origin_address,
            destination_address: r.destination_address,
            driver_id:           r.driver_id,
            driver_name:         r.driver_name,
            driver_phone:        r.driver_phone,
            driver_position,
            estimated_delivery:  r.estimated_delivery,
            delivered_at:        r.delivered_at,
            pod_id:              r.pod_id,
            recipient_name:      r.recipient_name,
            attempt_number:      r.attempt_number as u8,
            next_attempt_at:     r.next_attempt_at,
            reschedule_count:    r.reschedule_count,
            status_version:      r.status_version,
            failure_reason:      r.failure_reason,
            created_at:          r.created_at,
            updated_at:          r.updated_at,
        })
    }
}

pub struct PgTrackingRepository {
    pool: PgPool,
}

impl PgTrackingRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

/// Orders `create` and `announce` for a shipment, whose row may not exist yet.
async fn lock_shipment(conn: &mut PgConnection, shipment_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('tracking.shipment:' || $1::text))")
        .bind(shipment_id)
        .execute(conn)
        .await?;
    Ok(())
}

async fn lock_record(conn: &mut PgConnection, shipment_id: Uuid) -> anyhow::Result<Option<TrackingRecord>> {
    let row = sqlx::query_as::<_, TrackingRow>(select_tracking!("WHERE shipment_id = $1 FOR UPDATE"))
        .bind(shipment_id)
        .fetch_optional(conn)
        .await?;
    row.map(TrackingRecord::try_from).transpose()
}

fn status_text(record: &TrackingRecord) -> anyhow::Result<String> {
    match serde_json::to_value(&record.current_status)? {
        serde_json::Value::String(s) => Ok(s),
        other => anyhow::bail!("tracking status is not a string: {other}"),
    }
}

async fn insert(conn: &mut PgConnection, r: &TrackingRecord) -> anyhow::Result<()> {
    sqlx::query(
        r#"
        INSERT INTO tracking.shipment_tracking (
            shipment_id, tenant_id, tracking_number, current_status,
            status_history, origin_address, destination_address,
            driver_id, driver_name, driver_phone,
            driver_position, estimated_delivery, delivered_at,
            pod_id, recipient_name, attempt_number, next_attempt_at,
            reschedule_count, created_at, updated_at, owner_id,
            status_version, failure_reason
        ) VALUES (
            $1, $2, $3, $4,
            $5, $6, $7,
            $8, $9, $10,
            $11, $12, $13,
            $14, $15, $16, $17,
            $18, $19, $20, $21,
            $22, $23
        )
        ON CONFLICT (shipment_id) DO NOTHING
        "#,
    )
    .bind(r.shipment_id)
    .bind(r.tenant_id.inner())
    .bind(&r.tracking_number)
    .bind(status_text(r)?)
    .bind(serde_json::to_value(&r.status_history)?)
    .bind(&r.origin_address)
    .bind(&r.destination_address)
    .bind(r.driver_id)
    .bind(&r.driver_name)
    .bind(&r.driver_phone)
    .bind(r.driver_position.as_ref().map(serde_json::to_value).transpose()?)
    .bind(r.estimated_delivery)
    .bind(r.delivered_at)
    .bind(r.pod_id)
    .bind(&r.recipient_name)
    .bind(i16::from(r.attempt_number))
    .bind(r.next_attempt_at)
    .bind(r.reschedule_count)
    .bind(r.created_at)
    .bind(r.updated_at)
    .bind(r.owner_id)
    .bind(r.status_version)
    .bind(&r.failure_reason)
    .execute(conn)
    .await?;
    Ok(())
}

/// Write what events change. The caller holds the row lock. `reschedule_count`
/// is the customer's alone.
async fn write_back(conn: &mut PgConnection, r: &TrackingRecord) -> anyhow::Result<()> {
    sqlx::query(
        r#"
        UPDATE tracking.shipment_tracking SET
            current_status     = $2,
            status_history     = $3,
            driver_id          = $4,
            driver_name        = $5,
            driver_phone       = $6,
            driver_position    = $7,
            estimated_delivery = $8,
            delivered_at       = $9,
            pod_id             = $10,
            recipient_name     = $11,
            attempt_number     = $12,
            next_attempt_at    = $13,
            status_version     = $14,
            failure_reason     = $15,
            updated_at         = $16
        WHERE shipment_id = $1
        "#,
    )
    .bind(r.shipment_id)
    .bind(status_text(r)?)
    .bind(serde_json::to_value(&r.status_history)?)
    .bind(r.driver_id)
    .bind(&r.driver_name)
    .bind(&r.driver_phone)
    .bind(r.driver_position.as_ref().map(serde_json::to_value).transpose()?)
    .bind(r.estimated_delivery)
    .bind(r.delivered_at)
    .bind(r.pod_id)
    .bind(&r.recipient_name)
    .bind(i16::from(r.attempt_number))
    .bind(r.next_attempt_at)
    .bind(r.status_version)
    .bind(&r.failure_reason)
    .bind(r.updated_at)
    .execute(conn)
    .await?;
    Ok(())
}

#[async_trait]
impl TrackingRepository for PgTrackingRepository {
    async fn find_by_shipment_id(&self, shipment_id: Uuid) -> anyhow::Result<Option<TrackingRecord>> {
        let row = sqlx::query_as::<_, TrackingRow>(
            select_tracking!("WHERE shipment_id = $1")
        )
        .bind(shipment_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(TrackingRecord::try_from).transpose()
    }

    async fn find_by_tracking_number(&self, tracking_number: &str) -> anyhow::Result<Option<TrackingRecord>> {
        let row = sqlx::query_as::<_, TrackingRow>(
            select_tracking!("WHERE tracking_number = $1")
        )
        .bind(tracking_number)
        .fetch_optional(&self.pool)
        .await?;
        row.map(TrackingRecord::try_from).transpose()
    }

    async fn list_by_tenant(
        &self,
        tenant_id: &TenantId,
        owner_id: Option<Uuid>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<TrackingRecord>> {
        let rows = sqlx::query_as::<_, TrackingRow>(
            select_tracking!(
                "WHERE tenant_id = $1 \
                   AND ($4::uuid IS NULL OR owner_id = $4) \
                 ORDER BY created_at DESC \
                 LIMIT $2 OFFSET $3"
            )
        )
        .bind(tenant_id.inner())
        .bind(limit)
        .bind(offset)
        .bind(owner_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TrackingRecord::try_from).collect()
    }

    async fn create(&self, record: &TrackingRecord) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_shipment(&mut tx, record.shipment_id).await?;
        insert(&mut tx, record).await?;

        if let Some(mut stored) = lock_record(&mut tx, record.shipment_id).await? {
            let tenant_id = stored.tenant_id.inner();
            let early = sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT change FROM tracking.early_status_changes \
                 WHERE shipment_id = $1 AND tenant_id = $2 ORDER BY version",
            )
            .bind(stored.shipment_id)
            .bind(tenant_id)
            .fetch_all(&mut *tx)
            .await?;

            if !early.is_empty() {
                for change in early {
                    let change: ShipmentStatusChanged = serde_json::from_value(change)?;
                    // The record was made after this happened; "Order placed"
                    // must not read as the later of the two.
                    if let Some(first) = stored.status_history.first_mut() {
                        first.occurred_at = first.occurred_at.min(change.occurred_at);
                    }
                    stored.announce(&change);
                }
                write_back(&mut tx, &stored).await?;
                sqlx::query(
                    "DELETE FROM tracking.early_status_changes \
                     WHERE shipment_id = $1 AND tenant_id = $2",
                )
                .bind(stored.shipment_id)
                .bind(tenant_id)
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    async fn announce(&self, tenant_id: Uuid, change: &ShipmentStatusChanged) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_shipment(&mut tx, change.shipment_id).await?;

        match lock_record(&mut tx, change.shipment_id).await? {
            Some(record) if record.tenant_id.inner() != tenant_id => {
                tracing::warn!(
                    shipment_id = %change.shipment_id, %tenant_id,
                    "status change announced for another tenant's shipment, ignored"
                );
            }
            Some(mut record) => {
                let before = record.status_version;
                record.announce(change);
                if record.status_version != before {
                    write_back(&mut tx, &record).await?;
                }
            }
            None => {
                sqlx::query(
                    "DELETE FROM tracking.early_status_changes \
                     WHERE received_at < NOW() - INTERVAL '30 days'",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO tracking.early_status_changes \
                         (tenant_id, shipment_id, version, change) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (shipment_id, version) DO NOTHING",
                )
                .bind(tenant_id)
                .bind(change.shipment_id)
                .bind(change.version)
                .bind(serde_json::to_value(change)?)
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    async fn update(
        &self,
        shipment_id: Uuid,
        change: &mut (dyn for<'r> FnMut(&'r mut TrackingRecord) + Send),
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(mut record) = lock_record(&mut tx, shipment_id).await? else {
            return Ok(false);
        };
        let before = record.clone();
        change(&mut record);
        if record != before {
            write_back(&mut tx, &record).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn reschedule(
        &self,
        tracking_number: &str,
        preferred_date: chrono::NaiveDate,
        preferred_time_slot: Option<&str>,
        reason: &str,
    ) -> anyhow::Result<()> {
        let hour: u32 = match preferred_time_slot {
            Some("afternoon") => 13,
            _ => 9, // "morning", "anytime", or None → 09:00 UTC
        };
        let next_attempt = preferred_date
            .and_hms_opt(hour, 0, 0)
            .map(|dt| chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(dt, chrono::Utc));
        let now = chrono::Utc::now();

        sqlx::query(
            r#"
            UPDATE tracking.shipment_tracking
            SET reschedule_count = reschedule_count + 1,
                next_attempt_at  = $1,
                updated_at       = $2
            WHERE tracking_number = $3
            "#
        )
        .bind(next_attempt)
        .bind(now)
        .bind(tracking_number)
        .execute(&self.pool)
        .await?;

        // Look up shipment_id and tenant_id for the event insert.
        let ids = sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT shipment_id, tenant_id FROM tracking.shipment_tracking WHERE tracking_number = $1"
        )
        .bind(tracking_number)
        .fetch_optional(&self.pool)
        .await?;

        if let Some((shipment_id, tenant_id)) = ids {
            sqlx::query(
                r#"
                INSERT INTO delivery_experience.tracking_events
                    (id, tenant_id, shipment_id, tracking_number, event_type, description, occurred_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                "#
            )
            .bind(Uuid::new_v4())
            .bind(tenant_id)
            .bind(shipment_id)
            .bind(tracking_number)
            .bind("reschedule_requested")
            .bind(format!("Delivery rescheduled: {reason}"))
            .bind(now)
            .execute(&self.pool)
            .await?;
        }

        Ok(())
    }

    async fn save_feedback(&self, f: &NewFeedback) -> anyhow::Result<bool> {
        // One row per shipment: the partial unique index from migration 0010
        // turns a second submission into a no-op instead of an overwrite.
        let res = sqlx::query(
            r#"INSERT INTO delivery_experience.feedback
                   (tenant_id, shipment_id, driver_id, tracking_number, rating, tags, comments)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (shipment_id) WHERE shipment_id IS NOT NULL DO NOTHING"#,
        )
        .bind(f.tenant_id)
        .bind(f.shipment_id)
        .bind(f.driver_id)
        .bind(&f.tracking_number)
        .bind(f.rating)
        .bind(&f.tags)
        .bind(f.comments.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    async fn confirm_customer_receipt(&self, tracking_number: &str) -> anyhow::Result<()> {
        sqlx::query(
            r#"UPDATE tracking.shipment_tracking
               SET customer_confirmed_at = NOW(),
                   updated_at           = NOW()
               WHERE tracking_number = $1"#,
        )
        .bind(tracking_number)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn record_receipt_email_request(
        &self,
        tracking_number: &str,
        email: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO tracking.receipt_email_requests
                   (tracking_number, email, requested_at)
               VALUES ($1, $2, NOW())
               ON CONFLICT (tracking_number)
               DO UPDATE SET email        = EXCLUDED.email,
                             requested_at = NOW()"#,
        )
        .bind(tracking_number)
        .bind(email)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
