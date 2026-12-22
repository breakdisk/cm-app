//! HTTP client for the mesh-internal shipment lookup on `services/order-intake`
//! (`GET /v1/internal/shipments/:id/billing`), used to check who owns a
//! shipment before it is booked.
//!
//! The response also carries the recipient's phone number, so only the owner
//! ids and tracking number are deserialised and the body is never logged.

use std::time::Duration;

use uuid::Uuid;

use crate::application::services::{ShipmentDirectory, ShipmentOwner};

pub struct OrderIntakeClient {
    base_url: String,
    http:     reqwest::Client,
}

impl OrderIntakeClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { base_url: base_url.into(), http }
    }
}

#[async_trait::async_trait]
impl ShipmentDirectory for OrderIntakeClient {
    async fn owner(&self, shipment_id: Uuid) -> anyhow::Result<Option<ShipmentOwner>> {
        let url = format!(
            "{}/v1/internal/shipments/{shipment_id}/billing",
            self.base_url.trim_end_matches('/'),
        );
        let resp = self
            .http
            .get(&url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .send()
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            anyhow::bail!("order-intake shipment lookup returned {status}");
        }
        Ok(Some(resp.json::<ShipmentOwner>().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::{HeaderMap, StatusCode}, routing::get, Router};

    /// Serves one canned answer on the billing route, refusing a request
    /// without the internal secret.
    async fn serving(status: StatusCode, body: String) -> OrderIntakeClient {
        let app = Router::new().route(
            "/v1/internal/shipments/:id/billing",
            get(move |headers: HeaderMap| async move {
                let secret = headers.get(logisticos_auth::internal::HEADER).and_then(|v| v.to_str().ok());
                if secret != Some(logisticos_auth::internal::secret().as_str()) {
                    return (StatusCode::UNAUTHORIZED, String::new());
                }
                (status, body)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        OrderIntakeClient::new(format!("http://{addr}/"))
    }

    #[tokio::test]
    async fn the_owner_is_read_and_the_rest_of_the_body_ignored() {
        let (t, m) = (Uuid::new_v4(), Uuid::new_v4());
        let body = serde_json::json!({
            "tenant_id": t, "merchant_id": m, "awb": "CM-REAL", "customer_phone": "+639000000000",
        });
        let c = serving(StatusCode::OK, body.to_string()).await;
        let owner = c.owner(Uuid::new_v4()).await.expect("answered");
        assert_eq!(owner, Some(ShipmentOwner { tenant_id: t, merchant_id: m, awb: "CM-REAL".into() }));
    }

    #[tokio::test]
    async fn not_found_is_none_and_anything_else_is_an_error() {
        let missing = serving(StatusCode::NOT_FOUND, String::new()).await;
        assert_eq!(missing.owner(Uuid::new_v4()).await.expect("404 is an answer"), None);

        for (status, body) in [
            (StatusCode::INTERNAL_SERVER_ERROR, "{}"),
            (StatusCode::UNAUTHORIZED, "{}"),
            (StatusCode::OK, r#"{"tenant_id":"00000000-0000-0000-0000-000000000001"}"#),
            (StatusCode::OK, "<html>"),
            // Owner ids but no tracking number.
            (StatusCode::OK, r#"{"tenant_id":"00000000-0000-0000-0000-000000000001","merchant_id":"00000000-0000-0000-0000-000000000002"}"#),
            (StatusCode::OK, r#"{"tenant_id":"00000000-0000-0000-0000-000000000001","merchant_id":"00000000-0000-0000-0000-000000000002","awb":null}"#),
        ] {
            let c = serving(status, body.to_string()).await;
            assert!(c.owner(Uuid::new_v4()).await.is_err(), "{status} {body}");
        }
    }
}
