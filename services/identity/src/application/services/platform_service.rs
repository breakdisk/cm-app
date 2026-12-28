//! What platform staff do with companies, people and settings. Who may do what
//! is decided here, from the level stored for the person.

use std::{future::Future, sync::Arc};

use chrono::{DateTime, Days, Duration, NaiveDate, Utc};
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{payloads::TenantFinalized, producer::KafkaProducer};
use logisticos_types::SubscriptionTier;
use uuid::Uuid;
use validator::{Validate, ValidateEmail};

use super::{
    invitation_service::new_token,
    platform_auth::normalised,
    tenant_service::{parse_tier, publish_tenant_finalized, EMAIL_TAKEN},
};
use crate::{
    application::commands::{
        AddStaffCommand, ApproveCompanyCommand, ChangeStaffCommand, CloseCompanyCommand,
        InviteAdminCommand, ReasonCommand, SetPlanCommand,
    },
    domain::entities::{
        AdminInviteOutcome, ChangeOutcome, Company, CompanyChange, CompanyState, CompanySummary,
        HistoryEntry, Invitation, PlatformActor, StaffLevel, INVITATION_DAYS,
    },
    infrastructure::{
        cache::company_blocks::CompanyBlocks,
        db::{PlatformRepo, StaffMember, StaffOutcome},
    },
};

const TRIAL_DAYS: u64 = 30;
const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 100;

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.into())
}

fn company_missing(id: Uuid) -> AppError {
    AppError::NotFound { resource: "Company", id: id.to_string() }
}

/// The end of an invitation or a new link made now.
fn link_end() -> DateTime<Utc> {
    Utc::now() + Duration::days(INVITATION_DAYS)
}

fn wrong_state(state: CompanyState) -> String {
    format!("This cannot be done while the company is {}.", state.as_str())
}

/// A refusal with its own code, so that the portal can word each one.
#[derive(Debug)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn admin_answer(
    actor: &PlatformActor,
    company: Uuid,
    action: &str,
    outcome: AdminInviteOutcome,
) -> AppResult<Result<Invitation, Refusal>> {
    let refused = |code, message: &str| Ok(Err(Refusal { code, message: message.into() }));
    match outcome {
        AdminInviteOutcome::Done(invitation) => {
            tracing::info!(tenant_id = %company, staff_id = %actor.id, action, "First admin invitation");
            Ok(Ok(*invitation))
        }
        AdminInviteOutcome::NotFound => Err(company_missing(company)),
        AdminInviteOutcome::NoInvitation => {
            Err(AppError::NotFound { resource: "Invitation", id: format!("for company {company}") })
        }
        AdminInviteOutcome::WrongState(state) => refused("WRONG_STATE", &wrong_state(state)),
        AdminInviteOutcome::HasAdmin => refused("HAS_ADMIN", "This company already has an admin."),
        AdminInviteOutcome::PlatformStaff => {
            refused("PLATFORM_STAFF", "This address belongs to platform staff.")
        }
        AdminInviteOutcome::EmailTaken => refused("EMAIL_TAKEN", EMAIL_TAKEN),
        AdminInviteOutcome::AlreadyInvited => refused("ALREADY_INVITED", "Somebody is already invited."),
    }
}

/// The reason as stored.
fn reason(text: &str) -> AppResult<String> {
    let text = text.trim();
    if !(3..=500).contains(&text.chars().count()) {
        return Err(invalid("reason must be 3 to 500 characters"));
    }
    Ok(text.to_owned())
}

fn end_of(day: NaiveDate) -> AppResult<DateTime<Utc>> {
    let end = day.and_hms_opt(23, 59, 59).ok_or_else(|| invalid("trial_ends_on is out of range"))?;
    Ok(end.and_utc())
}

const PAST_TRIAL: &str = "trial_ends_on must not be in the past";

/// The last moment of a trial that ends on the given date.
fn trial_date(date: &str) -> AppResult<DateTime<Utc>> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| invalid("trial_ends_on must be a date, YYYY-MM-DD"))?;
    end_of(day)
}

/// The end of a trial that starts now, which cannot already be over.
fn trial_end(date: &str, today: NaiveDate) -> AppResult<DateTime<Utc>> {
    let end = trial_date(date)?;
    if end.date_naive() < today {
        return Err(invalid(PAST_TRIAL));
    }
    Ok(end)
}

fn default_trial_end(today: NaiveDate) -> AppResult<DateTime<Utc>> {
    let day = today
        .checked_add_days(Days::new(TRIAL_DAYS))
        .ok_or_else(|| invalid("trial_ends_on is out of range"))?;
    end_of(day)
}

fn level(name: &str) -> AppResult<StaffLevel> {
    StaffLevel::parse(name).ok_or_else(|| invalid("level must be owner or reviewer"))
}

fn staff_answer(outcome: StaffOutcome, id: Option<Uuid>) -> AppResult<StaffMember> {
    match outcome {
        StaffOutcome::Done(staff) => Ok(staff),
        StaffOutcome::AlreadyActive => Err(AppError::Conflict("This person is already added.".into())),
        StaffOutcome::LastOwner => Err(AppError::Conflict(
            "The platform needs at least one owner who has signed in.".into(),
        )),
        StaffOutcome::NotOwner => Err(PlatformActor::owners_only()),
        StaffOutcome::NotFound => Err(AppError::NotFound {
            resource: "Person",
            id: id.map(|id| id.to_string()).unwrap_or_default(),
        }),
    }
}

/// Run the publish in its own task, so it ends even if the caller has gone.
async fn published(
    company: Uuid,
    publish: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) -> bool {
    let failed = match tokio::spawn(publish).await {
        Ok(Ok(())) => return true,
        Ok(Err(e)) => e,
        Err(e) => e.into(),
    };
    tracing::warn!(tenant_id = %company, error = %failed, "Blocked companies not published");
    false
}

pub struct PlatformService {
    repo: Arc<PlatformRepo>,
    kafka: Arc<KafkaProducer>,
    blocks: Arc<CompanyBlocks>,
}

impl PlatformService {
    pub fn new(repo: Arc<PlatformRepo>, kafka: Arc<KafkaProducer>, blocks: Arc<CompanyBlocks>) -> Self {
        Self { repo, kafka, blocks }
    }

    pub async fn companies(
        &self,
        state: Option<&str>,
        search: Option<&str>,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> AppResult<Vec<CompanySummary>> {
        let state = match state.filter(|s| !s.is_empty()) {
            Some(s) => Some(CompanyState::parse(s).ok_or_else(|| invalid("unknown state"))?),
            None => None,
        };
        let search = search.map(str::trim).filter(|s| !s.is_empty());
        let limit = limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let offset = offset.unwrap_or(0).max(0);
        self.repo.companies(state, search, limit, offset).await.map_err(AppError::Internal)
    }

    pub async fn company(&self, id: Uuid) -> AppResult<(Company, Vec<HistoryEntry>)> {
        let company = self
            .repo
            .company(id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| company_missing(id))?;
        let history = self.repo.history(id).await.map_err(AppError::Internal)?;
        Ok((company, history))
    }

    pub async fn approve(
        &self,
        actor: &PlatformActor,
        id: Uuid,
        cmd: ApproveCompanyCommand,
    ) -> AppResult<Company> {
        if cmd.plan.is_some() || cmd.trial_ends_on.is_some() || cmd.currency.is_some() {
            actor.require_owner()?;
        }
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
        let plan = match &cmd.plan {
            Some(name) => parse_tier(name)?,
            None => SubscriptionTier::Starter,
        };
        let today = Utc::now().date_naive();
        let trial_ends_at = match &cmd.trial_ends_on {
            Some(date) => trial_end(date, today)?,
            None => default_trial_end(today)?,
        };
        let change = CompanyChange::Approve { plan, trial_ends_at, currency: cmd.currency };
        let company = self.change(actor, id, change).await?;

        publish_tenant_finalized(&self.kafka, TenantFinalized {
            tenant_id:    company.summary.id,
            name:         company.summary.name.clone(),
            owner_email:  company.owner_email.clone(),
            finalized_at: Utc::now().to_rfc3339(),
            currency:     company.currency.clone().unwrap_or_default(),
            region:       company.summary.region.clone().unwrap_or_default(),
        })
        .await;
        Ok(company)
    }

    pub async fn reject(&self, actor: &PlatformActor, id: Uuid, cmd: ReasonCommand) -> AppResult<Company> {
        let change = CompanyChange::Reject { reason: reason(&cmd.reason)? };
        self.change(actor, id, change).await
    }

    pub async fn restrict(&self, actor: &PlatformActor, id: Uuid, cmd: ReasonCommand) -> AppResult<Company> {
        actor.require_owner()?;
        let change = CompanyChange::Restrict { reason: reason(&cmd.reason)? };
        self.change(actor, id, change).await
    }

    pub async fn close(&self, actor: &PlatformActor, id: Uuid, cmd: CloseCompanyCommand) -> AppResult<Company> {
        actor.require_owner()?;
        let change = CompanyChange::Close { reason: reason(&cmd.reason)?, confirm_name: cmd.confirm_name };
        self.change(actor, id, change).await
    }

    pub async fn reopen(&self, actor: &PlatformActor, id: Uuid, cmd: ReasonCommand) -> AppResult<Company> {
        actor.require_owner()?;
        let change = CompanyChange::Reopen { reason: reason(&cmd.reason)? };
        self.change(actor, id, change).await
    }

    pub async fn set_plan(&self, actor: &PlatformActor, id: Uuid, cmd: SetPlanCommand) -> AppResult<Company> {
        actor.require_owner()?;
        let change = CompanyChange::SetPlan {
            plan: parse_tier(&cmd.plan)?,
            // Whether a past date is the stored one is decided on the locked row.
            trial_ends_at: cmd.trial_ends_on.as_deref().map(trial_date).transpose()?,
            reason: reason(&cmd.reason)?,
        };
        self.change(actor, id, change).await
    }

    /// Every change to a company's state or plan passes through here.
    async fn change(&self, actor: &PlatformActor, id: Uuid, change: CompanyChange) -> AppResult<Company> {
        let action = change.action();
        match self.repo.change(actor, id, change).await.map_err(AppError::Internal)? {
            ChangeOutcome::Done(company) => {
                tracing::info!(tenant_id = %id, staff_id = %actor.id, action, "Company changed");
                // The change is saved; a failed publish is retried by the loop.
                let blocks = Arc::clone(&self.blocks);
                let in_effect = published(id, async move { blocks.publish().await }).await;
                Ok(Company { in_effect: Some(in_effect), ..*company })
            }
            ChangeOutcome::WrongState(state) => Err(AppError::Conflict(wrong_state(state))),
            ChangeOutcome::NotFound => Err(company_missing(id)),
            ChangeOutcome::NameMismatch => Err(invalid("confirm_name must be the company's name")),
            ChangeOutcome::PastTrialEnd => Err(invalid(PAST_TRIAL)),
        }
    }

    /// The invitation the company page shows: none once there is an admin.
    pub async fn admin_invitation(&self, company: &CompanySummary) -> AppResult<Option<Invitation>> {
        if company.admin_count > 0 {
            return Ok(None);
        }
        self.repo.admin_invitation(company.id).await.map_err(AppError::Internal)
    }

    /// Answers the invitation and the token for its link, which is not kept.
    pub async fn invite_admin(
        &self,
        actor: &PlatformActor,
        company: Uuid,
        cmd: InviteAdminCommand,
    ) -> AppResult<Result<(Invitation, String), Refusal>> {
        actor.require_owner()?;
        let email = normalised(&cmd.email)
            .ok_or_else(|| invalid("email must be an address in ASCII characters"))?;
        let cmd = InviteAdminCommand { email, ..cmd };
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
        let reason = reason(&cmd.reason)?;
        let (token, token_hash) = new_token();
        let invitation = Invitation {
            id: Uuid::new_v4(),
            tenant_id: company,
            email: cmd.email,
            role: "tenant_admin".into(),
            first_name: cmd.first_name.trim().to_owned(),
            last_name: cmd.last_name.trim().to_owned(),
            phone: None,
            store_name: None,
            token_hash,
            invited_by: actor.id,
            expires_at: link_end(),
            accepted_at: None,
            accepted_by: None,
            cancelled_at: None,
            created_at: Utc::now(),
            by_platform: true,
            void: false,
        };
        let outcome =
            self.repo.invite_admin(actor, &invitation, &reason).await.map_err(AppError::Internal)?;
        Ok(admin_answer(actor, company, "invited", outcome)?.map(|invitation| (invitation, token)))
    }

    /// A new link and seven more days. The old link stops working.
    pub async fn renew_admin_invitation(
        &self,
        actor: &PlatformActor,
        company: Uuid,
    ) -> AppResult<Result<(Invitation, String), Refusal>> {
        actor.require_owner()?;
        let (token, hash) = new_token();
        let outcome = self
            .repo
            .renew_admin_invitation(actor, company, &hash, link_end())
            .await
            .map_err(AppError::Internal)?;
        Ok(admin_answer(actor, company, "renewed", outcome)?.map(|invitation| (invitation, token)))
    }

    pub async fn cancel_admin_invitation(
        &self,
        actor: &PlatformActor,
        company: Uuid,
    ) -> AppResult<Result<(), Refusal>> {
        actor.require_owner()?;
        let outcome =
            self.repo.cancel_admin_invitation(actor, company).await.map_err(AppError::Internal)?;
        Ok(admin_answer(actor, company, "cancelled", outcome)?.map(|_| ()))
    }

    pub async fn staff(&self, actor: &PlatformActor) -> AppResult<Vec<StaffMember>> {
        actor.require_owner()?;
        self.repo.staff().await.map_err(AppError::Internal)
    }

    pub async fn add_staff(&self, actor: &PlatformActor, cmd: AddStaffCommand) -> AppResult<StaffMember> {
        actor.require_owner()?;
        let email = normalised(&cmd.email)
            .filter(|e| e.validate_email())
            .ok_or_else(|| invalid("email must be an address in ASCII characters"))?;
        let level = level(&cmd.level)?;
        let outcome = self.repo.add_staff(actor, &email, level).await.map_err(AppError::Internal)?;
        staff_answer(outcome, None)
    }

    pub async fn change_staff(
        &self,
        actor: &PlatformActor,
        id: Uuid,
        cmd: ChangeStaffCommand,
    ) -> AppResult<StaffMember> {
        actor.require_owner()?;
        let level = level(&cmd.level)?;
        let outcome = self
            .repo
            .change_staff(actor, id, level, cmd.active)
            .await
            .map_err(AppError::Internal)?;
        staff_answer(outcome, Some(id))
    }

    pub async fn review_new_companies(&self) -> AppResult<bool> {
        self.repo.review_new_companies().await.map_err(AppError::Internal)
    }

    pub async fn set_review_new_companies(&self, actor: &PlatformActor, on: bool) -> AppResult<()> {
        actor.require_owner()?;
        if !self.repo.set_review_new_companies(actor, on).await.map_err(AppError::Internal)? {
            return Err(PlatformActor::owners_only());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("date")
    }

    #[test]
    fn a_trial_ends_with_its_date() {
        let today = day("2030-01-10");
        assert_eq!(trial_end("2030-01-10", today).expect("today").to_rfc3339(), "2030-01-10T23:59:59+00:00");
        assert_eq!(default_trial_end(today).expect("default").to_rfc3339(), "2030-02-09T23:59:59+00:00");
        for bad in ["2030-01-09", "10/01/2030", "2030-13-01", ""] {
            assert!(trial_end(bad, today).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_publish_finishes_when_the_caller_is_gone() {
        let (go, waits) = tokio::sync::oneshot::channel::<()>();
        let (done, finished) = tokio::sync::oneshot::channel::<()>();
        let caller = tokio::spawn(published(Uuid::nil(), async move {
            waits.await?;
            done.send(()).map_err(|()| anyhow::anyhow!("nobody listening"))
        }));
        tokio::task::yield_now().await;
        caller.abort();
        assert!(caller.await.is_err(), "the caller is gone");
        go.send(()).expect("the publish is still waiting");
        finished.await.expect("and finishes");
    }

    #[tokio::test]
    async fn a_publish_that_fails_or_panics_is_not_in_effect() {
        assert!(published(Uuid::nil(), async { Ok(()) }).await);
        assert!(!published(Uuid::nil(), async { Err(anyhow::anyhow!("no")) }).await);
        assert!(!published(Uuid::nil(), async { panic!("boom") }).await);
    }

    #[test]
    fn a_reason_is_trimmed_and_bounded() {
        assert_eq!(reason("  abc  ").expect("reason"), "abc");
        assert!(reason(&"é".repeat(500)).is_ok());
        for bad in ["", "  ab  "] {
            assert!(reason(bad).is_err(), "{bad:?}");
        }
        assert!(reason(&"x".repeat(501)).is_err());
    }
}
