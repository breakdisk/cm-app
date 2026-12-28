use chrono::{DateTime, Utc};
use logisticos_types::{UserId, TenantId};
use serde::{Deserialize, Serialize};

use super::VENDOR_ROLE;

/// A neighborhood store's staff roles. A user holding one holds only these, on
/// an email address nobody else on the platform has.
pub const STORE_ROLES: &[&str] = &["store_manager", "store_clerk"];

pub fn is_store_user(roles: &[String]) -> bool {
    roles.iter().any(|r| STORE_ROLES.contains(&r.as_str()))
}

pub fn mixes_store_and_other_roles(roles: &[String]) -> bool {
    is_store_user(roles) && roles.iter().any(|r| !STORE_ROLES.contains(&r.as_str()))
}

/// The office roles of a company, strongest first.
pub const STAFF_ROLES: &[&str] = &["tenant_admin", "admin", "dispatcher", "finance", "readonly", "hub_scanner"];

/// The office role to show for a user: the strongest they hold. `None` for a
/// driver or anyone holding no office role.
pub fn team_role(roles: &[String]) -> Option<&'static str> {
    if roles.iter().any(|r| r == "driver") {
        return None;
    }
    STAFF_ROLES.iter().copied().find(|staff| roles.iter().any(|r| r == staff))
}

pub fn is_admin(roles: &[String]) -> bool {
    roles.iter().any(|r| r == "admin" || r == "tenant_admin")
}

/// The portals a user's roles open. Store, staff-only and vendor-only users
/// each have one; anyone else is not narrowed here.
pub fn portal_allows(roles: &[String], portal: &str) -> bool {
    if is_store_user(roles) {
        portal == "partner"
    } else if !roles.is_empty() && roles.iter().all(|r| STAFF_ROLES.contains(&r.as_str())) {
        matches!(portal, "admin" | "tenant_admin")
    } else if !roles.is_empty() && roles.iter().all(|r| r == VENDOR_ROLE) {
        portal == "merchant"
    } else {
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    pub tenant_id: TenantId,
    pub email: String,
    /// Never serialized: every user endpoint returns this struct as JSON, and
    /// until this they returned the hash with it.
    #[serde(skip_serializing, default)]
    pub password_hash: String,
    pub first_name: String,
    pub last_name: String,
    pub roles: Vec<String>,
    pub is_active: bool,
    pub email_verified: bool,
    /// E.164-normalised phone number, e.g. `+639171234567`.
    /// Set when a driver is pre-registered by a Partner portal admin so the
    /// Driver App OTP login can resolve the correct identity user by phone.
    pub phone_number: Option<String>,
    /// The owner entered a code sent to `phone_number`, or staff set it on a
    /// login they created. An unconfirmed number is shown, and nothing else.
    #[serde(default)]
    pub phone_confirmed: bool,
    pub last_login_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl User {
    pub fn new(
        tenant_id: TenantId,
        email: String,
        password_hash: String,
        first_name: String,
        last_name: String,
        roles: Vec<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: UserId::new(),
            tenant_id,
            email,
            password_hash,
            first_name,
            last_name,
            roles,
            is_active: true,
            email_verified: false,
            phone_number: None,
            phone_confirmed: false,
            last_login_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn full_name(&self) -> String {
        format!("{} {}", self.first_name, self.last_name)
    }

    /// The number, if it may stand for this person.
    pub fn confirmed_phone(&self) -> Option<&str> {
        self.phone_number.as_deref().filter(|_| self.phone_confirmed)
    }

    /// Business rule: deactivated users cannot log in.
    pub fn can_login(&self) -> bool {
        self.is_active && self.email_verified
    }

    pub fn assign_role(&mut self, role: &str) {
        if !self.roles.contains(&role.to_owned()) {
            self.roles.push(role.to_owned());
            self.updated_at = Utc::now();
        }
    }

    pub fn revoke_role(&mut self, role: &str) {
        self.roles.retain(|r| r != role);
        self.updated_at = Utc::now();
    }
}

#[cfg(test)]
mod portal_tests {
    use super::*;

    fn allows(roles: &[&str], portal: &str) -> bool {
        let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        portal_allows(&roles, portal)
    }

    #[test]
    fn staff_use_the_admin_portal_and_vendors_the_merchant_portal() {
        for role in STAFF_ROLES {
            assert!(allows(&[role], "admin") && allows(&[role], "tenant_admin"), "{role}");
            for portal in ["merchant", "partner", "customer"] {
                assert!(!allows(&[role], portal), "{role} {portal}");
            }
        }
        assert!(allows(&["vendor"], "merchant"));
        for portal in ["admin", "partner", "customer"] {
            assert!(!allows(&["vendor"], portal), "{portal}");
        }
        assert!(allows(&["store_clerk"], "partner") && !allows(&["store_clerk"], "admin"));
    }

    #[test]
    fn everyone_else_is_not_narrowed() {
        for portal in ["admin", "merchant", "partner", "customer"] {
            for roles in [&["merchant"][..], &["partner"], &["customer"], &["driver", "hub_scanner"],
                          &["finance", "merchant"], &["vendor", "customer"], &[]] {
                assert!(allows(roles, portal), "{roles:?} {portal}");
            }
        }
    }
}

#[cfg(test)]
mod serialization_tests {
    use super::*;

    #[test]
    fn a_user_as_json_never_carries_the_password_hash() {
        let u = User::new(TenantId::new(), "a@b.co".into(), "$argon2id$secret".into(), "A".into(), "B".into(), vec![]);
        let json = serde_json::to_value(&u).unwrap();
        assert!(json.get("password_hash").is_none());
        assert!(!json.to_string().contains("argon2id"));
    }
}
