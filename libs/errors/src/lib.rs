use axum::{http::StatusCode, response::{IntoResponse, Response}, Json};
use serde_json::json;
use thiserror::Error;

/// Canonical application error type used across all services.
#[derive(Debug, Error)]
pub enum AppError {
    // ── Auth ────────────────────────────────────────────────
    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("Forbidden: insufficient permissions for {resource}")]
    Forbidden { resource: String },

    /// A partner or store token that carries no partner id. Distinct from
    /// `Forbidden` so a client can tell "you lack a permission" from "this
    /// session was minted before your partner membership existed, sign in again".
    #[error("Partner context required: this token is not bound to a partner")]
    PartnerContextRequired,

    /// The user's only partner membership is suspended. Identity refuses the
    /// token rather than issuing one without a `pid`, which would be a wider,
    /// tenant-wide token than the one the user had before the suspension.
    #[error("Partner membership inactive: this account's partner access is suspended")]
    PartnerMembershipInactive,

    // ── Validation ──────────────────────────────────────────
    #[error("Validation failed: {0}")]
    Validation(String),

    #[error("Not found: {resource} with id {id}")]
    NotFound { resource: &'static str, id: String },

    #[error("Conflict: {0}")]
    Conflict(String),

    // ── Business Rules ──────────────────────────────────────
    #[error("Business rule violation: {0}")]
    BusinessRule(String),

    #[error("Subscription tier {tier} does not allow {feature}")]
    SubscriptionLimitExceeded { tier: String, feature: String },

    #[error("SLA breach: {0}")]
    SlaBreach(String),

    // ── External ────────────────────────────────────────────
    #[error("External service error: {service} — {message}")]
    ExternalService { service: String, message: String },

    #[error("Payment processing failed: {0}")]
    PaymentFailed(String),

    // ── Infrastructure ──────────────────────────────────────
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Cache error: {0}")]
    Cache(String),

    #[error("Event publishing failed: {0}")]
    EventPublish(String),

    // ── Availability ────────────────────────────────────────
    #[error("Service unavailable: {0}")]
    ServiceUnavailable(String),

    // ── Generic ─────────────────────────────────────────────
    #[error("Internal server error")]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    /// Convenience constructor for use as a function pointer in `.map_err(AppError::internal)`.
    pub fn internal(e: anyhow::Error) -> Self {
        AppError::Internal(e)
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            AppError::Unauthorized(_)              => StatusCode::UNAUTHORIZED,
            AppError::Forbidden { .. }             => StatusCode::FORBIDDEN,
            AppError::PartnerContextRequired       => StatusCode::FORBIDDEN,
            AppError::PartnerMembershipInactive    => StatusCode::FORBIDDEN,
            AppError::Validation(_)                => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::NotFound { .. }              => StatusCode::NOT_FOUND,
            AppError::Conflict(_)                  => StatusCode::CONFLICT,
            AppError::BusinessRule(_)              => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::SubscriptionLimitExceeded {..} => StatusCode::PAYMENT_REQUIRED,
            AppError::SlaBreach(_)                 => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::PaymentFailed(_)             => StatusCode::PAYMENT_REQUIRED,
            AppError::ServiceUnavailable(_)        => StatusCode::SERVICE_UNAVAILABLE,
            _                                      => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            AppError::Unauthorized(_)              => "UNAUTHORIZED",
            AppError::Forbidden { .. }             => "FORBIDDEN",
            AppError::PartnerContextRequired       => "PARTNER_CONTEXT_REQUIRED",
            AppError::PartnerMembershipInactive    => "PARTNER_MEMBERSHIP_INACTIVE",
            AppError::Validation(_)                => "VALIDATION_ERROR",
            AppError::NotFound { .. }              => "NOT_FOUND",
            AppError::Conflict(_)                  => "CONFLICT",
            AppError::BusinessRule(_)              => "BUSINESS_RULE_VIOLATION",
            AppError::SubscriptionLimitExceeded {..} => "SUBSCRIPTION_LIMIT_EXCEEDED",
            AppError::SlaBreach(_)                 => "SLA_BREACH",
            AppError::PaymentFailed(_)             => "PAYMENT_FAILED",
            AppError::ExternalService { .. }       => "EXTERNAL_SERVICE_ERROR",
            AppError::Database(_)                  => "DATABASE_ERROR",
            AppError::Cache(_)                     => "CACHE_ERROR",
            AppError::EventPublish(_)              => "EVENT_PUBLISH_ERROR",
            AppError::ServiceUnavailable(_)        => "SERVICE_UNAVAILABLE",
            AppError::Internal(_)                  => "INTERNAL_SERVER_ERROR",
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        // Log server-side errors so they appear in container logs
        if status.is_server_error() {
            // Masked: a database or provider error quotes the row or number it refused.
            let error = logisticos_common::mask::mask_text(&format!("{self:?}"));
            tracing::error!(%error, code = self.error_code(), "returning 5xx response");
        }
        let body = json!({
            "error": {
                "code": self.error_code(),
                "message": self.to_string(),
            }
        });
        (status, Json(body)).into_response()
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partner_membership_inactive_is_a_403_with_its_own_code() {
        let e = AppError::PartnerMembershipInactive;
        assert_eq!(e.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(e.error_code(), "PARTNER_MEMBERSHIP_INACTIVE");
    }

    /// Database and provider errors quote the row or the number they refused.
    #[test]
    fn the_5xx_log_line_holds_no_phone_or_email() {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).finish();
        tracing::subscriber::with_default(subscriber, || {
            let e = anyhow::anyhow!("Key (email)=(ana@example.com) exists; To +639171234567 refused");
            let _ = AppError::Internal(e).into_response();
        });
        let line = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(line.contains("returning 5xx response") && line.contains("refused"), "{line}");
        assert!(!line.contains("ana@") && !line.contains("639171234567"), "{line}");
    }

    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
