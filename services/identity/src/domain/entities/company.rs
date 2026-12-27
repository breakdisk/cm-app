use chrono::{DateTime, NaiveDate, Utc};
use logisticos_types::SubscriptionTier;
use serde::Serialize;
use uuid::Uuid;

use super::{Invitation, TenantStatus};

/// What the platform lets a company do. Derived from its stored columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanyState {
    Draft,
    UnderReview,
    Rejected,
    Active,
    Restricted,
    Closed,
}

impl CompanyState {
    /// `review` only matters while the company is a draft. Closed agrees with
    /// `Tenant::is_closed`.
    pub fn of(is_active: bool, status: TenantStatus, review: Option<&str>, restricted: bool) -> Self {
        if !is_active || status == TenantStatus::Suspended {
            return Self::Closed;
        }
        match (status, review) {
            (TenantStatus::Draft, Some("waiting")) => Self::UnderReview,
            (TenantStatus::Draft, Some("rejected")) => Self::Rejected,
            (TenantStatus::Draft, _) => Self::Draft,
            _ if restricted => Self::Restricted,
            _ => Self::Active,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Draft, Self::UnderReview, Self::Rejected, Self::Active, Self::Restricted, Self::Closed]
            .into_iter()
            .find(|state| state.as_str() == s)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft       => "draft",
            Self::UnderReview => "under_review",
            Self::Rejected    => "rejected",
            Self::Active      => "active",
            Self::Restricted  => "restricted",
            Self::Closed      => "closed",
        }
    }

    pub fn takes_new_work(&self) -> bool {
        *self == Self::Active
    }
}

/// A company's state, with what the company itself is told about it.
#[derive(Debug, Clone, Serialize)]
pub struct Standing {
    pub state: CompanyState,
    pub review_note: Option<String>,
    pub restriction_note: Option<String>,
    pub trial_ends_at: Option<DateTime<Utc>>,
}

/// A company as platform staff list it.
#[derive(Debug, Clone, Serialize)]
pub struct CompanySummary {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub region: Option<String>,
    pub state: CompanyState,
    pub plan: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub trial_ended: bool,
    pub created_at: DateTime<Utc>,
    pub submitted_at: Option<DateTime<Utc>>,
    /// Active users holding an office role, as the company's team list counts them.
    pub staff_count: i64,
    /// Active users who are `admin` or `tenant_admin`.
    pub admin_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Company {
    #[serde(flatten)]
    pub summary: CompanySummary,
    pub owner_email: String,
    pub currency: Option<String>,
    pub review_note: Option<String>,
    pub restriction_note: Option<String>,
    /// Set in the answer to a change: whether the gateway has been told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_effect: Option<bool>,
}

/// One platform change to a company, as its history shows it.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub id: Uuid,
    pub action: String,
    pub actor_email: String,
    pub old_value: Option<serde_json::Value>,
    pub new_value: Option<serde_json::Value>,
    pub reason: Option<String>,
    pub ip: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// What platform staff can do to a company.
#[derive(Debug, Clone)]
pub enum CompanyChange {
    Approve { plan: SubscriptionTier, trial_ends_at: DateTime<Utc>, currency: Option<String> },
    Reject { reason: String },
    Restrict { reason: String },
    Close { reason: String, confirm_name: String },
    Reopen { reason: String },
    SetPlan { plan: SubscriptionTier, trial_ends_at: Option<DateTime<Utc>>, reason: String },
}

impl CompanyChange {
    pub fn allowed_from(&self, state: CompanyState) -> bool {
        use CompanyState::{Active, Closed, Restricted, UnderReview};
        match self {
            Self::Approve { .. } | Self::Reject { .. } => state == UnderReview,
            Self::Restrict { .. } => state == Active,
            Self::Close { .. } | Self::SetPlan { .. } => matches!(state, Active | Restricted),
            Self::Reopen { .. } => matches!(state, Restricted | Closed),
        }
    }

    /// The name of the change in the history.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Approve { .. } => "company.approved",
            Self::Reject { .. }  => "company.rejected",
            Self::Restrict { .. } => "company.restricted",
            Self::Close { .. }   => "company.closed",
            Self::Reopen { .. }  => "company.reopened",
            Self::SetPlan { .. } => "company.plan_set",
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Approve { .. } => None,
            Self::Reject { reason }
            | Self::Restrict { reason }
            | Self::Close { reason, .. }
            | Self::Reopen { reason }
            | Self::SetPlan { reason, .. } => Some(reason),
        }
    }
}

#[derive(Debug)]
pub enum ChangeOutcome {
    Done(Box<Company>),
    WrongState(CompanyState),
    NotFound,
    /// Closing, with a name that is not the company's.
    NameMismatch,
    /// A trial end before today that is not the one already stored.
    PastTrialEnd,
}

/// The answer to inviting a company's first admin, or to renewing or cancelling
/// that invitation.
#[derive(Debug)]
pub enum AdminInviteOutcome {
    Done(Box<Invitation>),
    NotFound,
    WrongState(CompanyState),
    HasAdmin,
    PlatformStaff,
    EmailTaken,
    AlreadyInvited,
    NoInvitation,
}

/// Surrounding spaces are not seen on a screen, so they do not count.
pub fn same_name(typed: &str, stored: &str) -> bool {
    typed.trim() == stored.trim()
}

/// A trial end that has passed can be kept as it is, never newly set.
pub fn trial_end_refused(
    new: Option<DateTime<Utc>>,
    stored: Option<DateTime<Utc>>,
    today: NaiveDate,
) -> bool {
    new.is_some_and(|new| {
        let day = new.date_naive();
        day < today && stored.map(|s| s.date_naive()) != Some(day)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use CompanyState::*;

    #[test]
    fn each_change_starts_from_its_own_states() {
        let reason = || String::from("why");
        let trial_ends_at = Utc::now();
        let plan = SubscriptionTier::Starter;
        let cases: [(CompanyChange, &[CompanyState]); 6] = [
            (CompanyChange::Approve { plan, trial_ends_at, currency: None }, &[UnderReview]),
            (CompanyChange::Reject { reason: reason() }, &[UnderReview]),
            (CompanyChange::Restrict { reason: reason() }, &[Active]),
            (CompanyChange::Close { reason: reason(), confirm_name: reason() }, &[Active, Restricted]),
            (CompanyChange::Reopen { reason: reason() }, &[Restricted, Closed]),
            (CompanyChange::SetPlan { plan, trial_ends_at: None, reason: reason() }, &[Active, Restricted]),
        ];
        for (change, from) in cases {
            for state in [Draft, UnderReview, Rejected, Active, Restricted, Closed] {
                assert_eq!(change.allowed_from(state), from.contains(&state), "{change:?} from {state:?}");
                assert_eq!(CompanyState::parse(state.as_str()), Some(state));
            }
        }
        assert_eq!(CompanyState::parse("gone"), None);
    }

    #[test]
    fn a_past_trial_end_is_only_kept_never_set() {
        let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("date");
        let at = |s: &str| Some(day(s).and_hms_opt(23, 59, 59).expect("time").and_utc());
        let today = day("2030-01-10");
        assert!(!trial_end_refused(None, at("2029-01-01"), today));
        assert!(!trial_end_refused(at("2030-01-10"), None, today));
        assert!(!trial_end_refused(at("2030-01-01"), at("2030-01-01"), today));
        assert!(trial_end_refused(at("2030-01-01"), at("2030-01-02"), today));
        assert!(trial_end_refused(at("2030-01-09"), None, today));
    }

    #[test]
    fn a_typed_name_is_compared_without_surrounding_spaces() {
        assert!(same_name(" Acme ", "Acme"));
        assert!(same_name("Acme", "Acme  "));
        assert!(!same_name("acme", "Acme"));
        assert!(!same_name("Ac me", "Acme"));
    }
}
