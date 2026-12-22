use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::entities::{
    AssignmentException, ExceptionReason, ExceptionResolution, OpenException, ResolveOutcome,
    ReportedException, ResolvedException,
};

#[async_trait::async_trait]
pub trait ExceptionRepository: Send + Sync {
    /// Returns false when this `(assignment_id, client_ref)` was already
    /// recorded — the offline queue replaying a tap, not a second failure.
    async fn record(&self, e: &AssignmentException) -> anyhow::Result<bool>;

    /// Open exceptions for a tenant, oldest first.
    async fn list_open(
        &self,
        tenant_id: Uuid,
        limit: i64,
    ) -> anyhow::Result<Vec<OpenException>>;

    /// Rule on an exception: stamp the resolution and, for `Failed`, move the
    /// assignment to `failed`, **in one transaction**.
    ///
    /// One method rather than two repository calls because the pair must not be
    /// split: an exception marked resolved over a still-claimed assignment
    /// leaves the courier locked on a job ops already closed, and an assignment
    /// failed with its exception still open puts a settled job back in the
    /// queue. Money is credited by the caller *after* this commits.
    async fn resolve(
        &self,
        tenant_id: Uuid,
        exception_id: Uuid,
        resolution: ExceptionResolution,
        note: Option<&str>,
        resolved_by: Uuid,
    ) -> anyhow::Result<ResolveOutcome>;

    /// Ops reports the courier holding a job. `None` when this tenant has no
    /// claimed assignment for it.
    async fn report(
        &self,
        tenant_id: Uuid,
        product: &str,
        external_ref: Uuid,
        note: Option<&str>,
        raised_by: Uuid,
    ) -> anyhow::Result<Option<ReportedException>>;

    /// The resolution's event reached the broker.
    async fn mark_resolution_published(&self, _tenant_id: Uuid, _exception_id: Uuid)
        -> anyhow::Result<()> {
        Ok(())
    }

    /// Resolutions of any tenant still to be sent, oldest first. Ones resolved
    /// in the last minute are left to the request that is publishing them.
    async fn list_unpublished_resolutions(&self, _limit: i64)
        -> anyhow::Result<Vec<(ResolvedException, ExceptionResolution)>> {
        Ok(Vec::new())
    }
}

pub struct PgExceptionRepository {
    pool: PgPool,
}

impl PgExceptionRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl ExceptionRepository for PgExceptionRepository {
    async fn record(&self, e: &AssignmentException) -> anyhow::Result<bool> {
        // ON CONFLICT DO NOTHING against the (assignment_id, client_ref) index.
        // The app replays queued writes, so a duplicate is the expected case
        // and not an error: it returns false and the caller stays quiet.
        let done = sqlx::query(
            "INSERT INTO field_ops.assignment_exceptions
                 (id, tenant_id, assignment_id, courier_id, reason, note,
                  goods_disposition, capture_lat, capture_lng, client_ref,
                  device_timestamp, server_timestamp)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
             ON CONFLICT (assignment_id, client_ref) DO NOTHING",
        )
        .bind(e.id)
        .bind(e.tenant_id)
        .bind(e.assignment_id)
        .bind(e.courier_id)
        .bind(e.reason.as_str())
        .bind(e.note.as_deref())
        .bind(e.goods_disposition.as_deref())
        .bind(e.capture_lat)
        .bind(e.capture_lng)
        .bind(e.client_ref)
        .bind(e.device_timestamp)
        .bind(e.server_timestamp)
        .execute(&self.pool)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    async fn list_open(
        &self,
        tenant_id: Uuid,
        limit: i64,
    ) -> anyhow::Result<Vec<OpenException>> {
        let rows = sqlx::query(
            "SELECT e.id, e.tenant_id, e.assignment_id, e.courier_id, e.reason, e.note,
                    e.goods_disposition, e.capture_lat, e.capture_lng, e.client_ref,
                    e.device_timestamp, e.server_timestamp,
                    e.resolved_at, e.resolved_by, e.resolution,
                    a.external_ref, a.product,
                    TRIM(c.first_name || ' ' || c.last_name) AS courier_name
               FROM field_ops.assignment_exceptions e
               JOIN field_ops.courier_assignments a
                 ON a.id = e.assignment_id AND a.tenant_id = e.tenant_id
               JOIN field_ops.couriers c
                 ON c.id = e.courier_id AND c.tenant_id = e.tenant_id
              WHERE e.tenant_id = $1 AND e.resolved_at IS NULL
              ORDER BY e.server_timestamp ASC
              LIMIT $2",
        )
        .bind(tenant_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                let reason: String = r.try_get("reason")?;
                let exception = AssignmentException {
                    id: r.try_get("id")?,
                    tenant_id: r.try_get("tenant_id")?,
                    assignment_id: r.try_get("assignment_id")?,
                    courier_id: r.try_get("courier_id")?,
                    // A row written by an older deploy can hold a reason this
                    // build no longer knows. Failing the whole ops queue over
                    // one unrecognised string is the wrong trade, so it lands
                    // as CourierBlocked — the value that means "a human has to
                    // look" — rather than dropping the row silently.
                    reason: ExceptionReason::parse(&reason)
                        .unwrap_or(ExceptionReason::CourierBlocked),
                    note: r.try_get("note")?,
                    goods_disposition: r.try_get("goods_disposition")?,
                    capture_lat: r.try_get("capture_lat")?,
                    capture_lng: r.try_get("capture_lng")?,
                    client_ref: r.try_get("client_ref")?,
                    device_timestamp: r.try_get("device_timestamp")?,
                    server_timestamp: r.try_get("server_timestamp")?,
                    resolved_at: r.try_get("resolved_at")?,
                    resolved_by: r.try_get("resolved_by")?,
                    resolution: r.try_get("resolution")?,
                };
                Ok(OpenException {
                    exception,
                    external_ref: r.try_get("external_ref")?,
                    product: r.try_get("product")?,
                    courier_name: r.try_get("courier_name")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(Into::into)
    }

    async fn report(
        &self,
        tenant_id: Uuid,
        product: &str,
        external_ref: Uuid,
        note: Option<&str>,
        raised_by: Uuid,
    ) -> anyhow::Result<Option<ReportedException>> {
        let mut tx = self.pool.begin().await?;

        // The row lock serialises two reports of one job: the second waits, then
        // reads the exception the first one committed.
        let Some(a) = sqlx::query(
            "SELECT id, courier_id
               FROM field_ops.courier_assignments
              WHERE tenant_id = $1 AND product = $2 AND external_ref = $3
                AND status = 'claimed'
              ORDER BY claimed_at DESC
              LIMIT 1
                FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(product)
        .bind(external_ref)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        let assignment_id: Uuid = a.try_get("id")?;
        let courier_id: Uuid = a.try_get("courier_id")?;

        let open = sqlx::query(
            "SELECT id, reason
               FROM field_ops.assignment_exceptions
              WHERE tenant_id = $1 AND assignment_id = $2 AND resolved_at IS NULL
              ORDER BY server_timestamp DESC
              LIMIT 1",
        )
        .bind(tenant_id)
        .bind(assignment_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(e) = open {
            return Ok(Some(ReportedException {
                exception_id: e.try_get("id")?,
                courier_id,
                reason: e.try_get("reason")?,
                created: false,
            }));
        }

        let exception_id = Uuid::new_v4();
        let reason = ExceptionReason::CourierUnresponsive.as_str();
        sqlx::query(
            "INSERT INTO field_ops.assignment_exceptions
                 (id, tenant_id, assignment_id, courier_id, reason, note, client_ref, raised_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(exception_id)
        .bind(tenant_id)
        .bind(assignment_id)
        .bind(courier_id)
        .bind(reason)
        .bind(note)
        .bind(Uuid::new_v4())
        .bind(raised_by)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(Some(ReportedException {
            exception_id,
            courier_id,
            reason: reason.to_string(),
            created: true,
        }))
    }

    async fn mark_resolution_published(&self, tenant_id: Uuid, exception_id: Uuid)
        -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE field_ops.assignment_exceptions SET published_at = NOW()
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(exception_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_unpublished_resolutions(&self, limit: i64)
        -> anyhow::Result<Vec<(ResolvedException, ExceptionResolution)>> {
        let rows = sqlx::query(
            "SELECT e.tenant_id, e.id, e.assignment_id, e.courier_id, e.reason, e.resolution,
                    a.product, a.external_ref, a.attempt_fee_cents
               FROM field_ops.assignment_exceptions e
               JOIN field_ops.courier_assignments a
                 ON a.id = e.assignment_id AND a.tenant_id = e.tenant_id
              WHERE e.resolved_at IS NOT NULL AND e.published_at IS NULL
                AND e.resolved_at < NOW() - INTERVAL '1 minute'
              ORDER BY e.resolved_at
              LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|r| {
                let stored: String = r.try_get("resolution")?;
                let resolution = match stored.as_str() {
                    "retry" => ExceptionResolution::Retry,
                    "failed" => ExceptionResolution::Failed,
                    other => anyhow::bail!("unknown exception resolution in database: {other}"),
                };
                Ok((
                    ResolvedException {
                        tenant_id:         r.try_get("tenant_id")?,
                        exception_id:      r.try_get("id")?,
                        assignment_id:     r.try_get("assignment_id")?,
                        courier_id:        r.try_get("courier_id")?,
                        product:           r.try_get("product")?,
                        external_ref:      r.try_get("external_ref")?,
                        reason:            r.try_get("reason")?,
                        attempt_fee_cents: r.try_get("attempt_fee_cents")?,
                    },
                    resolution,
                ))
            })
            .collect()
    }

    async fn resolve(
        &self,
        tenant_id: Uuid,
        exception_id: Uuid,
        resolution: ExceptionResolution,
        note: Option<&str>,
        resolved_by: Uuid,
    ) -> anyhow::Result<ResolveOutcome> {
        let mut tx = self.pool.begin().await?;

        // FOR UPDATE on the exception serialises two ops users resolving the
        // same row: the second blocks, then sees `resolved_at` set and gets a
        // replay or a conflict instead of a second assignment write.
        let Some(e) = sqlx::query(
            "SELECT assignment_id, courier_id, reason, resolved_at, resolution
               FROM field_ops.assignment_exceptions
              WHERE tenant_id = $1 AND id = $2
                FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(exception_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(ResolveOutcome::NotFound);
        };

        let assignment_id: Uuid = e.try_get("assignment_id")?;
        let courier_id: Uuid = e.try_get("courier_id")?;
        let reason: String = e.try_get("reason")?;
        let resolved_at: Option<chrono::DateTime<chrono::Utc>> = e.try_get("resolved_at")?;
        let existing: Option<String> = e.try_get("resolution")?;

        let a = sqlx::query(
            "SELECT product, external_ref, status, attempt_fee_cents
               FROM field_ops.courier_assignments
              WHERE tenant_id = $1 AND id = $2
                FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(assignment_id)
        .fetch_one(&mut *tx)
        .await?;
        let status: String = a.try_get("status")?;

        let resolved = ResolvedException {
            tenant_id,
            exception_id,
            assignment_id,
            courier_id,
            product: a.try_get("product")?,
            external_ref: a.try_get("external_ref")?,
            reason,
            attempt_fee_cents: a.try_get("attempt_fee_cents")?,
        };

        if resolved_at.is_some() {
            return Ok(match existing {
                Some(prev) if prev == resolution.as_str() => ResolveOutcome::Replayed(resolved),
                other => ResolveOutcome::Conflict { existing: other.unwrap_or_default() },
            });
        }

        if resolution == ExceptionResolution::Failed {
            // `status` was read under the row lock, so this cannot race a
            // concurrent `mark_delivered`. A `retry` has no status requirement:
            // closing an exception on a job the courier then completed anyway
            // is how ops clears that stale row from the queue.
            if status != "claimed" {
                return Ok(ResolveOutcome::AssignmentNotClaimed);
            }
            sqlx::query(
                "UPDATE field_ops.courier_assignments SET status = 'failed'
                  WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(assignment_id)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "UPDATE field_ops.assignment_exceptions
                SET resolved_at = NOW(), resolved_by = $3, resolution = $4, resolution_note = $5
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(exception_id)
        .bind(resolved_by)
        .bind(resolution.as_str())
        .bind(note)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(ResolveOutcome::Resolved(resolved))
    }
}
