//! Sign-in of platform staff. The caller of the internal routes has verified the
//! identity token; who may sign in is decided here.

use std::sync::Arc;

use logisticos_auth::{claims::{Claims, RefreshClaims}, jwt::JwtService};
use logisticos_errors::{AppError, AppResult};
use uuid::Uuid;

use crate::{
    application::commands::{ExchangePlatformCommand, LoginResult},
    domain::{entities::PlatformStaff, repositories::PlatformStaffRepository},
};

pub const PLATFORM_ACCESS_SECONDS: i64 = 900;
/// How long a sign-in lasts from its start, however often it is refreshed.
pub const PLATFORM_SESSION_SECONDS: i64 = 43_200;

const PROVIDER: &str = "google.com";

/// One answer for every reason; the reason goes to the log only.
fn refused(reason: &str) -> AppError {
    tracing::warn!(reason, "platform sign-in refused");
    AppError::Forbidden { resource: "platform_refused".into() }
}

/// ASCII only: other letters can lower-case into ASCII ones and pass for
/// another address.
pub(crate) fn normalised(email: &str) -> Option<String> {
    let email = email.trim();
    email.is_ascii().then(|| email.to_ascii_lowercase())
}

pub struct PlatformAuthService {
    staff: Arc<dyn PlatformStaffRepository>,
    jwt: Arc<JwtService>,
}

impl PlatformAuthService {
    pub fn new(staff: Arc<dyn PlatformStaffRepository>, jwt: Arc<JwtService>) -> Self {
        Self { staff, jwt }
    }

    pub async fn is_staff(&self, email: &str) -> AppResult<bool> {
        let Some(email) = normalised(email) else {
            return Ok(false);
        };
        let found = self.staff.find_active_by_email(&email).await.map_err(AppError::Internal)?;
        Ok(found.is_some())
    }

    pub async fn find_active(&self, id: Uuid) -> AppResult<Option<PlatformStaff>> {
        self.staff.find_active(id).await.map_err(AppError::Internal)
    }

    pub async fn exchange(&self, cmd: ExchangePlatformCommand) -> AppResult<LoginResult> {
        if cmd.provider != PROVIDER {
            return Err(refused("provider"));
        }
        if !cmd.email_verified {
            return Err(refused("address not verified"));
        }
        if cmd.firebase_uid.is_empty() {
            return Err(refused("no identity"));
        }
        let email = normalised(&cmd.email).ok_or_else(|| refused("not staff"))?;
        let staff = self
            .staff
            .find_active_by_email(&email)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| refused("not staff"))?;
        if !self.staff.bind_sign_in(staff.id, &cmd.firebase_uid).await.map_err(AppError::Internal)? {
            return Err(refused("another identity"));
        }
        let refresh = RefreshClaims::for_platform(staff.id, PLATFORM_SESSION_SECONDS);
        let tokens = self.tokens(&staff, refresh)?;
        tracing::info!(staff_id = %staff.id, "Platform sign-in");
        Ok(tokens)
    }

    /// The next tokens of a sign-in, for the person as they are stored now.
    pub(crate) async fn renew(&self, previous: &RefreshClaims) -> AppResult<LoginResult> {
        let id = previous.sub.parse().map_err(|_| AppError::Unauthorized("Malformed token".into()))?;
        let staff = self
            .find_active(id)
            .await?
            .ok_or_else(|| AppError::Unauthorized("Account inactive".into()))?;
        self.tokens(&staff, RefreshClaims::continuing(previous, PLATFORM_SESSION_SECONDS))
    }

    fn tokens(&self, staff: &PlatformStaff, refresh: RefreshClaims) -> AppResult<LoginResult> {
        let mut claims = Claims::for_platform(
            staff.id, staff.email.clone(), staff.level.as_str(), PLATFORM_ACCESS_SECONDS,
        );
        // Never past the end of the sign-in.
        claims.exp = claims.exp.min(refresh.exp);
        let expires_in = claims.exp - claims.iat;
        if expires_in <= 0 {
            return Err(AppError::Unauthorized("Session ended".into()));
        }
        Ok(LoginResult {
            access_token:  self.jwt.issue_access_token(claims).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?,
            refresh_token: self.jwt.issue_refresh_token(refresh).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?,
            expires_in,
            token_type: "Bearer".into(),
        })
    }
}
