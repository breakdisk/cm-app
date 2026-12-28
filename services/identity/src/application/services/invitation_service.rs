use std::sync::Arc;

use chrono::{Duration, Utc};
use logisticos_auth::password::hash_password;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::TenantId;
use uuid::Uuid;

use super::auth_service::sha2_hash;
use super::tenant_service::{generate_temp_password, normalise_phone, EMAIL_TAKEN};
use crate::{
    application::commands::CreateInvitationCommand,
    domain::{
        entities::{
            email_hint, AuthIdentity, AuthProvider, Invitation, InvitationState, Tenant, User,
            INVITABLE_ROLES, INVITATION_DAYS, VENDOR_ROLE,
        },
        repositories::{AcceptOutcome, CreateOutcome, InvitationRepository, TenantRepository},
    },
    infrastructure::db::{NewAuditEntry, PgAuditLogRepository},
};

const ALREADY_INVITED: &str = "This email address is already invited.";

/// What someone holding a link may see before signing in.
#[derive(Debug, serde::Serialize)]
pub struct InvitationPreview {
    pub id: Uuid,
    pub company: String,
    pub role: String,
    pub email_hint: String,
    pub store_name: Option<String>,
    pub state: InvitationState,
}

/// What a signed-in address may join.
#[derive(Debug, serde::Serialize)]
pub struct OpenInvitation {
    pub id: Uuid,
    pub company: String,
    pub role: String,
}

pub struct InvitationService {
    invitations: Arc<dyn InvitationRepository>,
    tenants: Arc<dyn TenantRepository>,
    audit_log: Arc<PgAuditLogRepository>,
}

/// The token for the link and the hash that is stored.
pub(super) fn new_token() -> (String, String) {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let hash = sha2_hash(token.as_bytes());
    (token, hash)
}

fn not_found(id: impl ToString) -> AppError {
    AppError::NotFound { resource: "Invitation", id: id.to_string() }
}

impl InvitationService {
    pub fn new(
        invitations: Arc<dyn InvitationRepository>,
        tenants: Arc<dyn TenantRepository>,
        audit_log: Arc<PgAuditLogRepository>,
    ) -> Self {
        Self { invitations, tenants, audit_log }
    }

    async fn company(&self, tenant_id: Uuid) -> AppResult<Tenant> {
        self.tenants
            .find_by_id(&TenantId::from_uuid(tenant_id))
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Tenant", id: tenant_id.to_string() })
    }

    /// Returns the invitation and the token for its link, which is not kept.
    pub async fn create(
        &self,
        tenant_id: Uuid,
        invited_by: Uuid,
        cmd: CreateInvitationCommand,
    ) -> AppResult<(Invitation, String)> {
        use validator::Validate;
        let email = cmd.email.trim().to_lowercase();
        let cmd = CreateInvitationCommand { email, ..cmd };
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
        if !INVITABLE_ROLES.contains(&cmd.role.as_str()) {
            return Err(AppError::Validation(format!("The role '{}' cannot be invited", cmd.role)));
        }
        if self.company(tenant_id).await?.is_closed() {
            return Err(AppError::BusinessRule("Cannot invite users to a suspended tenant".into()));
        }

        let filled = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let (token, token_hash) = new_token();
        let now = Utc::now();
        let invitation = Invitation {
            id: Uuid::new_v4(),
            tenant_id,
            email: cmd.email,
            store_name: filled(cmd.store_name).filter(|_| cmd.role == VENDOR_ROLE),
            role: cmd.role,
            first_name: cmd.first_name.trim().to_owned(),
            last_name: cmd.last_name.trim().to_owned(),
            phone: filled(cmd.phone).map(|p| normalise_phone(&p)),
            token_hash,
            invited_by,
            expires_at: now + Duration::days(INVITATION_DAYS),
            accepted_at: None,
            accepted_by: None,
            cancelled_at: None,
            created_at: now,
            by_platform: false,
            void: false,
        };
        match self.invitations.create(&invitation).await.map_err(AppError::Internal)? {
            CreateOutcome::Created => Ok((invitation, token)),
            CreateOutcome::AlreadyInvited => Err(AppError::Conflict(ALREADY_INVITED.into())),
            CreateOutcome::EmailTaken => Err(AppError::Conflict(EMAIL_TAKEN.into())),
        }
    }

    pub async fn find(&self, tenant_id: Uuid, id: Uuid) -> AppResult<Invitation> {
        self.invitations
            .find(tenant_id, id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| not_found(id))
    }

    /// The open and expired invitations, of vendors or of staff.
    pub async fn list(&self, tenant_id: Uuid, vendor: bool) -> AppResult<Vec<Invitation>> {
        self.invitations.list_open(tenant_id, vendor).await.map_err(AppError::Internal)
    }

    /// A new link and seven more days. The old link stops working.
    pub async fn renew(&self, tenant_id: Uuid, id: Uuid) -> AppResult<(Invitation, String)> {
        let (token, hash) = new_token();
        let invitation = self
            .invitations
            .renew(tenant_id, id, &hash, Utc::now() + Duration::days(INVITATION_DAYS))
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| not_found(id))?;
        Ok((invitation, token))
    }

    pub async fn cancel(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        if self.invitations.cancel(tenant_id, id).await.map_err(AppError::Internal)? {
            Ok(())
        } else {
            Err(not_found(id))
        }
    }

    pub async fn preview(&self, token: &str) -> AppResult<InvitationPreview> {
        let invitation = self
            .invitations
            .find_by_token_hash(&sha2_hash(token.as_bytes()))
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| not_found("for that link"))?;
        let company = self.company(invitation.tenant_id).await?;
        Ok(InvitationPreview {
            id: invitation.id,
            company: company.name,
            email_hint: email_hint(&invitation.email),
            state: invitation.state(Utc::now()),
            role: invitation.role,
            store_name: invitation.store_name,
        })
    }

    pub async fn for_email(&self, email: &str) -> AppResult<Vec<OpenInvitation>> {
        let email = email.trim().to_lowercase();
        let found = self.invitations.open_for_email(&email).await.map_err(AppError::Internal)?;
        let mut open = Vec::with_capacity(found.len());
        for invitation in found {
            let company = self.company(invitation.tenant_id).await?;
            if !company.is_closed() {
                open.push(OpenInvitation { id: invitation.id, company: company.name, role: invitation.role });
            }
        }
        Ok(open)
    }

    /// Creates the account for a verified address and links the sign-in to it.
    pub async fn accept(
        &self,
        id: Uuid,
        verified_email: &str,
        provider: AuthProvider,
        subject: &str,
    ) -> AppResult<AcceptOutcome> {
        let Some(invitation) = self.invitations.find_by_id(id).await.map_err(AppError::Internal)? else {
            return Ok(AcceptOutcome::Gone);
        };
        let email = verified_email.trim().to_lowercase();
        // As for any invited user: a password nobody knows.
        let password_hash = hash_password(&generate_temp_password())
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        let mut user = User::new(
            TenantId::from_uuid(invitation.tenant_id),
            email.clone(),
            password_hash,
            invitation.first_name,
            invitation.last_name,
            vec![invitation.role.clone()],
        );
        user.phone_number = invitation.phone;
        user.email_verified = true;
        let identity = AuthIdentity::new(user.id.clone(), provider, subject.to_owned(), email.clone());

        let outcome = self
            .invitations
            .accept(id, &email, &user, &identity)
            .await
            .map_err(AppError::Internal)?;
        // A repeated click returns the earlier account and is not recorded again.
        if matches!(&outcome, AcceptOutcome::Joined(joined) if joined.id == user.id) {
            let entry = NewAuditEntry {
                tenant_id: invitation.tenant_id,
                actor_id: user.id.inner(),
                actor_email: email,
                action: "invitation.accepted".into(),
                resource: format!("{} {id}", invitation.role),
            };
            if let Err(err) = self.audit_log.append(&entry).await {
                tracing::warn!(err = %err, "could not write the audit entry");
            }
        }
        Ok(outcome)
    }
}
