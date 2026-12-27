use chrono::{DateTime, Utc};
use serde::Serialize;

use super::TenantStatus;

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
