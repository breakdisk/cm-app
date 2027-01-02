use serde::{Deserialize, Serialize};
use validator::Validate;

/// Partial update of a tenant's white-label branding. All fields optional —
/// `None` leaves the existing value untouched (or default on first write).
/// `display_name` is required on first creation; enforced in the service layer.
/// Colour fields are validated as hex strings by the domain entity.
#[derive(Debug, Default, Deserialize, Validate)]
pub struct UpdateBrandingCommand {
    #[validate(length(min = 1, max = 100))]
    pub display_name:    Option<String>,
    pub app_tagline:     Option<String>,
    #[validate(url)]
    pub logo_url:        Option<String>,
    #[validate(url)]
    pub logo_dark_url:   Option<String>,
    #[validate(url)]
    pub favicon_url:     Option<String>,
    pub primary_color:   Option<String>,
    pub secondary_color: Option<String>,
    pub accent_color:    Option<String>,
    #[validate(email)]
    pub support_email:   Option<String>,
    pub support_phone:   Option<String>,
    /// Free-form legal copy object: `{ terms, privacy, splash }`.
    pub legal_text:      Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct LoginCommand {
    pub tenant_slug: String,
    #[validate(email)]
    pub email: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct LoginResult {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub token_type: String,
}

/// An invitation for one address. The company and the inviter come from the
/// caller's token.
#[derive(Debug, Deserialize, Validate)]
pub struct CreateInvitationCommand {
    #[validate(email)]
    pub email: String,
    pub role: String,
    #[serde(default)]
    #[validate(length(max = 100))]
    pub first_name: String,
    #[serde(default)]
    #[validate(length(max = 100))]
    pub last_name: String,
    #[validate(length(max = 30))]
    pub phone: Option<String>,
    /// Kept for vendor invitations only.
    #[validate(length(max = 100))]
    pub store_name: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct InviteUserCommand {
    #[validate(email)]
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub roles: Vec<String>,
    /// Optional E.164 phone number. Required for drivers so the Driver App
    /// OTP login can resolve this identity user by phone number.
    pub phone_number: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RefreshTokenCommand {
    pub refresh_token: String,
}

/// No `Debug`: neither token belongs in a log.
#[derive(Deserialize)]
pub struct LogoutCommand {
    pub refresh_token: String,
    /// The signing-out phone's push token, to stop notifying it.
    #[serde(default)]
    pub push_token: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct CreateApiKeyCommand {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    pub scopes: Vec<String>,
    #[validate(range(min = 1, max = 3650))]
    pub expires_in_days: Option<u32>,  // None = no expiry
}

#[derive(Debug, Serialize)]
pub struct CreateApiKeyResult {
    pub key_id: uuid::Uuid,
    pub raw_key: String,    // Only returned once — client must store this
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct ForgotPasswordCommand {
    pub tenant_slug: String,
    #[validate(email)]
    pub email: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct ResetPasswordCommand {
    pub token: String,
    #[validate(length(min = 8))]
    pub new_password: String,
}

#[derive(Debug, Deserialize, Validate)]
pub struct SendVerificationEmailCommand {
    pub tenant_slug: String,
    #[validate(email)]
    pub email: String,
}

#[derive(Debug, Deserialize)]
pub struct VerifyEmailCommand {
    pub token: String,
}

// ─── OTP-based authentication (driver app + customer app) ────────────────────

/// One spelling per destination, so send, verify and the counters agree. Both
/// identifiers at once is refused: the code must prove the one signed in with.
fn otp_key_id(phone: Option<&str>, email: Option<&str>) -> Option<String> {
    match (phone, email) {
        (Some(p), None) => Some(crate::application::services::tenant_service::normalise_phone(p)),
        (None, Some(e)) => Some(e.trim().to_lowercase()),
        _ => None,
    }
}

#[derive(Debug, Deserialize, Validate)]
pub struct OtpSendCommand {
    /// Phone number (E.164 format). Required for phone-based OTP; omit for email-based.
    #[validate(length(min = 7, max = 20))]
    #[serde(default)]
    pub phone_number: Option<String>,
    /// Email address. Required for email-based OTP; omit for phone-based.
    #[serde(default)]
    pub email: Option<String>,
    /// Optional tenant slug; defaults to "default" if omitted.
    pub tenant_slug: Option<String>,
    /// "driver" or "customer"; determines auto-registration role. Defaults to "driver".
    pub role: Option<String>,
}

impl OtpSendCommand {
    /// The phone number or email address the code is delivered to.
    pub fn identifier(&self) -> Option<&str> {
        self.phone_number.as_deref().or(self.email.as_deref())
    }

    /// Redis key part; `None` unless exactly one identifier is given.
    pub fn otp_key_id(&self) -> Option<String> {
        otp_key_id(self.phone_number.as_deref(), self.email.as_deref())
    }
}

#[derive(Debug, Deserialize, Validate)]
pub struct OtpVerifyCommand {
    /// Phone number (E.164 format). Required for phone-based OTP; omit for email-based.
    #[validate(length(min = 7, max = 20))]
    #[serde(default)]
    pub phone_number: Option<String>,
    /// Email address. Required for email-based OTP; omit for phone-based.
    #[serde(default)]
    pub email: Option<String>,
    #[validate(length(equal = 6))]
    pub otp_code: String,
    /// Optional tenant slug; defaults to "default" if omitted.
    pub tenant_slug: Option<String>,
    /// "driver" or "customer"; determines auto-registration role. Defaults to "driver".
    pub role: Option<String>,
}

impl OtpVerifyCommand {
    /// The phone number or email address the code is delivered to.
    pub fn identifier(&self) -> Option<&str> {
        self.phone_number.as_deref().or(self.email.as_deref())
    }

    /// Redis key part; `None` unless exactly one identifier is given.
    pub fn otp_key_id(&self) -> Option<String> {
        otp_key_id(self.phone_number.as_deref(), self.email.as_deref())
    }
}

// ─── Firebase token exchange (server-side bridge) ────────────────────────────
//
// Consumed by the internal endpoint POST /v1/internal/auth/exchange-firebase.
// The landing app verifies the Firebase ID token, then POSTs the claims here
// so identity mints a LogisticOS JWT. See the Firebase → LogisticOS JWT bridge
// spec under docs/superpowers/specs/.

#[derive(Debug, Deserialize, Validate)]
pub struct ExchangeFirebaseCommand {
    #[validate(length(min = 1))]
    pub firebase_uid: String,
    #[validate(email)]
    pub email: String,
    pub email_verified: bool,
    /// "merchant" | "admin" | "partner" | "customer"
    pub role: String,
    pub display_name: Option<String>,
    /// Signed white-label partner context for customer auto-link.
    /// `partner_sig` = HMAC-SHA256(LOGISTICOS_PARTNER_HMAC_SECRET, partner_slug + ":" + firebase_uid)
    pub partner_slug: Option<String>,
    pub partner_sig: Option<String>,
    /// Join the company of this invitation.
    #[serde(default)]
    pub accept_invitation_id: Option<uuid::Uuid>,
    /// Slug of the company to sign up with as a vendor.
    #[serde(default)]
    pub vendor_company: Option<String>,
}

/// A verified identity token of someone signing in as platform staff.
#[derive(Debug, Deserialize)]
pub struct ExchangePlatformCommand {
    pub firebase_uid: String,
    pub email: String,
    pub email_verified: bool,
    /// The sign-in provider named in the identity token.
    pub provider: String,
}

#[derive(Debug, Serialize)]
pub struct ExchangeFirebaseResult {
    pub access_token:  String,
    pub refresh_token: String,
    pub expires_in:    i64,
    pub token_type:    String,
    pub user:          ExchangedUser,
}

#[derive(Debug, Deserialize, Validate)]
pub struct FinalizeTenantCommand {
    #[validate(length(min = 2, max = 100))]
    pub business_name: String,
    /// ISO 4217 currency code, e.g. "USD", "AED", "PHP".
    #[validate(length(equal = 3))]
    pub currency: String,
    /// ISO 3166-1 alpha-2 region code, e.g. "PH", "AE".
    #[validate(length(equal = 2))]
    pub region: String,
}

/// Partial-update command for PUT /v1/tenants/:id. Slug + tier + status are
/// intentionally not editable here — those have first-class endpoints with
/// side-effects (cross-service slug rewrites, billing flips, ops audit).
#[derive(Debug, Deserialize, Validate)]
pub struct UpdateTenantCommand {
    #[validate(length(min = 2, max = 100))]
    #[serde(default)]
    pub name: Option<String>,
    #[validate(email)]
    #[serde(default)]
    pub owner_email: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ExchangedUser {
    pub id:                   String,
    pub tenant_id:             String,
    pub tenant_slug:           String,
    pub email:                 String,
    pub roles:                 Vec<String>,
    pub onboarding_required:   bool,
}

#[derive(Debug, Serialize)]
pub struct OtpVerifyResult {
    pub access_token: String,
    pub refresh_token: String,
    pub driver_id: String,
    pub tenant_id: String,
    pub expires_in: i64,
    pub token_type: String,
}

/// Upgrade (or downgrade) the subscription tier for a tenant.
/// Accepted values match the `SubscriptionTier` snake_case variants:
/// "starter" | "growth" | "business" | "enterprise".
#[derive(Debug, Deserialize, Validate)]
pub struct UpgradeTierCommand {
    #[validate(length(min = 1))]
    pub tier: String,
}

// ─── Driver invite link generation ───────────────────────────────────────────

/// Generates a signed deep-link invite URL for a pre-registered driver.
/// The driver taps the link, the app pre-fills their phone + tenant, and
/// they complete normal OTP login — landing in the correct tenant automatically.
#[derive(Debug, Deserialize)]
pub struct GenerateDriverInviteLinkCommand {
    /// UUID of the pre-registered driver user (must have role "driver" and a phone_number).
    pub user_id: uuid::Uuid,
}

#[derive(Debug, Serialize)]
pub struct GenerateDriverInviteLinkResult {
    /// Fully qualified deep-link URL the admin copies and shares with the driver.
    pub invite_url: String,
    /// ISO 8601 UTC expiry — 72 hours from generation time.
    pub expires_at: String,
}

/// Partial self-update — authenticated user edits their own profile.
/// All fields are optional; absent fields are left unchanged.
#[derive(Debug, Deserialize, Validate)]
pub struct UpdateUserSelfCommand {
    #[validate(length(min = 1, max = 100))]
    #[serde(default)]
    pub first_name: Option<String>,
    #[validate(length(min = 0, max = 100))]
    #[serde(default)]
    pub last_name: Option<String>,
    /// Empty removes the number.
    #[serde(default)]
    pub phone_number: Option<String>,
    /// The code sent to a new `phone_number`; without it the number is refused.
    #[serde(default)]
    pub phone_code: Option<String>,
}

/// Ask for the code that lets the signed-in user save this number.
#[derive(Debug, Deserialize)]
pub struct SendPhoneCodeCommand {
    pub phone_number: String,
}

// ── Platform staff ───────────────────────────────────────────

/// All fields are optional; only an owner may send any of them.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ApproveCompanyCommand {
    pub plan: Option<String>,
    /// `YYYY-MM-DD`; the trial runs to the end of that day, UTC.
    pub trial_ends_on: Option<String>,
    #[validate(length(equal = 3))]
    pub currency: Option<String>,
}

/// The first admin of a company, invited by the platform.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct InviteAdminCommand {
    #[validate(email)]
    pub email: String,
    #[serde(default)]
    #[validate(length(max = 100))]
    pub first_name: String,
    #[serde(default)]
    #[validate(length(max = 100))]
    pub last_name: String,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasonCommand {
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseCompanyCommand {
    pub reason: String,
    pub confirm_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPlanCommand {
    pub plan: String,
    /// Must be sent; `null` means no trial end.
    #[serde(deserialize_with = "Option::deserialize")]
    pub trial_ends_on: Option<String>,
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddStaffCommand {
    pub email: String,
    pub level: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeStaffCommand {
    pub level: String,
    pub active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformSettingsCommand {
    pub review_new_companies: bool,
}

#[cfg(test)]
mod otp_identifier {
    use super::*;

    fn send(phone: Option<&str>, email: Option<&str>) -> Option<String> {
        OtpSendCommand {
            phone_number: phone.map(str::to_owned),
            email: email.map(str::to_owned),
            tenant_slug: None,
            role: None,
        }
        .otp_key_id()
    }

    fn verify(phone: Option<&str>, email: Option<&str>) -> Option<String> {
        OtpVerifyCommand {
            phone_number: phone.map(str::to_owned),
            email: email.map(str::to_owned),
            otp_code: "000000".into(),
            tenant_slug: None,
            role: None,
        }
        .otp_key_id()
    }

    #[test]
    fn formats_of_one_phone_or_email_share_a_key() {
        assert_eq!(send(Some("+63 (917) 123-4567"), None), verify(Some("639171234567"), None));
        assert_eq!(send(None, Some(" Ana@Example.com ")), verify(None, Some("ana@example.com")));
        assert_eq!(send(Some("+639171234567"), None).as_deref(), Some("+639171234567"));
    }

    #[test]
    fn exactly_one_identifier_is_required() {
        for f in [send, verify] {
            assert_eq!(f(None, None), None);
            assert_eq!(f(Some("+639171234567"), Some("ana@example.com")), None);
        }
    }
}
