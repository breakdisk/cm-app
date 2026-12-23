use axum::{extract::State, http::StatusCode, Json};
use std::sync::Arc;
use crate::{
    api::http::AppState,
    application::commands::{
        LoginCommand, LogoutCommand, RefreshTokenCommand, ForgotPasswordCommand, ResetPasswordCommand,
        RegisterCommand, SendVerificationEmailCommand, VerifyEmailCommand,
        OtpSendCommand, OtpVerifyCommand, ExchangeFirebaseCommand,
    },
};
use logisticos_errors::AppError;

pub async fn login(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<LoginCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    let result = state.auth_service.login(cmd).await?;
    Ok(Json(serde_json::json!({ "data": result })))
}

pub async fn refresh(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<RefreshTokenCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    let result = state.auth_service.refresh(cmd).await?;
    Ok(Json(serde_json::json!({ "data": result })))
}

/// Public: whoever holds the refresh token may end its sign-in, and remove its
/// user's push token. Access tokens already issued stay valid until they expire
/// (1 hour).
pub async fn logout(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<LogoutCommand>,
) -> Result<StatusCode, AppError> {
    state.auth_service.logout(cmd, &state.push_token_repo).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn forgot_password(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<ForgotPasswordCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.forgot_password(cmd).await?;
    Ok(Json(serde_json::json!({ "data": { "message": "If that email exists, a reset link has been sent." } })))
}

pub async fn reset_password(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<ResetPasswordCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.reset_password(cmd).await?;
    Ok(Json(serde_json::json!({ "data": { "message": "Password reset successfully." } })))
}

pub async fn send_verification_email(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<SendVerificationEmailCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.send_verification_email(cmd).await?;
    Ok(Json(serde_json::json!({ "data": { "message": "Verification email sent if account exists." } })))
}

pub async fn verify_email(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<VerifyEmailCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.verify_email(cmd).await?;
    Ok(Json(serde_json::json!({ "data": { "message": "Email verified successfully." } })))
}

pub async fn register(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<RegisterCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.register(cmd).await?;
    Ok(Json(serde_json::json!({
        "data": { "message": "Registration successful. Please verify your email." }
    })))
}

// ─── OTP endpoints (driver app + customer app) ──────────────────────────────

pub async fn send_otp(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<OtpSendCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    state.auth_service.otp_send(cmd).await?;
    Ok(Json(serde_json::json!({ "data": { "message": "OTP sent." } })))
}

pub async fn verify_otp(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<OtpVerifyCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    let result = state.auth_service.otp_verify(cmd).await?;
    Ok(Json(serde_json::json!({ "data": result })))
}

// ─── Firebase token exchange (internal only) ────────────────────────────────
//
// Reached via `POST /v1/internal/auth/exchange-firebase`, guarded by
// `logisticos_auth::internal`. The landing app's server-side route handler
// verifies the Firebase ID token against Google's JWKS, then POSTs the
// claims here so identity mints a LogisticOS JWT.

pub async fn exchange_firebase(
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<ExchangeFirebaseCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    let result = state.auth_service.exchange_firebase(cmd).await?;
    Ok(Json(serde_json::json!({ "data": result })))
}
