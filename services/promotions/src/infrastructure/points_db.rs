//! The points ledger. Everything that changes an account's balance runs in one
//! transaction holding that account's lock.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use logisticos_errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::domain::points::{
    earned_for, next_tier_of, quote, tier_of, PointsQuote, MIN_BALANCE_TO_REDEEM, POINT_VALUES,
};

pub const IMPORT_MAX_RECORDS: usize = 5_000;
/// Far above any real price; keeps the percentage arithmetic from overflowing.
const MAX_GROSS_CENTS: i64 = 1_000_000_000_000;

#[derive(Debug, Clone, Deserialize)]
pub struct PriceRequest {
    pub tenant_id: Uuid,
    pub account_id: Uuid,
    pub gross_cents: i64,
    pub currency: String,
    #[serde(default)]
    pub redeem: bool,
    /// False where the member level discount does not apply to this price.
    #[serde(default = "yes")]
    pub member_discount: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpendRequest {
    pub shipment_id: Uuid,
    #[serde(flatten)]
    pub price: PriceRequest,
}

/// One past booking, as order-intake has it.
#[derive(Debug, Clone, Deserialize)]
pub struct HistoryRecord {
    pub shipment_id: Uuid,
    pub tenant_id: Uuid,
    pub account_id: Uuid,
    /// `parcel`, `box` or `move`.
    pub booking_kind: String,
    pub cod: bool,
    pub booked_at: DateTime<Utc>,
    /// When it was delivered; `None` while it is still open.
    pub completed_at: Option<DateTime<Utc>>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImportRequest {
    /// Absent means a dry run: writing is what has to be asked for.
    #[serde(default = "yes")]
    pub dry_run: bool,
    pub records: Vec<HistoryRecord>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct AccountTotals {
    pub tenant_id: Uuid,
    pub account_id: Uuid,
    pub entries_added: i64,
    pub points_added: i64,
    pub earned_total: i64,
    pub balance: i64,
    pub tier: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ImportReport {
    pub dry_run: bool,
    pub records: usize,
    /// How many records of each booking kind were sent.
    pub kinds: BTreeMap<String, usize>,
    /// Not imported: not a parcel or box, or the shipment is held for another account.
    pub skipped: usize,
    pub accounts: Vec<AccountTotals>,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub kind: String,
    pub points: i64,
    pub shipment_id: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct NextTier {
    pub name: &'static str,
    pub min_points: i64,
    pub percent: i64,
    pub points_to_go: i64,
}

#[derive(Debug, Serialize)]
pub struct MyPoints {
    pub enabled: bool,
    pub balance: i64,
    pub earned_total: i64,
    pub tier: &'static str,
    pub percent: i64,
    pub next_tier: Option<NextTier>,
    /// What one point takes off, in the smallest unit of each currency that takes points.
    pub cents_per_point: BTreeMap<&'static str, i64>,
    pub min_to_redeem: i64,
    pub entries: Vec<Entry>,
}

/// A shipment event as far as points care. `None` fields: the event did not say.
#[derive(Debug, Clone)]
pub struct Booking {
    pub tenant_id: Uuid,
    pub account_id: Uuid,
    pub shipment_id: Uuid,
    pub booking_kind: Option<String>,
    pub cod: bool,
    pub booked_by_customer: Option<bool>,
    pub booked_at: DateTime<Utc>,
}

pub struct PgPoints {
    pool: PgPool,
}

fn db(e: sqlx::Error) -> AppError {
    AppError::Internal(e.into())
}

async fn lock(c: &mut PgConnection, tenant: Uuid, account: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('points:' || $1::text || $2::text, 0))")
        .bind(tenant)
        .bind(account)
        .execute(c)
        .await?;
    Ok(())
}

/// Spend and release of one shipment take turns. Taken before the account's
/// lock, and release takes no other, so the two cannot deadlock.
pub(crate) async fn lock_shipment(c: &mut PgConnection, shipment: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('points-shipment:' || $1::text, 0))")
        .bind(shipment)
        .execute(c)
        .await?;
    Ok(())
}

async fn enabled(c: &mut PgConnection, tenant: Uuid) -> Result<bool, sqlx::Error> {
    let row: Option<bool> = sqlx::query_scalar("SELECT enabled FROM promotions.point_programs WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_optional(c)
        .await?;
    Ok(row.unwrap_or(true))
}

/// (balance, earned in total, deliveries that earned)
async fn totals(c: &mut PgConnection, tenant: Uuid, account: Uuid) -> Result<(i64, i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(SUM(points), 0)::bigint,
                COALESCE(SUM(points) FILTER (WHERE kind = 'earned'), 0)::bigint,
                COUNT(*) FILTER (WHERE kind = 'earned')
         FROM promotions.point_entries WHERE tenant_id = $1 AND account_id = $2",
    )
    .bind(tenant)
    .bind(account)
    .fetch_one(c)
    .await
}

/// The one earning rule, for events and the history import alike. The caller
/// holds the account's lock. Returns the points added now, if any.
async fn earn(c: &mut PgConnection, shipment: Uuid) -> Result<Option<i64>, sqlx::Error> {
    let row: Option<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT tenant_id, account_id, booking_kind, COALESCE(cod, FALSE) FROM promotions.moves
         WHERE shipment_id = $1 AND booked_by_customer AND booking_kind IS NOT NULL
           AND delivered_at IS NOT NULL AND cancelled_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM promotions.point_entries e WHERE e.shipment_id = $1 AND e.kind = 'earned')",
    )
    .bind(shipment)
    .fetch_optional(&mut *c)
    .await?;
    let Some((tenant, account, booking_kind, cod)) = row else { return Ok(None) };
    if !enabled(&mut *c, tenant).await? {
        return Ok(None);
    }
    let (_, earned_before, deliveries) = totals(&mut *c, tenant, account).await?;
    let Some(points) = earned_for(&booking_kind, cod, earned_before, deliveries == 0) else { return Ok(None) };
    let added = sqlx::query(
        "INSERT INTO promotions.point_entries (tenant_id, account_id, points, kind, shipment_id)
         VALUES ($1, $2, $3, 'earned', $4) ON CONFLICT (shipment_id, kind) DO NOTHING",
    )
    .bind(tenant)
    .bind(account)
    .bind(points)
    .bind(shipment)
    .execute(c)
    .await?
    .rows_affected();
    Ok((added > 0).then_some(points))
}

fn check(req: &PriceRequest) -> AppResult<String> {
    if !(0..=MAX_GROSS_CENTS).contains(&req.gross_cents) {
        return Err(AppError::Validation("gross_cents is out of range".into()));
    }
    let currency = req.currency.trim().to_ascii_uppercase();
    if currency.len() != 3 {
        return Err(AppError::Validation("currency is a 3-letter code".into()));
    }
    Ok(currency)
}

impl PgPoints {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Remember what kind of booking this is, without overwriting what is
    /// already known, and earn if its delivery got here first.
    pub async fn booked(&self, b: &Booking) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx, b.tenant_id, b.account_id).await.map_err(db)?;
        sqlx::query(
            "INSERT INTO promotions.moves AS m
                 (shipment_id, tenant_id, account_id, booked_at, booking_kind, cod, booked_by_customer)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (shipment_id) DO UPDATE SET
                 booking_kind = COALESCE(m.booking_kind, EXCLUDED.booking_kind),
                 cod = COALESCE(m.cod, EXCLUDED.cod),
                 booked_by_customer = COALESCE(m.booked_by_customer, EXCLUDED.booked_by_customer)
             WHERE m.tenant_id = EXCLUDED.tenant_id AND m.account_id = EXCLUDED.account_id",
        )
        .bind(b.shipment_id)
        .bind(b.tenant_id)
        .bind(b.account_id)
        .bind(b.booked_at)
        .bind(&b.booking_kind)
        .bind(b.cod)
        .bind(b.booked_by_customer)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        earn(&mut tx, b.shipment_id).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    pub async fn delivered(&self, shipment: Uuid, at: DateTime<Utc>) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let row: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
            "SELECT tenant_id, account_id, booking_kind IS NOT NULL AND booked_by_customer IS NOT NULL
             FROM promotions.moves WHERE shipment_id = $1",
        )
        .bind(shipment)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some((tenant, account, known)) = row else {
            tracing::info!(%shipment, "delivery of a shipment promotions never saw booked — no points");
            return Ok(());
        };
        lock(&mut tx, tenant, account).await.map_err(db)?;
        sqlx::query("UPDATE promotions.moves SET delivered_at = COALESCE(delivered_at, $2) WHERE shipment_id = $1")
            .bind(shipment)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if !known {
            tracing::info!(%shipment, "delivery of a booking of unknown kind — no points until the history import");
        }
        earn(&mut tx, shipment).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    pub async fn cancelled(&self, shipment: Uuid, at: DateTime<Utc>) -> AppResult<()> {
        sqlx::query("UPDATE promotions.moves SET cancelled_at = COALESCE(cancelled_at, $2) WHERE shipment_id = $1")
            .bind(shipment)
            .bind(at)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    pub async fn price(&self, req: &PriceRequest) -> AppResult<PointsQuote> {
        let currency = check(req)?;
        let mut c = self.pool.acquire().await.map_err(db)?;
        let on = enabled(&mut c, req.tenant_id).await.map_err(db)?;
        let (balance, earned, _) = totals(&mut c, req.tenant_id, req.account_id).await.map_err(db)?;
        Ok(quote(on, req.member_discount, req.gross_cents, &currency, req.redeem, earned, balance))
    }

    /// Take the points for a booking. The same shipment gets the same answer;
    /// once released, it takes and discounts no points, and a first spend that
    /// comes after the release is refused.
    pub async fn spend(&self, req: &SpendRequest) -> AppResult<PointsQuote> {
        let p = &req.price;
        let currency = check(p)?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock_shipment(&mut tx, req.shipment_id).await.map_err(db)?;
        lock(&mut tx, p.tenant_id, p.account_id).await.map_err(db)?;

        let before = sqlx::query("SELECT * FROM promotions.point_spends WHERE shipment_id = $1")
            .bind(req.shipment_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
        if let Some(r) = before {
            let same = r.get::<Uuid, _>("tenant_id") == p.tenant_id
                && r.get::<Uuid, _>("account_id") == p.account_id
                && r.get::<i64, _>("gross_cents") == p.gross_cents
                && r.get::<String, _>("currency") == currency
                && r.get::<bool, _>("redeem") == p.redeem;
            if !same {
                return Err(AppError::Conflict("This shipment already spent on different terms".into()));
            }
            let mut answer = PointsQuote {
                tier: r.get("tier"),
                percent: r.get("percent"),
                tier_off_cents: r.get("tier_off_cents"),
                points_off_cents: r.get("points_off_cents"),
                points_spent: r.get("points_spent"),
                balance: r.get("balance"),
            };
            let released: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM promotions.point_entries WHERE shipment_id = $1 AND kind = 'returned')",
            )
            .bind(req.shipment_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if released {
                answer.points_off_cents = 0;
                answer.points_spent = 0;
                answer.balance = totals(&mut tx, p.tenant_id, p.account_id).await.map_err(db)?.0;
            }
            return Ok(answer);
        }

        let released: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM promotions.point_releases WHERE shipment_id = $1)")
            .bind(req.shipment_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if released {
            return Err(AppError::Conflict("This shipment was already released".into()));
        }

        let on = enabled(&mut tx, p.tenant_id).await.map_err(db)?;
        let (balance, earned, _) = totals(&mut tx, p.tenant_id, p.account_id).await.map_err(db)?;
        let mut answer = quote(on, p.member_discount, p.gross_cents, &currency, p.redeem, earned, balance);
        answer.balance -= answer.points_spent;
        let stored = sqlx::query(
            "INSERT INTO promotions.point_spends
                 (shipment_id, tenant_id, account_id, gross_cents, currency, redeem,
                  tier, percent, tier_off_cents, points_off_cents, points_spent, balance)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT (shipment_id) DO NOTHING",
        )
        .bind(req.shipment_id)
        .bind(p.tenant_id)
        .bind(p.account_id)
        .bind(p.gross_cents)
        .bind(&currency)
        .bind(p.redeem)
        .bind(&answer.tier)
        .bind(answer.percent)
        .bind(answer.tier_off_cents)
        .bind(answer.points_off_cents)
        .bind(answer.points_spent)
        .bind(answer.balance)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        // Only another account can get here first: ours is locked.
        if stored == 0 {
            return Err(AppError::Conflict("This shipment already spent on different terms".into()));
        }
        if answer.points_spent > 0 {
            sqlx::query(
                "INSERT INTO promotions.point_entries (tenant_id, account_id, points, kind, shipment_id)
                 VALUES ($1, $2, $3, 'spent', $4)",
            )
            .bind(p.tenant_id)
            .bind(p.account_id)
            .bind(-answer.points_spent)
            .bind(req.shipment_id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(answer)
    }

    pub async fn mine(&self, tenant: Uuid, account: Uuid) -> AppResult<MyPoints> {
        let mut c = self.pool.acquire().await.map_err(db)?;
        let on = enabled(&mut c, tenant).await.map_err(db)?;
        let (balance, earned_total, _) = totals(&mut c, tenant, account).await.map_err(db)?;
        let rows = sqlx::query(
            "SELECT kind, points, shipment_id, created_at FROM promotions.point_entries
             WHERE tenant_id = $1 AND account_id = $2 ORDER BY created_at DESC LIMIT 20",
        )
        .bind(tenant)
        .bind(account)
        .fetch_all(&mut *c)
        .await
        .map_err(db)?;
        let tier = tier_of(earned_total);
        Ok(MyPoints {
            enabled: on,
            balance,
            earned_total,
            tier: tier.name,
            percent: if on { tier.percent } else { 0 },
            next_tier: next_tier_of(earned_total).map(|n| NextTier {
                name: n.name,
                min_points: n.min_points,
                percent: n.percent,
                points_to_go: n.min_points - earned_total,
            }),
            cents_per_point: POINT_VALUES.into_iter().collect(),
            min_to_redeem: MIN_BALANCE_TO_REDEEM,
            entries: rows
                .iter()
                .map(|r| Entry {
                    kind: r.get("kind"),
                    points: r.get("points"),
                    shipment_id: r.get("shipment_id"),
                    created_at: r.get("created_at"),
                })
                .collect(),
        })
    }

    pub async fn program_enabled(&self, tenant: Uuid) -> AppResult<bool> {
        let mut c = self.pool.acquire().await.map_err(db)?;
        enabled(&mut c, tenant).await.map_err(db)
    }

    pub async fn set_program(&self, tenant: Uuid, on: bool) -> AppResult<()> {
        sqlx::query(
            "INSERT INTO promotions.point_programs (tenant_id, enabled) VALUES ($1, $2)
             ON CONFLICT (tenant_id) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = NOW()",
        )
        .bind(tenant)
        .bind(on)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Past bookings, one row per shipment, earned in order of delivery by the
    /// same rule as live events. A dry run is the same work, rolled back.
    pub async fn import(&self, req: &ImportRequest) -> AppResult<ImportReport> {
        if req.records.len() > IMPORT_MAX_RECORDS {
            return Err(AppError::Validation(format!("At most {IMPORT_MAX_RECORDS} records a batch")));
        }
        let mut records: Vec<&HistoryRecord> = req
            .records
            .iter()
            .filter(|r| earned_for(&r.booking_kind, false, 0, false).is_some())
            .collect();
        let mut skipped = req.records.len() - records.len();
        records.sort_by_key(|r| (r.completed_at.is_none(), r.completed_at, r.booked_at, r.shipment_id));

        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for r in &req.records {
            *kinds.entry(r.booking_kind.clone()).or_default() += 1;
        }

        let mut tx = self.pool.begin().await.map_err(db)?;
        let accounts: BTreeSet<(Uuid, Uuid)> = records.iter().map(|r| (r.tenant_id, r.account_id)).collect();
        // In one order, so two batches cannot deadlock.
        for (tenant, account) in &accounts {
            lock(&mut tx, *tenant, *account).await.map_err(db)?;
        }

        let mut added: BTreeMap<(Uuid, Uuid), (i64, i64)> = accounts.iter().map(|a| (*a, (0, 0))).collect();
        for r in records {
            let kept = sqlx::query(
                "INSERT INTO promotions.moves AS m
                     (shipment_id, tenant_id, account_id, booked_at, booking_kind, cod, booked_by_customer,
                      delivered_at, cancelled_at)
                 VALUES ($1, $2, $3, $4, $5, $6, TRUE, $7, $8)
                 ON CONFLICT (shipment_id) DO UPDATE SET
                     booking_kind = COALESCE(m.booking_kind, EXCLUDED.booking_kind),
                     cod = COALESCE(m.cod, EXCLUDED.cod),
                     booked_by_customer = COALESCE(m.booked_by_customer, TRUE),
                     delivered_at = COALESCE(m.delivered_at, EXCLUDED.delivered_at, m.completed_at),
                     cancelled_at = COALESCE(m.cancelled_at, EXCLUDED.cancelled_at)
                 WHERE m.tenant_id = EXCLUDED.tenant_id AND m.account_id = EXCLUDED.account_id",
            )
            .bind(r.shipment_id)
            .bind(r.tenant_id)
            .bind(r.account_id)
            .bind(r.booked_at)
            .bind(&r.booking_kind)
            .bind(r.cod)
            .bind(r.completed_at)
            .bind(r.cancelled.then_some(r.booked_at))
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            if kept == 0 {
                skipped += 1;
                continue;
            }
            if let Some(points) = earn(&mut tx, r.shipment_id).await.map_err(db)? {
                let a = added.entry((r.tenant_id, r.account_id)).or_default();
                a.0 += 1;
                a.1 += points;
            }
        }

        let mut report = Vec::with_capacity(added.len());
        for ((tenant_id, account_id), (entries_added, points_added)) in added {
            let (balance, earned_total, _) = totals(&mut tx, tenant_id, account_id).await.map_err(db)?;
            report.push(AccountTotals {
                tenant_id,
                account_id,
                entries_added,
                points_added,
                earned_total,
                balance,
                tier: tier_of(earned_total).name,
            });
        }
        if req.dry_run {
            tx.rollback().await.map_err(db)?;
        } else {
            tx.commit().await.map_err(db)?;
        }
        Ok(ImportReport { dry_run: req.dry_run, records: req.records.len(), kinds, skipped, accounts: report })
    }
}
