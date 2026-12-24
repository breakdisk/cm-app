use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::{PgPool, Row};
use logisticos_types::{DriverId, TenantId, Address, Coordinates};
use uuid::Uuid;
use crate::domain::{
    entities::{DriverTask, TaskStatus, TaskType},
    repositories::{DailyEarning, EarningEntry, ManifestEntry, TaskRepository, TaskEnded, TenantTaskSummary},
};

pub struct PgTaskRepository {
    pool: PgPool,
}

impl PgTaskRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct TaskRow {
    id:                   Uuid,
    driver_id:            Uuid,
    route_id:             Uuid,
    shipment_id:          Uuid,
    task_type:            String,
    sequence:             i32,
    status:               String,
    address_line1:        String,
    address_line2:        Option<String>,
    city:                 String,
    province:             String,
    postal_code:          String,
    country_code:         String,
    lat:                  Option<f64>,
    lng:                  Option<f64>,
    customer_name:        String,
    customer_phone:       String,
    customer_email:       Option<String>,
    customer_id:          Option<Uuid>,
    tracking_number:      Option<String>,
    cod_amount_cents:     Option<i64>,
    special_instructions: Option<String>,
    merchant_name:        String,
    delivery_category:    String,
    weight_grams:         i64,
    pickup_lat:           Option<f64>,
    pickup_lng:           Option<f64>,
    delivery_lat:         Option<f64>,
    delivery_lng:         Option<f64>,
    payout_cents:         Option<i64>,
    pod_id:               Option<Uuid>,
    pop_id:               Option<Uuid>,
    started_at:           Option<chrono::DateTime<chrono::Utc>>,
    completed_at:         Option<chrono::DateTime<chrono::Utc>>,
    failed_reason:        Option<String>,
    grace_expires_at:     Option<chrono::DateTime<chrono::Utc>>,
    waiting_fee_cents:    i64,
}

fn parse_task_status(s: &str) -> TaskStatus {
    match s {
        "pending"     => TaskStatus::Pending,
        "in_progress" => TaskStatus::InProgress,
        "completed"   => TaskStatus::Completed,
        "failed"      => TaskStatus::Failed,
        "skipped"     => TaskStatus::Skipped,
        "cancelled"   => TaskStatus::Cancelled,
        "handed_to_hub" => TaskStatus::HandedToHub,
        // Never read a status this build does not know as open work.
        other => {
            tracing::error!(status = other, "unknown tasks.status; treating as cancelled");
            TaskStatus::Cancelled
        }
    }
}

impl From<TaskRow> for DriverTask {
    fn from(r: TaskRow) -> Self {
        DriverTask {
            id: r.id,
            driver_id: DriverId::from_uuid(r.driver_id),
            route_id: r.route_id,
            shipment_id: r.shipment_id,
            task_type: if r.task_type == "pickup" { TaskType::Pickup } else { TaskType::Delivery },
            sequence: r.sequence,
            status: parse_task_status(&r.status),
            address: Address {
                line1: r.address_line1,
                line2: r.address_line2,
                city: r.city,
                province: r.province,
                postal_code: r.postal_code,
                country_code: r.country_code,
                barangay: None,
                coordinates: match (r.lat, r.lng) {
                    (Some(lat), Some(lng)) => Some(Coordinates { lat, lng }),
                    _ => None,
                },
            },
            customer_name: r.customer_name,
            customer_phone: r.customer_phone,
            customer_email: r.customer_email,
            customer_id: r.customer_id,
            tracking_number: r.tracking_number,
            cod_amount_cents: r.cod_amount_cents,
            special_instructions: r.special_instructions,
            merchant_name: r.merchant_name,
            delivery_category: r.delivery_category,
            weight_grams: r.weight_grams,
            pickup_lat: r.pickup_lat,
            pickup_lng: r.pickup_lng,
            delivery_lat: r.delivery_lat,
            delivery_lng: r.delivery_lng,
            payout_cents: r.payout_cents,
            pod_id: r.pod_id,
            pop_id: r.pop_id,
            started_at: r.started_at,
            completed_at: r.completed_at,
            failed_reason: r.failed_reason,
            grace_expires_at: r.grace_expires_at,
            waiting_fee_cents: r.waiting_fee_cents,
        }
    }
}

#[async_trait]
impl TaskRepository for PgTaskRepository {
    async fn driver_phone_on_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<String>> {
        let phone: Option<String> = sqlx::query_scalar(
            r#"SELECT d.phone
               FROM driver_ops.tasks t
               JOIN driver_ops.drivers d ON d.id = t.driver_id
               WHERE t.shipment_id = $1
                 AND t.status IN ('pending', 'in_progress')
               ORDER BY t.sequence
               LIMIT 1"#,
        )
        .bind(shipment_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(phone.filter(|p| !p.trim().is_empty()))
    }

    async fn driver_holds_job(
        &self,
        tenant_id: Uuid,
        driver_id: Uuid,
        shipment_id: Uuid,
        leg: TaskType,
        task_id: Option<Uuid>,
    ) -> anyhow::Result<bool> {
        let leg = match leg {
            TaskType::Pickup => "pickup",
            TaskType::Delivery => "delivery",
        };
        let holds = sqlx::query_scalar(
            r#"SELECT EXISTS (
                 SELECT 1
                 FROM driver_ops.tasks t
                 JOIN driver_ops.drivers d ON d.id = t.driver_id
                 WHERE d.tenant_id = $1
                   AND t.driver_id = $2
                   AND t.shipment_id = $3
                   AND t.task_type = $4
                   AND ($5::uuid IS NULL OR t.id = $5)
                   AND (
                     t.status IN ('pending', 'in_progress', 'completed')
                     OR (
                       NOT EXISTS (
                         SELECT 1 FROM driver_ops.tasks o
                         WHERE o.shipment_id = t.shipment_id
                           AND o.task_type = t.task_type
                           AND o.driver_id <> t.driver_id
                           AND o.status IN ('pending', 'in_progress', 'completed'))
                       AND NOT EXISTS (
                         SELECT 1 FROM driver_ops.job_drops j
                         WHERE j.driver_id = t.driver_id
                           AND j.shipment_id = t.shipment_id
                           AND j.route_id = t.route_id)
                     )
                   )
               )"#,
        )
        .bind(tenant_id)
        .bind(driver_id)
        .bind(shipment_id)
        .bind(leg)
        .bind(task_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(holds)
    }

    async fn begun_at(&self, id: Uuid) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
        // LEAST skips nulls. A start can be synced long after the fact, and
        // rows older than the column carry the migration time as created_at.
        let at = sqlx::query_scalar("SELECT LEAST(created_at, started_at) FROM driver_ops.tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(at.flatten())
    }

    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<DriverTask>> {
        let row = sqlx::query_as::<_, TaskRow>(
            r#"SELECT id, driver_id, route_id, shipment_id, task_type, sequence, status,
                      address_line1, address_line2, city, province, postal_code, country AS country_code,
                      lat, lng, customer_name, customer_phone, customer_email, customer_id, tracking_number,
                      cod_amount_cents, special_instructions,
                      merchant_name, delivery_category, weight_grams,
                      pickup_lat, pickup_lng, delivery_lat, delivery_lng, payout_cents,
                      pod_id, pop_id, started_at, completed_at, failed_reason,
                      grace_expires_at, waiting_fee_cents
               FROM driver_ops.tasks WHERE id = $1"#
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(DriverTask::from))
    }

    async fn list_by_driver(&self, driver_id: &DriverId) -> anyhow::Result<Vec<DriverTask>> {
        // Direct on t.driver_id. The join through drivers.user_id that used to be
        // here existed only because `drivers.id` and `drivers.user_id` could
        // differ; migration 0014 makes them equal by constraint, so the extra
        // hop bought nothing but a chance for the two paths to disagree.
        let rows = sqlx::query_as::<_, TaskRow>(
            r#"SELECT t.id, t.driver_id, t.route_id, t.shipment_id, t.task_type, t.sequence, t.status,
                      t.address_line1, t.address_line2, t.city, t.province, t.postal_code, t.country AS country_code,
                      t.lat, t.lng, t.customer_name, t.customer_phone, t.customer_email, t.customer_id, t.tracking_number,
                      t.cod_amount_cents, t.special_instructions,
                      t.merchant_name, t.delivery_category, t.weight_grams,
                      t.pickup_lat, t.pickup_lng, t.delivery_lat, t.delivery_lng, t.payout_cents,
                      t.pod_id, t.pop_id, t.started_at, t.completed_at, t.failed_reason,
                      t.grace_expires_at, t.waiting_fee_cents
               FROM driver_ops.tasks t
               WHERE t.driver_id = $1
               ORDER BY t.sequence ASC"#
        )
        .bind(driver_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(DriverTask::from).collect())
    }

    async fn list_by_route(&self, route_id: Uuid) -> anyhow::Result<Vec<DriverTask>> {
        let rows = sqlx::query_as::<_, TaskRow>(
            r#"SELECT id, driver_id, route_id, shipment_id, task_type, sequence, status,
                      address_line1, address_line2, city, province, postal_code, country AS country_code,
                      lat, lng, customer_name, customer_phone, customer_email, customer_id, tracking_number,
                      cod_amount_cents, special_instructions,
                      merchant_name, delivery_category, weight_grams,
                      pickup_lat, pickup_lng, delivery_lat, delivery_lng, payout_cents,
                      pod_id, pop_id, started_at, completed_at, failed_reason,
                      grace_expires_at, waiting_fee_cents
               FROM driver_ops.tasks
               WHERE route_id = $1
               ORDER BY sequence ASC"#
        )
        .bind(route_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(DriverTask::from).collect())
    }

    async fn save(&self, t: &DriverTask) -> anyhow::Result<()> {
        let status = t.status.as_str();
        let task_type = if matches!(t.task_type, TaskType::Pickup) { "pickup" } else { "delivery" };
        // An ended task stays ended: a driver action read before it was
        // cancelled, completed or failed must not change that.
        let written = sqlx::query(
            r#"INSERT INTO driver_ops.tasks
                   (id, driver_id, route_id, shipment_id, task_type, sequence, status,
                    address_line1, address_line2, city, province, postal_code, country,
                    lat, lng, customer_name, customer_phone, customer_email, customer_id, tracking_number,
                    cod_amount_cents, special_instructions,
                    merchant_name, delivery_category, weight_grams,
                    pickup_lat, pickup_lng, delivery_lat, delivery_lng, payout_cents,
                    pod_id, pop_id, started_at, completed_at, failed_reason,
                    grace_expires_at, waiting_fee_cents)
               VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,
                       $23,$24,$25,$26,$27,$28,$29,$30,
                       $31,$32,$33,$34,$35,$36,$37)
               ON CONFLICT (id) DO UPDATE SET
                   status            = EXCLUDED.status,
                   pod_id            = EXCLUDED.pod_id,
                   pop_id            = EXCLUDED.pop_id,
                   started_at        = EXCLUDED.started_at,
                   completed_at      = EXCLUDED.completed_at,
                   failed_reason     = EXCLUDED.failed_reason,
                   grace_expires_at  = EXCLUDED.grace_expires_at,
                   waiting_fee_cents = EXCLUDED.waiting_fee_cents
               WHERE driver_ops.tasks.status IN ('pending', 'in_progress')
                  OR (driver_ops.tasks.status = 'cancelled' AND EXCLUDED.status = 'cancelled')"#
        )
        .bind(t.id)
        .bind(t.driver_id.inner())
        .bind(t.route_id)
        .bind(t.shipment_id)
        .bind(task_type)
        .bind(t.sequence)
        .bind(status)
        .bind(&t.address.line1)
        .bind(&t.address.line2)
        .bind(&t.address.city)
        .bind(&t.address.province)
        .bind(&t.address.postal_code)
        .bind(&t.address.country_code)
        .bind(t.address.coordinates.map(|c| c.lat))
        .bind(t.address.coordinates.map(|c| c.lng))
        .bind(&t.customer_name)
        .bind(&t.customer_phone)
        .bind(&t.customer_email)
        .bind(t.customer_id)
        .bind(&t.tracking_number)
        .bind(t.cod_amount_cents)
        .bind(&t.special_instructions)
        .bind(&t.merchant_name)
        .bind(&t.delivery_category)
        .bind(t.weight_grams)
        .bind(t.pickup_lat)
        .bind(t.pickup_lng)
        .bind(t.delivery_lat)
        .bind(t.delivery_lng)
        .bind(t.payout_cents)
        .bind(t.pod_id)
        .bind(t.pop_id)
        .bind(t.started_at)
        .bind(t.completed_at)
        .bind(&t.failed_reason)
        .bind(t.grace_expires_at)
        .bind(t.waiting_fee_cents)
        .execute(&self.pool)
        .await?;
        if written.rows_affected() == 0 {
            return Err(TaskEnded.into());
        }
        Ok(())
    }

    async fn bulk_save(&self, tasks: &[DriverTask]) -> anyhow::Result<()> {
        for task in tasks {
            self.save(task).await?;
        }
        Ok(())
    }

    async fn list_manifest(
        &self,
        tenant_id: &TenantId,
        carrier_id: Option<Uuid>,
        date: NaiveDate,
    ) -> anyhow::Result<Vec<ManifestEntry>> {
        // Bucket tasks by (driver, task_type) and count by status. `date`
        // windows on the task's authoritative timestamp — completed tasks
        // use completed_at, in-progress use started_at, everything else
        // uses the shipment's implicit creation via route_id join (driver
        // app shows tasks after dispatch). We simplify to: any task whose
        // most-recent activity (started_at OR completed_at OR route day)
        // falls within [date, date+1d).
        //
        // Filter precedence when carrier_id provided: drivers.carrier_id
        // match. Otherwise: tenant_id match only (returns the full tenant
        // manifest — useful for admin views).
        let rows = sqlx::query(
            r#"
            WITH bounds AS (
                SELECT ($1::date)::timestamptz AS day_start,
                       (($1::date) + INTERVAL '1 day')::timestamptz AS day_end
            )
            SELECT
                t.driver_id                                                          AS driver_id,
                (d.first_name || ' ' || d.last_name)                                 AS driver_name,
                t.task_type                                                          AS task_type,
                COUNT(*)::bigint                                                     AS total,
                COUNT(*) FILTER (WHERE t.status = 'completed')::bigint               AS completed,
                COUNT(*) FILTER (WHERE t.status = 'failed')::bigint                  AS failed,
                COUNT(*) FILTER (WHERE t.status = 'in_progress')::bigint             AS in_progress,
                COUNT(*) FILTER (WHERE t.status = 'pending')::bigint                 AS pending
            FROM driver_ops.tasks t
            JOIN driver_ops.drivers d ON d.id = t.driver_id
            CROSS JOIN bounds b
            WHERE d.tenant_id = $2
              AND t.status <> 'handed_to_hub'
              AND ($3::uuid IS NULL OR d.carrier_id = $3)
              AND (
                  (t.completed_at IS NOT NULL AND t.completed_at >= b.day_start AND t.completed_at < b.day_end)
               OR (t.started_at   IS NOT NULL AND t.started_at   >= b.day_start AND t.started_at   < b.day_end)
               OR (t.completed_at IS NULL AND t.started_at IS NULL AND t.status IN ('pending','in_progress'))
              )
            GROUP BY t.driver_id, driver_name, t.task_type
            ORDER BY driver_name ASC, t.task_type ASC
            "#,
        )
        .bind(date)
        .bind(tenant_id.inner())
        .bind(carrier_id)
        .fetch_all(&self.pool)
        .await?;

        let entries = rows.into_iter().map(|r| ManifestEntry {
            driver_id:   r.get("driver_id"),
            driver_name: r.get("driver_name"),
            task_type:   r.get("task_type"),
            total:       r.get("total"),
            completed:   r.get("completed"),
            failed:      r.get("failed"),
            in_progress: r.get("in_progress"),
            pending:     r.get("pending"),
        }).collect();
        Ok(entries)
    }

    async fn tenant_summary(&self, tenant_id: &TenantId, date: NaiveDate) -> anyhow::Result<TenantTaskSummary> {
        let row = sqlx::query(
            r#"
            WITH bounds AS (
                SELECT ($1::date)::timestamptz AS day_start,
                       (($1::date) + INTERVAL '1 day')::timestamptz AS day_end
            )
            SELECT
                COUNT(*)::bigint                                                  AS total_assigned,
                COUNT(*) FILTER (WHERE t.status = 'completed')::bigint            AS total_completed,
                COUNT(*) FILTER (WHERE t.status = 'failed')::bigint               AS total_failed,
                COALESCE(SUM(t.cod_amount_cents) FILTER (WHERE t.status = 'completed'), 0)::bigint AS cod_collected_cents
            FROM driver_ops.tasks t
            JOIN driver_ops.drivers d ON d.id = t.driver_id
            CROSS JOIN bounds b
            WHERE d.tenant_id = $2
              AND t.status <> 'handed_to_hub'
              AND (
                  (t.completed_at IS NOT NULL AND t.completed_at >= b.day_start AND t.completed_at < b.day_end)
               OR (t.started_at   IS NOT NULL AND t.started_at   >= b.day_start AND t.started_at   < b.day_end)
               OR (t.completed_at IS NULL AND t.started_at IS NULL AND t.status IN ('pending','in_progress'))
              )
            "#,
        )
        .bind(date)
        .bind(tenant_id.inner())
        .fetch_one(&self.pool)
        .await?;

        Ok(TenantTaskSummary {
            total_assigned:      row.get("total_assigned"),
            total_completed:     row.get("total_completed"),
            total_failed:        row.get("total_failed"),
            cod_collected_cents: row.get("cod_collected_cents"),
        })
    }

    async fn list_earnings(
        &self,
        user_id: Uuid,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<EarningEntry>> {
        // tasks.driver_id is drivers.id, and migration 0014 enforces
        // drivers.id = user_id, so the identity user UUID filters it directly.
        // Delivery tasks only: the pickup+delivery pair of a shipment pays
        // once, on the delivery leg.
        let rows = sqlx::query(
            r#"SELECT t.id AS task_id, t.tracking_number, t.merchant_name,
                      t.delivery_category, t.completed_at, t.payout_cents
               FROM driver_ops.tasks t
               WHERE t.driver_id = $1
                 AND t.task_type = 'delivery'
                 AND t.status = 'completed'
                 AND t.completed_at >= $2 AND t.completed_at < $3
               ORDER BY t.completed_at DESC
               LIMIT $4 OFFSET $5"#,
        )
        .bind(user_id)
        .bind(from)
        .bind(to)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| EarningEntry {
            task_id:           r.get("task_id"),
            tracking_number:   r.get("tracking_number"),
            merchant_name:     r.get("merchant_name"),
            delivery_category: r.get("delivery_category"),
            completed_at:      r.get("completed_at"),
            payout_cents:      r.get("payout_cents"),
        }).collect())
    }

    async fn daily_earnings(
        &self,
        user_id: Uuid,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<DailyEarning>> {
        let rows = sqlx::query(
            // Net of penalties: delivery payouts, plus pay for waiting past
            // grace, less drop fees. The count is deliveries only.
            r#"WITH lines AS (
                   SELECT t.completed_at AS at, COALESCE(t.payout_cents, 0) AS cents, 1 AS delivery
                   FROM driver_ops.tasks t
                   WHERE t.driver_id = $1
                     AND t.task_type = 'delivery'
                     AND t.status = 'completed'
                   UNION ALL
                   SELECT t.completed_at, t.waiting_fee_cents, 0
                   FROM driver_ops.tasks t
                   WHERE t.driver_id = $1
                     AND t.waiting_fee_cents > 0
                   UNION ALL
                   SELECT jd.dropped_at, -jd.fee_cents, 0
                   FROM driver_ops.job_drops jd
                   WHERE jd.driver_id = $1
                     AND jd.fee_cents > 0
                   UNION ALL
                   SELECT t.completed_at, t.hub_drop_fee_cents, 0
                   FROM driver_ops.tasks t
                   WHERE t.driver_id = $1
                     AND t.hub_drop_fee_cents > 0
                   UNION ALL
                   SELECT ec.credited_at, ec.amount_cents, 0
                   FROM driver_ops.earning_credits ec
                   WHERE ec.driver_id = $1
               )
               SELECT (at AT TIME ZONE 'UTC')::date     AS day,
                      COALESCE(SUM(cents), 0)::bigint    AS total_cents,
                      COALESCE(SUM(delivery), 0)::bigint AS deliveries
               FROM lines
               WHERE at >= $2 AND at < $3
               GROUP BY day
               ORDER BY day DESC"#,
        )
        .bind(user_id)
        .bind(from)
        .bind(to)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|r| DailyEarning {
            day:         r.get("day"),
            total_cents: r.get("total_cents"),
            deliveries:  r.get("deliveries"),
        }).collect())
    }

    async fn cancel_all_for_driver(&self, tenant_id: &TenantId, driver_id: &DriverId) -> anyhow::Result<u64> {
        // driver_id on tasks is drivers.id, which equals the identity user_id
        // (migration 0014). The caller (TaskService) still resolves it via the driver row.
        let result = sqlx::query(
            r#"UPDATE driver_ops.tasks
               SET status = 'cancelled'
               WHERE driver_id = $1
                 AND status IN ('pending', 'in_progress')
                 AND EXISTS (SELECT 1 FROM driver_ops.drivers d
                              WHERE d.id = tasks.driver_id AND d.tenant_id = $2)"#,
        )
        .bind(driver_id.inner())
        .bind(tenant_id.inner())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}
