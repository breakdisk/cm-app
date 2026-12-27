use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

pub const VENDOR_ROLE: &str = "vendor";
/// The roles a person can be invited into.
pub const INVITABLE_ROLES: &[&str] =
    &["tenant_admin", "dispatcher", "finance", "readonly", "hub_scanner", VENDOR_ROLE];
pub const INVITATION_DAYS: i64 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InvitationState {
    Open,
    Expired,
    Accepted,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Invitation {
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// Always lower-case.
    pub email: String,
    pub role: String,
    pub first_name: String,
    pub last_name: String,
    pub phone: Option<String>,
    pub store_name: Option<String>,
    pub token_hash: String,
    pub invited_by: Uuid,
    pub expires_at: DateTime<Utc>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub accepted_by: Option<Uuid>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub by_platform: bool,
    /// Never stored: worked out on every read. A platform invitation that no
    /// longer counts.
    pub void: bool,
}

impl Invitation {
    pub fn state(&self, now: DateTime<Utc>) -> InvitationState {
        if self.accepted_at.is_some() {
            InvitationState::Accepted
        } else if self.cancelled_at.is_some() || self.void {
            InvitationState::Cancelled
        } else if self.expires_at <= now {
            InvitationState::Expired
        } else {
            InvitationState::Open
        }
    }
}

/// The first letter and the domain: enough to know which mailbox was meant.
pub fn email_hint(email: &str) -> String {
    let (local, domain) = email.split_once('@').unwrap_or((email, ""));
    let first: String = local.chars().take(1).collect();
    format!("{first}***@{domain}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn a_hint_shows_the_first_letter_and_the_domain() {
        assert_eq!(email_hint("jo.smith@example.test"), "j***@example.test");
        assert_eq!(email_hint("é@example.test"), "é***@example.test");
    }

    #[test]
    fn state_follows_what_happened_first_and_then_the_clock() {
        let now = Utc::now();
        let mut i = Invitation {
            id: Uuid::new_v4(), tenant_id: Uuid::new_v4(), email: "a@b.test".into(), role: "finance".into(),
            first_name: String::new(), last_name: String::new(), phone: None, store_name: None,
            token_hash: "h".into(), invited_by: Uuid::new_v4(), expires_at: now + Duration::seconds(1),
            accepted_at: None, accepted_by: None, cancelled_at: None, created_at: now,
            by_platform: false, void: false,
        };
        assert_eq!(i.state(now), InvitationState::Open);
        assert_eq!(i.state(i.expires_at), InvitationState::Expired);
        i.cancelled_at = Some(now);
        assert_eq!(i.state(i.expires_at), InvitationState::Cancelled);
        i.accepted_at = Some(now);
        assert_eq!(i.state(now), InvitationState::Accepted);
        (i.accepted_at, i.cancelled_at, i.void) = (None, None, true);
        assert_eq!(i.state(now), InvitationState::Cancelled);
        i.accepted_at = Some(now);
        assert_eq!(i.state(now), InvitationState::Accepted);
    }
}
