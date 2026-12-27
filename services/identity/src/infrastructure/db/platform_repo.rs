//! What platform staff read and change. Every change and its history row are
//! written in one transaction.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::tenant_repo::{status_of, tier_name};
use crate::domain::entities::{
    same_name, trial_end_refused, ChangeOutcome, Company, CompanyChange, CompanyState, CompanySummary,
    HistoryEntry, PlatformActor, StaffLevel, STAFF_ROLES,
};

/// `$1` is the list of office roles.
const COMPANIES: &str = "
    SELECT t.id, t.name, t.slug, t.region, t.is_active, t.status::text AS status, t.review,
           t.review_note, t.restricted_at, t.restriction_note, t.subscription_tier, t.trial_ends_at,
           t.created_at, t.submitted_at, t.owner_email, t.currency,
           (SELECT COUNT(*) FROM identity.users u
             WHERE u.tenant_id = t.id AND u.is_active AND u.roles && $1
               AND NOT ('driver' = ANY(u.roles))) AS staff_count,
           (SELECT COUNT(*) FROM identity.users u
             WHERE u.tenant_id = t.id AND u.is_active
               AND u.roles && ARRAY['admin','tenant_admin']::text[]) AS admin_count
      FROM identity.tenants t";

/// Must agree with `CompanyState::of`.
const STATE: &str = "
    CASE WHEN NOT t.is_active OR t.status = 'suspended' THEN 'closed'
         WHEN t.status = 'draft' AND t.review = 'waiting' THEN 'under_review'
         WHEN t.status = 'draft' AND t.review = 'rejected' THEN 'rejected'
         WHEN t.status = 'draft' THEN 'draft'
         WHEN t.restricted_at IS NOT NULL THEN 'restricted'
         ELSE 'active' END";

const STAFF_COLUMNS: &str =
    "id, email, level, active, last_login_at, created_at, firebase_uid IS NOT NULL AS signed_in";

/// The history answers with this many of the newest changes.
const HISTORY_LIMIT: i64 = 100;

#[derive(sqlx::FromRow)]
pub(super) struct CompanyRow {
    id: Uuid,
    name: String,
    slug: String,
    region: Option<String>,
    is_active: bool,
    status: String,
    review: Option<String>,
    review_note: Option<String>,
    restricted_at: Option<DateTime<Utc>>,
    restriction_note: Option<String>,
    subscription_tier: String,
    trial_ends_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    submitted_at: Option<DateTime<Utc>>,
    owner_email: String,
    currency: Option<String>,
    staff_count: i64,
    pub(super) admin_count: i64,
}

impl CompanyRow {
    pub(super) fn state(&self) -> CompanyState {
        CompanyState::of(
            self.is_active,
            status_of(&self.status),
            self.review.as_deref(),
            self.restricted_at.is_some(),
        )
    }

    /// What a change can alter, for the history.
    fn stored(&self) -> Map<String, Value> {
        let value = json!({
            "state": self.state(),
            "is_active": self.is_active,
            "status": self.status,
            "review": self.review,
            "review_note": self.review_note,
            "restricted_at": self.restricted_at,
            "restriction_note": self.restriction_note,
            "plan": self.subscription_tier,
            "trial_ends_at": self.trial_ends_at,
            "currency": self.currency,
        });
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn into_company(self) -> Company {
        let state = self.state();
        Company {
            summary: CompanySummary {
                id: self.id,
                name: self.name,
                slug: self.slug,
                region: self.region,
                state,
                plan: self.subscription_tier,
                trial_ends_at: self.trial_ends_at,
                trial_ended: self.trial_ends_at.is_some_and(|end| end < Utc::now()),
                created_at: self.created_at,
                submitted_at: self.submitted_at,
                staff_count: self.staff_count,
                admin_count: self.admin_count,
            },
            owner_email: self.owner_email,
            currency: self.currency,
            review_note: self.review_note,
            restriction_note: self.restriction_note,
            in_effect: None,
        }
    }
}

/// The state before and after, with only the columns that differ.
fn changes(before: &CompanyRow, after: &CompanyRow) -> (Value, Value) {
    let (mut old, mut new) = (before.stored(), after.stored());
    let same: Vec<String> = old
        .iter()
        .filter(|(key, value)| key.as_str() != "state" && new.get(*key) == Some(*value))
        .map(|(key, _)| key.clone())
        .collect();
    for key in same {
        old.remove(&key);
        new.remove(&key);
    }
    (Value::Object(old), Value::Object(new))
}

/// A search term as an `ILIKE` pattern that matches it literally.
fn like_pattern(term: &str) -> String {
    let literal = term.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_");
    format!("%{literal}%")
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct StaffMember {
    pub id: Uuid,
    pub email: String,
    pub level: String,
    pub active: bool,
    pub last_login_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// An identity is linked, so this person can get in.
    #[serde(skip)]
    pub signed_in: bool,
}

impl StaffMember {
    fn stored(&self) -> Value {
        json!({ "id": self.id, "email": self.email, "level": self.level, "active": self.active })
    }

    fn is_active_owner(&self) -> bool {
        self.active && self.level == StaffLevel::Owner.as_str()
    }
}

#[derive(Debug)]
pub enum StaffOutcome {
    Done(StaffMember),
    AlreadyActive,
    NotFound,
    /// It would leave no active owner who has signed in.
    LastOwner,
    /// The person asking is no longer an active owner.
    NotOwner,
}

pub struct PlatformRepo {
    pub(super) pool: PgPool,
}

impl PlatformRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Under review first, longest waiting on top; then the newest.
    pub async fn companies(
        &self,
        state: Option<CompanyState>,
        search: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<CompanySummary>> {
        let sql = format!(
            r"{COMPANIES}
             WHERE ($2::text IS NULL OR {STATE} = $2)
               AND ($3::text IS NULL OR t.name ILIKE $3 ESCAPE '\' OR t.slug ILIKE $3 ESCAPE '\'
                    OR t.owner_email ILIKE $3 ESCAPE '\')
             ORDER BY ({STATE} = 'under_review') DESC,
                      CASE WHEN {STATE} = 'under_review' THEN t.submitted_at END ASC NULLS LAST,
                      t.created_at DESC, t.id
             LIMIT $4 OFFSET $5"
        );
        let rows = sqlx::query_as::<_, CompanyRow>(&sql)
            .bind(STAFF_ROLES)
            .bind(state.map(|s| s.as_str()))
            .bind(search.map(like_pattern))
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(|r| r.into_company().summary).collect())
    }

    pub async fn company(&self, id: Uuid) -> anyhow::Result<Option<Company>> {
        let mut conn = self.pool.acquire().await?;
        Ok(company_row(&mut conn, id).await?.map(CompanyRow::into_company))
    }

    pub async fn history(&self, id: Uuid) -> anyhow::Result<Vec<HistoryEntry>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            action: String,
            actor_email: String,
            old_value: Option<Value>,
            new_value: Option<Value>,
            reason: Option<String>,
            ip: Option<String>,
            created_at: DateTime<Utc>,
        }
        let rows = sqlx::query_as::<_, Row>(
            "SELECT id, action, actor_email, old_value, new_value, reason, ip, created_at
               FROM identity.platform_log WHERE tenant_id = $1
              ORDER BY created_at DESC LIMIT $2",
        )
        .bind(id)
        .bind(HISTORY_LIMIT)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| HistoryEntry {
                id: r.id,
                action: r.action,
                actor_email: r.actor_email,
                old_value: r.old_value,
                new_value: r.new_value,
                reason: r.reason,
                ip: r.ip,
                created_at: r.created_at,
            })
            .collect())
    }

    /// Every restricted or closed company, with its state.
    pub async fn blocked_companies(&self) -> anyhow::Result<Vec<(Uuid, String)>> {
        let sql = format!(
            "SELECT id, state FROM (SELECT t.id, {STATE} AS state FROM identity.tenants t) AS companies
              WHERE state IN ('restricted', 'closed')"
        );
        Ok(sqlx::query_as::<_, (Uuid, String)>(&sql).fetch_all(&self.pool).await?)
    }

    /// Lock the company, check its state, then write the columns and the
    /// history row together.
    pub async fn change(
        &self,
        actor: &PlatformActor,
        id: Uuid,
        change: CompanyChange,
    ) -> anyhow::Result<ChangeOutcome> {
        let mut tx = self.pool.begin().await?;
        // The lock makes a second change wait and then see what this one did.
        let locked: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM identity.tenants WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        if locked.is_none() {
            return Ok(ChangeOutcome::NotFound);
        }
        let Some(before) = company_row(&mut tx, id).await? else {
            return Ok(ChangeOutcome::NotFound);
        };
        if !change.allowed_from(before.state()) {
            return Ok(ChangeOutcome::WrongState(before.state()));
        }

        let update = match &change {
            CompanyChange::Approve { plan, trial_ends_at, currency } => sqlx::query(
                "UPDATE identity.tenants
                    SET status = 'active', review = NULL, review_note = NULL, trial_ends_at = $2,
                        subscription_tier = $3, currency = COALESCE($4, currency), updated_at = now()
                  WHERE id = $1",
            )
            .bind(id)
            .bind(*trial_ends_at)
            .bind(tier_name(*plan))
            .bind(currency.clone()),
            CompanyChange::Reject { reason } => sqlx::query(
                "UPDATE identity.tenants SET review = 'rejected', review_note = $2, updated_at = now()
                  WHERE id = $1",
            )
            .bind(id)
            .bind(reason.clone()),
            CompanyChange::Restrict { reason } => sqlx::query(
                "UPDATE identity.tenants
                    SET restricted_at = now(), restriction_note = $2, updated_at = now()
                  WHERE id = $1",
            )
            .bind(id)
            .bind(reason.clone()),
            CompanyChange::Close { confirm_name, .. } => {
                if !same_name(confirm_name, &before.name) {
                    return Ok(ChangeOutcome::NameMismatch);
                }
                sqlx::query("UPDATE identity.tenants SET is_active = FALSE, updated_at = now() WHERE id = $1")
                    .bind(id)
            }
            CompanyChange::Reopen { .. } => sqlx::query(
                "UPDATE identity.tenants
                    SET is_active = TRUE, status = 'active', review = NULL, review_note = NULL,
                        restricted_at = NULL, restriction_note = NULL, updated_at = now()
                  WHERE id = $1",
            )
            .bind(id),
            CompanyChange::SetPlan { plan, trial_ends_at, .. } => {
                let today = Utc::now().date_naive();
                if trial_end_refused(*trial_ends_at, before.trial_ends_at, today) {
                    return Ok(ChangeOutcome::PastTrialEnd);
                }
                sqlx::query(
                    "UPDATE identity.tenants
                        SET subscription_tier = $2, trial_ends_at = $3, updated_at = now()
                      WHERE id = $1",
                )
                .bind(id)
                .bind(tier_name(*plan))
                .bind(*trial_ends_at)
            }
        };
        update.execute(&mut *tx).await?;

        let after = company_row(&mut tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("company {id} is gone"))?;
        let (old, new) = changes(&before, &after);
        log(&mut tx, actor, Some(id), change.action(), Some(old), Some(new), change.reason()).await?;
        tx.commit().await?;
        Ok(ChangeOutcome::Done(Box::new(after.into_company())))
    }

    pub async fn staff(&self) -> anyhow::Result<Vec<StaffMember>> {
        let sql = format!(
            "SELECT {STAFF_COLUMNS} FROM identity.platform_staff ORDER BY active DESC, email"
        );
        Ok(sqlx::query_as(&sql).fetch_all(&self.pool).await?)
    }

    /// `email` is already in its stored form.
    pub async fn add_staff(
        &self,
        actor: &PlatformActor,
        email: &str,
        level: StaffLevel,
    ) -> anyhow::Result<StaffOutcome> {
        let mut tx = self.pool.begin().await?;
        if lock_as_owner(&mut tx, actor).await?.is_none() {
            return Ok(StaffOutcome::NotOwner);
        }
        let sql = format!("SELECT {STAFF_COLUMNS} FROM identity.platform_staff WHERE email = $1");
        let before: Option<StaffMember> =
            sqlx::query_as(&sql).bind(email).fetch_optional(&mut *tx).await?;
        let after = match &before {
            Some(staff) if staff.active => return Ok(StaffOutcome::AlreadyActive),
            Some(staff) => switch_on(&mut tx, actor, staff.id, level).await?,
            None => {
                let sql = format!(
                    "INSERT INTO identity.platform_staff (email, level, added_by)
                     VALUES ($1, $2, $3) RETURNING {STAFF_COLUMNS}"
                );
                sqlx::query_as(&sql)
                    .bind(email)
                    .bind(level.as_str())
                    .bind(actor.id)
                    .fetch_one(&mut *tx)
                    .await?
            }
        };
        let old = before.map(|s| s.stored());
        log(&mut tx, actor, None, "staff.added", old, Some(after.stored()), None).await?;
        tx.commit().await?;
        Ok(StaffOutcome::Done(after))
    }

    pub async fn change_staff(
        &self,
        actor: &PlatformActor,
        id: Uuid,
        level: StaffLevel,
        active: bool,
    ) -> anyhow::Result<StaffOutcome> {
        let mut tx = self.pool.begin().await?;
        if lock_as_owner(&mut tx, actor).await?.is_none() {
            return Ok(StaffOutcome::NotOwner);
        }
        let sql = format!("SELECT {STAFF_COLUMNS} FROM identity.platform_staff WHERE id = $1");
        let before: Option<StaffMember> =
            sqlx::query_as(&sql).bind(id).fetch_optional(&mut *tx).await?;
        let Some(before) = before else {
            return Ok(StaffOutcome::NotFound);
        };
        // An owner who never signed in may have a mistyped address: they do not
        // count as one who remains, and removing them takes nothing away.
        if before.signed_in && before.is_active_owner() && !(active && level == StaffLevel::Owner) {
            let another: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.platform_staff
                                 WHERE active AND level = 'owner' AND firebase_uid IS NOT NULL
                                   AND id <> $1)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if !another {
                return Ok(StaffOutcome::LastOwner);
            }
        }
        let after = if active && !before.active {
            switch_on(&mut tx, actor, id, level).await?
        } else {
            let sql = format!(
                "UPDATE identity.platform_staff SET level = $2, active = $3 WHERE id = $1
                 RETURNING {STAFF_COLUMNS}"
            );
            sqlx::query_as(&sql)
                .bind(id)
                .bind(level.as_str())
                .bind(active)
                .fetch_one(&mut *tx)
                .await?
        };
        log(&mut tx, actor, None, "staff.changed", Some(before.stored()), Some(after.stored()), None).await?;
        tx.commit().await?;
        Ok(StaffOutcome::Done(after))
    }

    pub async fn review_new_companies(&self) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar("SELECT review_new_companies FROM identity.platform_settings")
            .fetch_one(&self.pool)
            .await?)
    }

    /// `false` when the person asking is no longer an active owner.
    pub async fn set_review_new_companies(
        &self,
        actor: &PlatformActor,
        on: bool,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(before) = lock_as_owner(&mut tx, actor).await? else {
            return Ok(false);
        };
        sqlx::query("UPDATE identity.platform_settings SET review_new_companies = $1")
            .bind(on)
            .execute(&mut *tx)
            .await?;
        log(
            &mut tx,
            actor,
            None,
            "settings.changed",
            Some(json!({ "review_new_companies": before })),
            Some(json!({ "review_new_companies": on })),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
}

pub(super) async fn company_row(conn: &mut PgConnection, id: Uuid) -> anyhow::Result<Option<CompanyRow>> {
    let sql = format!("{COMPANIES} WHERE t.id = $2");
    Ok(sqlx::query_as::<_, CompanyRow>(&sql)
        .bind(STAFF_ROLES)
        .bind(id)
        .fetch_optional(conn)
        .await?)
}

/// Locks the single settings row, so that changes to people and switches happen
/// one at a time, then checks the person asking again: they may have been
/// removed while waiting. Answers the review switch, `None` if they are no
/// longer an active owner.
async fn lock_as_owner(conn: &mut PgConnection, actor: &PlatformActor) -> anyhow::Result<Option<bool>> {
    let review: bool =
        sqlx::query_scalar("SELECT review_new_companies FROM identity.platform_settings FOR UPDATE")
            .fetch_one(&mut *conn)
            .await?;
    let owner: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM identity.platform_staff
                         WHERE id = $1 AND active AND level = 'owner')",
    )
    .bind(actor.id)
    .fetch_one(conn)
    .await?;
    Ok(owner.then_some(review))
}

/// A new id and no linked identity: nothing issued before the removal names
/// this person, and they may sign in with another account.
async fn switch_on(
    conn: &mut PgConnection,
    actor: &PlatformActor,
    id: Uuid,
    level: StaffLevel,
) -> anyhow::Result<StaffMember> {
    let sql = format!(
        "UPDATE identity.platform_staff
            SET id = gen_random_uuid(), firebase_uid = NULL, level = $2, active = TRUE,
                added_by = $3, last_login_at = NULL
          WHERE id = $1 RETURNING {STAFF_COLUMNS}"
    );
    Ok(sqlx::query_as(&sql)
        .bind(id)
        .bind(level.as_str())
        .bind(actor.id)
        .fetch_one(conn)
        .await?)
}

pub(super) async fn log(
    conn: &mut PgConnection,
    actor: &PlatformActor,
    tenant_id: Option<Uuid>,
    action: &str,
    old: Option<Value>,
    new: Option<Value>,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    // The time of writing, not of the transaction's start: one that waited for a
    // lock must not sort before the change it waited for.
    sqlx::query(
        "INSERT INTO identity.platform_log
             (tenant_id, staff_id, actor_email, action, old_value, new_value, reason, ip, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp())",
    )
    .bind(tenant_id)
    .bind(actor.id)
    .bind(&actor.email)
    .bind(action)
    .bind(old)
    .bind(new)
    .bind(reason)
    .bind(&actor.ip)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::like_pattern;

    #[test]
    fn a_search_term_is_matched_as_written() {
        assert_eq!(like_pattern("acme"), "%acme%");
        assert_eq!(like_pattern(r"a_b%c\d"), r"%a\_b\%c\\d%");
    }
}
