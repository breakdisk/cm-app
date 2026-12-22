//! HTTP client for `services/dispatch`' mesh-internal marketplace routes
//! (`/v1/internal/marketplace/{holds,holds/release,holds/can-end,assignments/validate,assignments}`).
//!
//! These routes always enforce the internal secret, so every request carries it.
//! A 409/422 whose body has `error.code` is a business refusal
//! (`DispatchCallError::Refused`); anything else -- 401, 5xx, timeout, or a
//! 409/422 with no code -- is `Unavailable`, which callers treat as retryable.

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::application::services::{AssignedDispatch, DispatchCallError, MarketplaceDispatch};

pub struct DispatchClient {
    base_url: String,
    http:     reqwest::Client,
}

impl DispatchClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { base_url: base_url.into(), http }
    }

    async fn post(&self, path: &str, body: serde_json::Value) -> Result<serde_json::Value, DispatchCallError> {
        let url = format!("{}/v1/internal/marketplace/{path}", self.base_url.trim_end_matches('/'));
        let resp = self.http
            .post(&url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&body)
            .send()
            .await
            .map_err(|e| DispatchCallError::Unavailable(e.into()))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            return serde_json::from_str(&text).map_err(|e| DispatchCallError::Unavailable(e.into()));
        }
        if status == reqwest::StatusCode::CONFLICT || status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            if let Some(code) = parse_error_code(&text) {
                return Err(DispatchCallError::Refused(code));
            }
        }
        Err(DispatchCallError::Unavailable(anyhow::anyhow!("dispatch {path} returned {status}: {text}")))
    }
}

fn parse_error_code(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Env { error: ErrBody }
    #[derive(Deserialize)]
    struct ErrBody { code: Option<String> }
    serde_json::from_str::<Env>(body).ok().and_then(|e| e.error.code).filter(|c| !c.is_empty())
}

#[async_trait::async_trait]
impl MarketplaceDispatch for DispatchClient {
    async fn place_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError> {
        self.post("holds", json!({"tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id}))
            .await.map(|_| ())
    }

    async fn release_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError> {
        self.post("holds/release", json!({"tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id}))
            .await.map(|_| ())
    }

    async fn release_ended_booking(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError> {
        self.post("holds/release", json!({
            "tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id,
            "include_dispatched": true,
        })).await.map(|_| ())
    }

    async fn can_end_booking(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError> {
        self.post("holds/can-end", json!({"tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id}))
            .await.map(|_| ())
    }

    async fn validate_driver(
        &self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid,
    ) -> Result<(), DispatchCallError> {
        self.post("assignments/validate", json!({
            "tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id,
            "carrier_id": carrier_id, "driver_id": driver_id,
        })).await.map(|_| ())
    }

    async fn assign_driver(
        &self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid,
    ) -> Result<AssignedDispatch, DispatchCallError> {
        #[derive(Deserialize)]
        struct Data { assignment_id: Uuid, driver_id: Uuid }
        #[derive(Deserialize)]
        struct Env { data: Data }
        let v = self.post("assignments", json!({
            "tenant_id": tenant_id, "shipment_id": shipment_id, "booking_id": booking_id,
            "carrier_id": carrier_id, "driver_id": driver_id,
        })).await?;
        serde_json::from_value::<Env>(v)
            .map(|e| AssignedDispatch { assignment_id: e.data.assignment_id, driver_id: e.data.driver_id })
            .map_err(|e| DispatchCallError::Unavailable(e.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_error_code, DispatchClient};
    use crate::application::services::{DispatchCallError, MarketplaceDispatch};

    /// An older dispatch has no can-end route: that must never read as "yes".
    #[tokio::test]
    async fn a_dispatch_without_the_can_end_route_is_unavailable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, axum::Router::new()).await });
        let client = DispatchClient::new(format!("http://{addr}"));
        let id = uuid::Uuid::new_v4();
        let r = client.can_end_booking(id, id, id).await;
        assert!(matches!(r, Err(DispatchCallError::Unavailable(_))), "{r:?}");
    }

    #[test]
    fn error_code_is_read_from_the_app_error_envelope() {
        assert_eq!(
            parse_error_code(r#"{"error":{"code":"ALREADY_BOOKED","message":"x"}}"#).as_deref(),
            Some("ALREADY_BOOKED")
        );
        assert_eq!(parse_error_code("not json"), None);
        assert_eq!(parse_error_code(r#"{"error":{"message":"x"}}"#), None);
    }

    #[test]
    fn assign_body_carries_the_driver_actually_assigned() {
        #[derive(serde::Deserialize)]
        struct Data { assignment_id: uuid::Uuid, driver_id: uuid::Uuid }
        #[derive(serde::Deserialize)]
        struct Env { data: Data }
        let a = uuid::Uuid::new_v4();
        let d = uuid::Uuid::new_v4();
        let body = format!(r#"{{"data":{{"assignment_id":"{a}","driver_id":"{d}"}}}}"#);
        let e: Env = serde_json::from_str(&body).unwrap();
        assert_eq!((e.data.assignment_id, e.data.driver_id), (a, d));
    }
}
