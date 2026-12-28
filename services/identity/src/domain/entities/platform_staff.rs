use serde::Serialize;
use uuid::Uuid;

use logisticos_errors::{AppError, AppResult};

/// What a platform staff member may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StaffLevel {
    Owner,
    Reviewer,
}

impl StaffLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Owner    => "owner",
            Self::Reviewer => "reviewer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "owner"    => Some(Self::Owner),
            "reviewer" => Some(Self::Reviewer),
            _          => None,
        }
    }
}

/// A person who works on the platform itself and belongs to no company.
#[derive(Debug, Clone, Serialize)]
pub struct PlatformStaff {
    pub id: Uuid,
    pub email: String,
    pub level: StaffLevel,
    pub active: bool,
}

/// The staff member behind a request, as stored at the time of the request.
#[derive(Debug, Clone)]
pub struct PlatformActor {
    pub id: Uuid,
    pub email: String,
    pub level: StaffLevel,
    /// Where the request came from, for the history.
    pub ip: Option<String>,
}

impl PlatformActor {
    pub fn require_owner(&self) -> AppResult<()> {
        match self.level {
            StaffLevel::Owner => Ok(()),
            StaffLevel::Reviewer => Err(Self::owners_only()),
        }
    }

    /// The answer to anyone who is not an owner.
    pub fn owners_only() -> AppError {
        AppError::Forbidden { resource: logisticos_auth::rbac::permissions::PLATFORM_MANAGE.to_owned() }
    }
}
