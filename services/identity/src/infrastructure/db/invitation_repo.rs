//! Invitations. Every write that decides who may hold an address takes the
//! address lock first and the invitation row second.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::auth_identity_repo::insert_row;
use super::user_repo::{holders_of, lock_email, upsert, user_by_id};
use crate::domain::{
    entities::{AuthIdentity, Invitation, InvitationState, User, VENDOR_ROLE},
    repositories::{AcceptOutcome, CreateOutcome, InvitationRepository},
};

pub struct PgInvitationRepository {
    pool: PgPool,
}

impl PgInvitationRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
pub(super) struct Row {
    id:           Uuid,
    tenant_id:    Uuid,
    email:        String,
    role:         String,
    first_name:   String,
    last_name:    String,
    phone:        Option<String>,
    store_name:   Option<String>,
    token_hash:   String,
    invited_by:   Uuid,
    expires_at:   DateTime<Utc>,
    accepted_at:  Option<DateTime<Utc>>,
    accepted_by:  Option<Uuid>,
    cancelled_at: Option<DateTime<Utc>>,
    created_at:   DateTime<Utc>,
    by_platform:  bool,
    void:         bool,
}

impl From<Row> for Invitation {
    fn from(r: Row) -> Self {
        Invitation {
            id: r.id, tenant_id: r.tenant_id, email: r.email, role: r.role,
            first_name: r.first_name, last_name: r.last_name, phone: r.phone,
            store_name: r.store_name, token_hash: r.token_hash, invited_by: r.invited_by,
            expires_at: r.expires_at, accepted_at: r.accepted_at, accepted_by: r.accepted_by,
            cancelled_at: r.cancelled_at, created_at: r.created_at,
            by_platform: r.by_platform, void: r.void,
        }
    }
}

// `void`: a platform invitation stops counting once the company has an admin,
// or its address belongs to active platform staff.
pub(super) const COLUMNS: &str = "id, tenant_id, email, role, first_name, last_name, phone, store_name, \
    token_hash, invited_by, expires_at, accepted_at, accepted_by, cancelled_at, created_at, by_platform, \
    (by_platform AND ( \
        EXISTS (SELECT 1 FROM identity.users u \
                 WHERE u.tenant_id = invitations.tenant_id AND u.is_active \
                   AND u.roles && ARRAY['admin','tenant_admin']::text[]) \
        OR EXISTS (SELECT 1 FROM identity.platform_staff s \
                    WHERE s.active AND s.email = invitations.email))) AS void";
pub(super) const PENDING: &str = "accepted_at IS NULL AND cancelled_at IS NULL";

/// Held while a company gets an admin. Sign-ups in that company are not held up.
pub(super) async fn lock_company(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("SELECT 1 FROM identity.tenants WHERE id = $1 FOR NO KEY UPDATE")
        .bind(tenant_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Locks the address of a company's own invitation; `false` when it has none such.
async fn lock_address_of(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, id: Uuid) -> anyhow::Result<bool> {
    let email: Option<String> =
        sqlx::query_scalar(
            "SELECT email FROM identity.invitations WHERE id = $1 AND tenant_id = $2 AND NOT by_platform",
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(email) = email else { return Ok(false) };
    lock_email(tx, &email).await?;
    Ok(true)
}

#[async_trait]
impl InvitationRepository for PgInvitationRepository {
    async fn create(&self, new: &Invitation) -> anyhow::Result<CreateOutcome> {
        let mut tx = self.pool.begin().await?;
        lock_email(&mut tx, &new.email).await?;
        if !holders_of(&mut tx, &new.email).await?.is_empty() {
            return Ok(CreateOutcome::EmailTaken);
        }
        // An expired one still occupies the unique index, and so does a platform
        // one: whoever gets here manages users, so the company has an admin.
        sqlx::query(&format!(
            "UPDATE identity.invitations SET cancelled_at = now() \
             WHERE tenant_id = $1 AND email = $2 AND (expires_at <= now() OR by_platform) AND {PENDING}"
        ))
        .bind(new.tenant_id)
        .bind(&new.email)
        .execute(&mut *tx)
        .await?;
        let added = sqlx::query(&format!(
            "INSERT INTO identity.invitations \
                 (id, tenant_id, email, role, first_name, last_name, phone, store_name, \
                  token_hash, invited_by, expires_at, created_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) \
             ON CONFLICT (tenant_id, email) WHERE {PENDING} DO NOTHING"
        ))
        .bind(new.id)
        .bind(new.tenant_id)
        .bind(&new.email)
        .bind(&new.role)
        .bind(&new.first_name)
        .bind(&new.last_name)
        .bind(&new.phone)
        .bind(&new.store_name)
        .bind(&new.token_hash)
        .bind(new.invited_by)
        .bind(new.expires_at)
        .bind(new.created_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if added == 0 {
            return Ok(CreateOutcome::AlreadyInvited);
        }
        tx.commit().await?;
        Ok(CreateOutcome::Created)
    }

    async fn find(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Invitation>> {
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.invitations WHERE id = $1 AND tenant_id = $2 AND NOT by_platform"
        ))
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<Invitation>> {
        let row = sqlx::query_as::<_, Row>(&format!("SELECT {COLUMNS} FROM identity.invitations WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Into::into))
    }

    async fn find_by_token_hash(&self, token_hash: &str) -> anyhow::Result<Option<Invitation>> {
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.invitations WHERE token_hash = $1"
        ))
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn list_open(&self, tenant_id: Uuid, vendor: bool) -> anyhow::Result<Vec<Invitation>> {
        let rows = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.invitations \
             WHERE tenant_id = $1 AND (role = $2) = $3 AND NOT by_platform AND {PENDING} ORDER BY created_at"
        ))
        .bind(tenant_id)
        .bind(VENDOR_ROLE)
        .bind(vendor)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn open_for_email(&self, email: &str) -> anyhow::Result<Vec<Invitation>> {
        let rows = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.invitations \
             WHERE email = lower($1) AND expires_at > now() AND {PENDING} ORDER BY created_at"
        ))
        .bind(email)
        .fetch_all(&self.pool)
        .await?;
        let now = Utc::now();
        Ok(rows.into_iter().map(Invitation::from).filter(|i| i.state(now) == InvitationState::Open).collect())
    }

    async fn renew(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        token_hash: &str,
        expires_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<Invitation>> {
        let mut tx = self.pool.begin().await?;
        if !lock_address_of(&mut tx, tenant_id, id).await? {
            return Ok(None);
        }
        let row = sqlx::query_as::<_, Row>(&format!(
            "UPDATE identity.invitations SET token_hash = $3, expires_at = $4 \
             WHERE id = $1 AND tenant_id = $2 AND NOT by_platform AND {PENDING} RETURNING {COLUMNS}"
        ))
        .bind(id)
        .bind(tenant_id)
        .bind(token_hash)
        .bind(expires_at)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.map(Into::into))
    }

    async fn cancel(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        if !lock_address_of(&mut tx, tenant_id, id).await? {
            return Ok(false);
        }
        let done = sqlx::query(&format!(
            "UPDATE identity.invitations SET cancelled_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND NOT by_platform AND {PENDING}"
        ))
        .bind(id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(done == 1)
    }

    async fn accept(
        &self,
        id: Uuid,
        email: &str,
        user: &User,
        identity: &AuthIdentity,
    ) -> anyhow::Result<AcceptOutcome> {
        let email = email.trim().to_lowercase();
        let mut tx = self.pool.begin().await?;
        lock_email(&mut tx, &email).await?;
        // Neither changes, so both are read before the locks they decide on.
        let fixed: Option<(Uuid, String)> =
            sqlx::query_as("SELECT tenant_id, role FROM identity.invitations WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((tenant_id, role)) = fixed else { return Ok(AcceptOutcome::Gone) };
        if role == "tenant_admin" {
            lock_company(&mut tx, tenant_id).await?;
        }
        // Read after the locks, so `void` sees what was committed while waiting.
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT {COLUMNS} FROM identity.invitations WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(invitation) = row.map(Invitation::from) else { return Ok(AcceptOutcome::Gone) };
        if invitation.email != email {
            return Ok(AcceptOutcome::Gone);
        }

        // A second click: this sign-in already used it.
        if let Some(accepted_by) = invitation.accepted_by {
            let same: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.auth_identities \
                  WHERE provider = $1 AND provider_subject = $2 AND user_id = $3)",
            )
            .bind(identity.provider.as_str())
            .bind(&identity.provider_subject)
            .bind(accepted_by)
            .fetch_one(&mut *tx)
            .await?;
            let joined = if same { user_by_id(&mut *tx, accepted_by).await? } else { None };
            return Ok(joined.map_or(AcceptOutcome::Gone, |u| AcceptOutcome::Joined(Box::new(u))));
        }

        let company_open: bool = sqlx::query_scalar("SELECT is_active AND status::text <> 'suspended' FROM identity.tenants WHERE id = $1")
            .bind(invitation.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
        if invitation.state(Utc::now()) != InvitationState::Open || !company_open {
            return Ok(AcceptOutcome::Gone);
        }
        if !holders_of(&mut tx, &email).await?.is_empty() {
            return Ok(AcceptOutcome::EmailTaken);
        }

        // Company, role and address are the stored ones, whatever was passed.
        let mut joined = user.clone();
        joined.tenant_id = logisticos_types::TenantId::from_uuid(invitation.tenant_id);
        joined.roles = vec![invitation.role];
        joined.email = email;
        // A phone number is unique within a company; one already in use is left off.
        if let Some(phone) = &joined.phone_number {
            let used: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM identity.users WHERE tenant_id = $1 AND phone_number = $2)",
            )
            .bind(invitation.tenant_id)
            .bind(phone)
            .fetch_one(&mut *tx)
            .await?;
            if used {
                joined.phone_number = None;
            }
        }
        upsert(&mut *tx, &joined).await?;
        insert_row(&mut *tx, &AuthIdentity { user_id: joined.id.clone(), ..identity.clone() }).await?;
        sqlx::query("UPDATE identity.invitations SET accepted_at = now(), accepted_by = $2 WHERE id = $1")
            .bind(id)
            .bind(joined.id.inner())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(AcceptOutcome::Joined(Box::new(joined)))
    }
}
