//! What a session and a company's state let a request do.

use std::time::Duration;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use redis::AsyncCommands;
use serde_json::json;
use uuid::Uuid;

use crate::proxy::path::percent_decode;

/// Written by identity: company id to `restricted` or `closed`.
pub const BLOCKED_COMPANIES: &str = "platform:blocked_companies";

/// How long a request waits for each thing it asks Redis.
pub const REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// `POST` paths that take on something new. `:id` stands for one segment.
const NEW_WORK: &[&str] = &[
    "/v1/shipments",
    "/v1/shipments/bulk",
    "/v1/shipments/home",
    "/v1/shipments/home/waitlist",
    "/v1/shipments/home/waitlist/:id/claim",
    "/v1/box-orders",
    "/v1/marketplace/bookings",
    "/v1/marketplace/listings",
    "/v1/marketplace/admin/listings",
    "/v1/omnideliv/orders/checkout",
    "/v1/omnideliv/mesh/run",
    "/v1/omnideliv/vendors/apply",
    "/v1/invitations",
    "/v1/invitations/:id/renew",
    "/v1/users",
    "/v1/users/:id/invite-link",
    "/v1/drivers",
    "/v1/field-ops/couriers/register",
    "/v1/carriers",
    "/v1/store-partners",
];

pub fn platform_may_reach(path: &str) -> bool {
    path.strip_prefix("/v1/platform")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// What a company that is not approved yet may call. The path is compared as
/// received, so another spelling of a listed path is not on the list.
pub fn applicant_may_reach(method: &str, path: &str) -> bool {
    match path {
        "/v1/tenants/me" | "/v1/tenants/me/branding" => method == "GET",
        "/v1/tenants/me/finalize" => method == "POST",
        // Confirming an address is part of signing in.
        "/v1/auth/verify-email" | "/v1/auth/send-verification-email" => method == "POST",
        "/v1/users/me" => true,
        _ => path
            .strip_prefix("/v1/users/me/")
            .is_some_and(|rest| rest.split('/').all(|segment| !segment.is_empty())),
    }
}

/// Compared segment by segment, decoded and without empty ones, so another
/// spelling of a listed path counts as that path.
pub fn starts_new_work(method: &str, path: &str) -> bool {
    if method != "POST" {
        return false;
    }
    let segments: Vec<Vec<u8>> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(percent_decode)
        .collect();
    NEW_WORK.iter().any(|listed| {
        let listed = listed.split('/').skip(1);
        listed.clone().count() == segments.len()
            && listed.zip(&segments).all(|(want, got)| want == ":id" || want.as_bytes() == got)
    })
}

/// The refusal shape the services use.
pub fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"error": {"code": code, "message": message}}))).into_response()
}

/// The refusal for this request by the company's stored state, if any. A word
/// that is neither of the two blocks nothing.
pub async fn company_refusal(
    redis: &mut impl AsyncCommands,
    company: Uuid,
    method: &str,
    path: &str,
) -> redis::RedisResult<Option<Response>> {
    let word: Option<String> = redis.hget(BLOCKED_COMPANIES, company.to_string()).await?;
    Ok(match word.as_deref() {
        Some("closed") => Some(refusal(
            StatusCode::UNAUTHORIZED,
            "COMPANY_CLOSED",
            "This company's account is closed.",
        )),
        Some("restricted") if starts_new_work(method, path) => Some(refusal(
            StatusCode::FORBIDDEN,
            "COMPANY_RESTRICTED",
            "This company cannot take new orders right now. Work already accepted can be finished.",
        )),
        _ => None,
    })
}
