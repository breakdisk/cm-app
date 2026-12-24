use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::user_repo::{holders_of, lock_email};
use crate::domain::{
    entities::{platform_role_for, NewPartnerMembership, PartnerMembership, STORE_ROLES},
    repositories::{
        apply_role_change, PartnerBinding, PartnerMembershipRepository, Reactivation, RoleChange, UpsertOutcome,
    },
};

/// The partial unique index that allows one active membership per user.
const ONE_ACTIVE_INDEX: &str = "uq_one_active_partner_membership";

pub struct PgPartnerMembershipRepository {
    pool: PgPool,
}

impl PgPartnerMembershipRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct Row {
    id:         Uuid,
    tenant_id:  Uuid,
    user_id:    Uuid,
    carrier_id: Uuid,
    role:       String,
    status:     String,
    created_at: DateTime<Utc>,
}

impl From<Row> for PartnerMembership {
    fn from(r: Row) -> Self {
        PartnerMembership {
            id: r.id, tenant_id: r.tenant_id, user_id: r.user_id,
            carrier_id: r.carrier_id, role: r.role, status: r.status, created_at: r.created_at,
        }
    }
}

const COLUMNS: &str = "id, tenant_id, user_id, carrier_id, role, status, created_at";

#[async_trait]
impl PartnerMembershipRepository for PgPartnerMembershipRepository {
    async fn binding(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<PartnerBinding> {
        // Active first: a user suspended at one partner but active at another is bound.
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT carrier_id, status FROM identity.partner_memberships WHERE tenant_id = $1 AND user_id = $2 ORDER BY (status = 'active') DESC, created_at DESC",
        )
        .bind(tenant_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(match rows.first() {
            None => PartnerBinding::Unbound,
            Some((carrier_id, status)) if status == "active" => PartnerBinding::Active(*carrier_id),
            Some(_) => PartnerBinding::SuspendedOnly,
        })
    }

    async fn find_active(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<PartnerMembership>> {
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.partner_memberships \
             WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'"
        ))
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn current(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<PartnerMembership>> {
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.partner_memberships \
             WHERE tenant_id = $1 AND user_id = $2 \
             ORDER BY (status = 'active') DESC, created_at DESC LIMIT 1"
        ))
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn remove_member(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // The user row first, as a password change takes it.
        sqlx::query("SELECT 1 FROM identity.users WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(user_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
        let found = sqlx::query(
            "UPDATE identity.partner_memberships SET status = 'suspended' \
             WHERE tenant_id = $1 AND user_id = $2 AND carrier_id = $3",
        )
        .bind(tenant_id)
        .bind(user_id)
        .bind(carrier_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if found == 0 {
            return Ok(false);
        }
        // Taken only now that the row is held: see `sessions_valid_from`.
        sqlx::query(
            "UPDATE identity.users \
             SET roles = ARRAY(SELECT r FROM unnest(roles) AS r WHERE r <> ALL($3)), \
                 sessions_valid_from = $4, updated_at = $4 \
             WHERE id = $1 AND tenant_id = $2 \
               AND NOT EXISTS (SELECT 1 FROM identity.partner_memberships m \
                                WHERE m.tenant_id = $2 AND m.user_id = $1 AND m.status = 'active')",
        )
        .bind(user_id)
        .bind(tenant_id)
        .bind(STORE_ROLES)
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn reactivate(&self, new: &NewPartnerMembership) -> anyhow::Result<Reactivation> {
        let mut tx = self.pool.begin().await?;
        // The user row first, as `remove_member` takes it.
        let user: Option<(String, Vec<String>)> = sqlx::query_as(
            "SELECT email, roles FROM identity.users WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(new.user_id)
        .bind(new.tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((email, roles)) = user else { return Ok(Reactivation::NotSuspended) };
        let recorded: Option<String> = sqlx::query_scalar(
            "SELECT role FROM identity.partner_memberships \
             WHERE tenant_id = $1 AND user_id = $2 AND carrier_id = $3 AND status = 'suspended' FOR UPDATE",
        )
        .bind(new.tenant_id)
        .bind(new.user_id)
        .bind(new.carrier_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(recorded) = recorded else { return Ok(Reactivation::NotSuspended) };
        let elsewhere: Option<Uuid> = sqlx::query_scalar(
            "SELECT carrier_id FROM identity.partner_memberships \
             WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
        )
        .bind(new.tenant_id)
        .bind(new.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(carrier) = elsewhere {
            return Ok(Reactivation::ConflictsWith(carrier));
        }

        if !roles.iter().any(|r| r == platform_role_for(&new.role)) {
            if new.role != recorded || !STORE_ROLES.contains(&recorded.as_str()) {
                return Ok(Reactivation::LacksRole);
            }
            lock_email(&mut tx, &email).await?;
            let holders = holders_of(&mut tx, &email).await?;
            let shared = holders.iter().any(|h| h.id.inner() != new.user_id);
            let Some(me) = holders.into_iter().find(|h| h.id.inner() == new.user_id) else {
                return Ok(Reactivation::NotSuspended);
            };
            let changed = match apply_role_change(me, &recorded, true, shared) {
                RoleChange::Changed(u) => u,
                RoleChange::EmailTaken => return Ok(Reactivation::EmailTaken),
                _ => return Ok(Reactivation::MixedRoles),
            };
            sqlx::query("UPDATE identity.users SET roles = $2, updated_at = now() WHERE id = $1")
                .bind(new.user_id)
                .bind(&changed.roles)
                .execute(&mut *tx)
                .await?;
        }

        let updated = sqlx::query_as::<_, Row>(&format!(
            "UPDATE identity.partner_memberships SET status = 'active', role = $4 \
             WHERE tenant_id = $1 AND user_id = $2 AND carrier_id = $3 RETURNING {COLUMNS}"
        ))
        .bind(new.tenant_id)
        .bind(new.user_id)
        .bind(new.carrier_id)
        .bind(&new.role)
        .fetch_one(&mut *tx)
        .await;
        // A first link elsewhere does not take the user row, so the index decides.
        if let Err(sqlx::Error::Database(e)) = &updated {
            if e.constraint() == Some(ONE_ACTIVE_INDEX) {
                drop(tx);
                return match self.find_active(new.tenant_id, new.user_id).await? {
                    Some(m) => Ok(Reactivation::ConflictsWith(m.carrier_id)),
                    None => Err(anyhow::anyhow!("active membership vanished during reactivation; retry")),
                };
            }
        }
        let row = updated?;
        tx.commit().await?;
        Ok(Reactivation::Active(row.into()))
    }

    async fn upsert_active(&self, new: &NewPartnerMembership) -> anyhow::Result<UpsertOutcome> {
        let inserted = sqlx::query(
            "INSERT INTO identity.partner_memberships (tenant_id, user_id, carrier_id, role, status) \
             VALUES ($1, $2, $3, $4, 'active') \
             ON CONFLICT (tenant_id, user_id, carrier_id) DO NOTHING",
        )
        .bind(new.tenant_id)
        .bind(new.user_id)
        .bind(new.carrier_id)
        .bind(&new.role)
        .execute(&self.pool)
        .await;

        if let Err(sqlx::Error::Database(e)) = &inserted {
            if e.constraint() == Some(ONE_ACTIVE_INDEX) {
                // Another carrier already holds this user. Report which one.
                let existing = self.find_active(new.tenant_id, new.user_id).await?;
                return match existing {
                    Some(m) => Ok(UpsertOutcome::ConflictsWith(m.carrier_id)),
                    // The holder was suspended between the insert and this read:
                    // surface it as an error so the caller retries, not as success.
                    None => Err(anyhow::anyhow!("active membership vanished during upsert; retry")),
                };
            }
        }
        inserted?;

        // First link wins the role, except that a clerk asked for as manager is
        // promoted: a one-person shop is both. Never the other way, and never a
        // suspended row.
        if new.role == "store_manager" {
            sqlx::query(
                "UPDATE identity.partner_memberships SET role = 'store_manager' \
                 WHERE tenant_id = $1 AND user_id = $2 AND carrier_id = $3 \
                   AND status = 'active' AND role = 'store_clerk'",
            )
            .bind(new.tenant_id)
            .bind(new.user_id)
            .bind(new.carrier_id)
            .execute(&self.pool)
            .await?;
        }

        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.partner_memberships \
             WHERE tenant_id = $1 AND user_id = $2 AND carrier_id = $3"
        ))
        .bind(new.tenant_id)
        .bind(new.user_id)
        .bind(new.carrier_id)
        .fetch_one(&self.pool)
        .await?;

        let membership: PartnerMembership = row.into();
        Ok(if membership.status == "active" {
            UpsertOutcome::Active(membership)
        } else {
            UpsertOutcome::Suspended(membership)
        })
    }
}
