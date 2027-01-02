//! Requests that carry an API key instead of a sign-in.
//!
//! The key is exchanged at identity for a short access token in the name of
//! the person who made it. From there on the request is like any other: the
//! same company checks here and the same permission checks in the services,
//! which never see the key.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

const PREFIX: &str = "lsk_live_";

/// How long a revoked key can go on working.
const KEEP: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(3);

/// All a key can call, whatever its token would allow elsewhere. Many routes
/// ask only for a sign-in, so anything not listed is refused.
/// `logisticos_auth::rbac::API_KEY_SCOPES` names the matching permissions.
pub fn key_may_reach(method: &str, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/v1/shipments") else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let shipment = |id: &str| Uuid::parse_str(id).is_ok();
    match (method, segments.as_slice()) {
        ("GET" | "POST", [""]) => true,
        ("POST", ["", "bulk" | "price" | "quote"]) => true,
        ("GET", ["", id]) => shipment(id),
        ("GET", ["", id, "events" | "cancellation-preview"]) => shipment(id),
        ("POST", ["", id, "cancel"]) => shipment(id),
        _ => false,
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")
}

/// The key in `Authorization: Bearer` or, when there is no `Authorization`, in
/// `X-API-Key`.
pub fn key_in(headers: &HeaderMap) -> Option<&str> {
    let sent = if headers.contains_key("authorization") {
        bearer(headers)
    } else {
        headers.get("x-api-key").and_then(|v| v.to_str().ok())
    };
    sent.map(str::trim).filter(|k| k.starts_with(PREFIX))
}

/// A header that would hand the key on to a service.
pub fn carries_key(name: &HeaderName, value: &HeaderValue) -> bool {
    matches!(name.as_str(), "authorization" | "x-api-key")
        && value.as_bytes().windows(PREFIX.len()).any(|w| w == PREFIX.as_bytes())
}

/// What a key stands for, for a short while.
#[derive(Clone, Deserialize)]
pub struct KeySession {
    pub key_id: Uuid,
    pub access_token: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyError {
    /// Identity said no.
    Invalid,
    /// Identity could not be asked. The key is not accepted either.
    Unavailable,
}

pub struct ApiKeys {
    client: reqwest::Client,
    url: String,
    keep: Duration,
    known: Mutex<HashMap<String, (KeySession, Instant)>>,
}

impl ApiKeys {
    pub fn new(identity_url: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            url: format!("{}/v1/internal/auth/exchange-api-key", identity_url.trim_end_matches('/')),
            keep: KEEP,
            known: Mutex::default(),
        }
    }

    fn known(&self) -> MutexGuard<'_, HashMap<String, (KeySession, Instant)>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session of a key that was accepted less than [`KEEP`] ago.
    pub fn recent(&self, key: &str) -> Option<KeySession> {
        let now = Instant::now();
        self.known().get(key).filter(|(_, until)| now < *until).map(|(session, _)| session.clone())
    }

    /// Asks identity. Only accepted keys are remembered, so made-up ones
    /// cannot fill the memory.
    pub async fn exchange(&self, key: &str) -> Result<KeySession, KeyError> {
        let until = Instant::now() + self.keep;
        let failed = |error: reqwest::Error| {
            tracing::error!(%error, "could not ask identity about an API key");
            KeyError::Unavailable
        };
        let response = self
            .client
            .post(&self.url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .timeout(TIMEOUT)
            .json(&json!({ "key": key }))
            .send()
            .await
            .map_err(failed)?;

        if response.status().as_u16() == StatusCode::UNAUTHORIZED.as_u16() {
            // Also the answer to a wrong internal secret, which is our fault.
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            if body.pointer("/error/code").and_then(|c| c.as_str()) == Some("UNAUTHORIZED") {
                return Err(KeyError::Invalid);
            }
            tracing::error!("identity does not accept this gateway's internal secret");
            return Err(KeyError::Unavailable);
        }
        let session: KeySession =
            response.error_for_status().map_err(failed)?.json().await.map_err(failed)?;

        let now = Instant::now();
        let mut known = self.known();
        known.retain(|_, (_, until)| now < *until);
        known.insert(key.to_owned(), (session.clone(), until));
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn a_key_reaches_the_shipment_routes_and_nothing_else() {
        for (method, path) in [
            ("GET", "/v1/shipments".to_owned()),
            ("POST", "/v1/shipments".to_owned()),
            ("POST", "/v1/shipments/bulk".to_owned()),
            ("POST", "/v1/shipments/price".to_owned()),
            ("POST", "/v1/shipments/quote".to_owned()),
            ("GET", format!("/v1/shipments/{ID}")),
            ("GET", format!("/v1/shipments/{ID}/events")),
            ("GET", format!("/v1/shipments/{ID}/cancellation-preview")),
            ("POST", format!("/v1/shipments/{ID}/cancel")),
        ] {
            assert!(key_may_reach(method, &path), "{method} {path}");
        }
        for (method, path) in [
            ("DELETE", "/v1/shipments".to_owned()),
            ("POST", "/v1/shipments/home".to_owned()),
            ("GET", "/v1/shipments/checkout-summary".to_owned()),
            ("PUT", format!("/v1/shipments/{ID}/status")),
            ("POST", format!("/v1/shipments/{ID}/stop-and-return")),
            ("GET", format!("/v1/shipments/{ID}/")),
            ("GET", "/v1/shipments/".to_owned()),
            ("GET", "/v1/shipmentsx".to_owned()),
            ("GET", "/v1/api-keys".to_owned()),
            ("POST", "/v1/api-keys".to_owned()),
            ("GET", "/v1/users".to_owned()),
            ("GET", "/mcp".to_owned()),
            ("GET", "/v1/platform/companies".to_owned()),
        ] {
            assert!(!key_may_reach(method, &path), "{method} {path}");
        }
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(n, v)| (HeaderName::from_static(n), v.parse().unwrap())).collect()
    }

    #[test]
    fn a_key_is_found_in_either_header_and_a_sign_in_goes_first() {
        let key = "lsk_live_0123";
        assert_eq!(key_in(&headers(&[("authorization", "Bearer lsk_live_0123")])), Some(key));
        assert_eq!(key_in(&headers(&[("x-api-key", key)])), Some(key));
        assert_eq!(key_in(&headers(&[("authorization", "Bearer a.b.c"), ("x-api-key", key)])), None);
        assert_eq!(key_in(&headers(&[("x-api-key", "something-else")])), None);
        assert_eq!(key_in(&HeaderMap::new()), None);
    }
}
