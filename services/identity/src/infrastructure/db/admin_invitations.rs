//! The platform's invitation of a company's first admin. Locks are taken in the
//! order address, company, invitation.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

use super::invitation_repo::{lock_company, Row, COLUMNS, PENDING};
use super::platform_repo::{company_row, log, PlatformRepo};
use super::user_repo::{holders_of, lock_email};
use crate::domain::entities::{AdminInviteOutcome, CompanyState, Invitation, PlatformActor};

const ROLE: &str = "tenant_admin";

impl PlatformRepo {
    /// The newest pending `tenant_admin` invitation, whoever sent it, expired
    /// ones included.
    pub async fn admin_invitation(&self, company: Uuid) -> anyhow::Result<Option<Invitation>> {
        let mut conn = self.pool.acquire().await?;
        newest_pending(&mut conn, company).await
    }

    pub async fn invite_admin(
        &self,
        actor: &PlatformActor,
        new: &Invitation,
        reason: &str,
    ) -> anyhow::Result<AdminInviteOutcome> {
        let mut tx = self.pool.begin().await?;
        lock_email(&mut tx, &new.email).await?;
        lock_company(&mut tx, new.tenant_id).await?;
        if let Some(refused) = refusal(&mut tx, new.tenant_id, &new.email).await? {
            return Ok(refused);
        }
        // Expired ones still occupy the unique index.
        sqlx::query(&format!(
            "UPDATE identity.invitations SET cancelled_at = now() \
             WHERE tenant_id = $1 AND (email = $2 OR role = $3) AND expires_at <= now() AND {PENDING}"
        ))
        .bind(new.tenant_id)
        .bind(&new.email)
        .bind(ROLE)
        .execute(&mut *tx)
        .await?;
        if another_open(&mut tx, new.tenant_id, new.id).await? {
            return Ok(AdminInviteOutcome::AlreadyInvited);
        }
        // Nothing is added when the address is pending here under another role.
        let added = sqlx::query(&format!(
            "INSERT INTO identity.invitations \
                 (id, tenant_id, email, role, first_name, last_name, token_hash, invited_by, \
                  expires_at, created_at, by_platform) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (tenant_id, email) WHERE {PENDING} DO NOTHING"
        ))
        .bind(new.id)
        .bind(new.tenant_id)
        .bind(&new.email)
        .bind(&new.role)
        .bind(&new.first_name)
        .bind(&new.last_name)
        .bind(&new.token_hash)
        .bind(new.invited_by)
        .bind(new.expires_at)
        .bind(new.created_at)
        .bind(new.by_platform)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if added == 0 {
            return Ok(AdminInviteOutcome::AlreadyInvited);
        }
        let who = json!({ "admin_email": new.email });
        let actions = ("company.admin_invited", "invitation.created");
        record(&mut tx, actor, new, actions, None, Some(who), Some(reason)).await?;
        tx.commit().await?;
        Ok(AdminInviteOutcome::Done(Box::new(new.clone())))
    }

    /// The invitation becomes the platform's, whoever had sent it.
    pub async fn renew_admin_invitation(
        &self,
        actor: &PlatformActor,
        company: Uuid,
        token_hash: &str,
        expires_at: DateTime<Utc>,
    ) -> anyhow::Result<AdminInviteOutcome> {
        let mut tx = self.pool.begin().await?;
        let invitation = match lock_newest_pending(&mut tx, company).await? {
            Ok(invitation) => invitation,
            Err(outcome) => return Ok(outcome),
        };
        if let Some(refused) = refusal(&mut tx, company, &invitation.email).await? {
            return Ok(refused);
        }
        if another_open(&mut tx, company, invitation.id).await? {
            return Ok(AdminInviteOutcome::AlreadyInvited);
        }
        let renewed: Invitation = sqlx::query_as::<_, Row>(&format!(
            "UPDATE identity.invitations \
                SET token_hash = $2, expires_at = $3, by_platform = TRUE, invited_by = $4 \
              WHERE id = $1 RETURNING {COLUMNS}"
        ))
        .bind(invitation.id)
        .bind(token_hash)
        .bind(expires_at)
        .bind(actor.id)
        .fetch_one(&mut *tx)
        .await?
        .into();
        let who = json!({ "admin_email": renewed.email });
        let actions = ("company.admin_invitation_renewed", "invitation.renewed");
        record(&mut tx, actor, &renewed, actions, Some(who.clone()), Some(who), None).await?;
        tx.commit().await?;
        Ok(AdminInviteOutcome::Done(Box::new(renewed)))
    }

    /// Allowed in every state. With an admin, only the platform's own: the
    /// company's invitations are then the admin's to manage.
    pub async fn cancel_admin_invitation(
        &self,
        actor: &PlatformActor,
        company: Uuid,
    ) -> anyhow::Result<AdminInviteOutcome> {
        let mut tx = self.pool.begin().await?;
        let invitation = match lock_newest_pending(&mut tx, company).await? {
            Ok(invitation) => invitation,
            Err(outcome) => return Ok(outcome),
        };
        if !invitation.by_platform
            && company_row(&mut tx, company).await?.is_some_and(|row| row.admin_count > 0)
        {
            return Ok(AdminInviteOutcome::NoInvitation);
        }
        sqlx::query("UPDATE identity.invitations SET cancelled_at = now() WHERE id = $1")
            .bind(invitation.id)
            .execute(&mut *tx)
            .await?;
        let who = json!({ "admin_email": invitation.email });
        let actions = ("company.admin_invitation_cancelled", "invitation.cancelled");
        record(&mut tx, actor, &invitation, actions, Some(who), None, None).await?;
        tx.commit().await?;
        Ok(AdminInviteOutcome::Done(Box::new(invitation)))
    }
}

async fn newest_pending(conn: &mut PgConnection, company: Uuid) -> anyhow::Result<Option<Invitation>> {
    let row = sqlx::query_as::<_, Row>(&format!(
        "SELECT {COLUMNS} FROM identity.invitations \
         WHERE tenant_id = $1 AND role = $2 AND {PENDING} ORDER BY created_at DESC, id LIMIT 1"
    ))
    .bind(company)
    .bind(ROLE)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(Into::into))
}

/// Whether a `tenant_admin` invitation other than `except` can still be used.
async fn another_open(conn: &mut PgConnection, company: Uuid, except: Uuid) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM identity.invitations \
         WHERE tenant_id = $1 AND role = $2 AND id <> $3 AND expires_at > now() AND {PENDING})"
    ))
    .bind(company)
    .bind(ROLE)
    .bind(except)
    .fetch_one(conn)
    .await?)
}

/// Finds the invitation for its address, locks, then reads it again.
async fn lock_newest_pending(
    tx: &mut Transaction<'_, Postgres>,
    company: Uuid,
) -> anyhow::Result<Result<Invitation, AdminInviteOutcome>> {
    if company_row(tx, company).await?.is_none() {
        return Ok(Err(AdminInviteOutcome::NotFound));
    }
    let Some(found) = newest_pending(tx, company).await? else {
        return Ok(Err(AdminInviteOutcome::NoInvitation));
    };
    lock_email(tx, &found.email).await?;
    lock_company(tx, company).await?;
    let row = sqlx::query_as::<_, Row>(&format!(
        "SELECT {COLUMNS} FROM identity.invitations WHERE id = $1 AND {PENDING} FOR UPDATE"
    ))
    .bind(found.id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(Invitation::from).ok_or(AdminInviteOutcome::NoInvitation))
}

/// Why this address cannot be the company's first admin. Ask with the address
/// and the company locked.
async fn refusal(
    tx: &mut Transaction<'_, Postgres>,
    company: Uuid,
    email: &str,
) -> anyhow::Result<Option<AdminInviteOutcome>> {
    let Some(row) = company_row(tx, company).await? else {
        return Ok(Some(AdminInviteOutcome::NotFound));
    };
    let state = row.state();
    if !matches!(state, CompanyState::Active | CompanyState::Restricted) {
        return Ok(Some(AdminInviteOutcome::WrongState(state)));
    }
    if row.admin_count > 0 {
        return Ok(Some(AdminInviteOutcome::HasAdmin));
    }
    let staff: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM identity.platform_staff WHERE active AND email = $1)",
    )
    .bind(email)
    .fetch_one(&mut **tx)
    .await?;
    if staff {
        return Ok(Some(AdminInviteOutcome::PlatformStaff));
    }
    let taken = !holders_of(tx, email).await?.is_empty();
    Ok(taken.then_some(AdminInviteOutcome::EmailTaken))
}

/// The platform's history row, and the company's, which does not name the person.
async fn record(
    conn: &mut PgConnection,
    actor: &PlatformActor,
    invitation: &Invitation,
    (platform_action, company_action): (&str, &str),
    old: Option<Value>,
    new: Option<Value>,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    log(conn, actor, Some(invitation.tenant_id), platform_action, old, new, reason).await?;
    sqlx::query(
        "INSERT INTO identity.tenant_audit_log (tenant_id, actor_id, actor_email, action, resource)
         VALUES ($1, NULL, 'CargoMarket', $2, $3)",
    )
    .bind(invitation.tenant_id)
    .bind(company_action)
    .bind(format!("{ROLE} {}", invitation.id))
    .execute(conn)
    .await?;
    Ok(())
}
