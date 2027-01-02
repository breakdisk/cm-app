//! A partner's documents, which compliance keeps. Read only.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use logisticos_auth::internal;
use logisticos_errors::{AppError, AppResult};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize)]
pub struct PartnerDocument {
    pub id:               Uuid,
    pub code:             String,
    pub name:             String,
    pub status:           String,
    pub expiry_date:      Option<NaiveDate>,
    pub rejection_reason: Option<String>,
    pub submitted_at:     DateTime<Utc>,
}

#[async_trait]
pub trait PartnerDocuments: Send + Sync {
    /// Every document of one partner, replaced ones too.
    /// `ServiceUnavailable` when they cannot be read.
    async fn list(&self, tenant: Uuid, carrier: Uuid) -> AppResult<Vec<PartnerDocument>>;
}

pub struct ComplianceClient {
    base_url: String,
    secret:   String,
    http:     reqwest::Client,
}

impl ComplianceClient {
    pub fn new(base_url: impl Into<String>, secret: impl Into<String>) -> Self {
        Self { base_url: base_url.into(), secret: secret.into(), http: reqwest::Client::new() }
    }
}

#[async_trait]
impl PartnerDocuments for ComplianceClient {
    async fn list(&self, tenant: Uuid, carrier: Uuid) -> AppResult<Vec<PartnerDocument>> {
        #[derive(Deserialize)]
        struct Body { data: Vec<PartnerDocument> }

        let url = format!(
            "{}/v1/internal/compliance/partners/{carrier}/documents",
            self.base_url.trim_end_matches('/'),
        );
        let resp = self.http
            .get(&url)
            .query(&[("tenant_id", tenant)])
            .header(internal::HEADER, &self.secret)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        if !resp.status().is_success() {
            return Err(unavailable(&format!("status {}", resp.status().as_u16())));
        }
        resp.json::<Body>().await.map(|b| b.data).map_err(|e| unavailable(&e.to_string()))
    }
}

fn unavailable(cause: &str) -> AppError {
    tracing::warn!(cause, "compliance could not list a partner's documents");
    AppError::ServiceUnavailable("the documents cannot be read right now; try again".into())
}

#[cfg(test)]
mod tests {
    use axum::{extract::{Path, Query}, http::HeaderMap, routing::get, Json, Router};
    use serde_json::{json, Value};

    use super::*;

    /// Serves compliance's answer to a caller with the secret `s`.
    async fn compliance() -> String {
        #[derive(Deserialize)]
        struct Company { tenant_id: Uuid }

        let app = Router::new().route(
            "/v1/internal/compliance/partners/:carrier_id/documents",
            get(|Path(carrier): Path<Uuid>, Query(q): Query<Company>, headers: HeaderMap| async move {
                if headers.get(internal::HEADER).and_then(|v| v.to_str().ok()) != Some("s") {
                    return Err(axum::http::StatusCode::UNAUTHORIZED);
                }
                Ok(Json::<Value>(json!({ "data": [{
                    "id": carrier, "code": "C", "name": q.tenant_id.to_string(), "status": "submitted",
                    "expiry_date": "2030-01-31", "rejection_reason": null,
                    "submitted_at": "2027-01-01T00:00:00Z",
                }] })))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/", listener.local_addr().expect("address"));
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        url
    }

    #[tokio::test]
    async fn it_reads_the_list_with_the_internal_secret() {
        let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
        let docs = ComplianceClient::new(compliance().await, "s").list(tenant, carrier).await.expect("read");
        assert_eq!(docs.len(), 1);
        assert_eq!((docs[0].id, docs[0].name.as_str()), (carrier, tenant.to_string().as_str()));
        assert_eq!(docs[0].expiry_date, NaiveDate::from_ymd_opt(2030, 1, 31));
    }

    #[tokio::test]
    async fn a_refusal_and_a_missing_address_are_unavailable() {
        for client in [
            ComplianceClient::new(compliance().await, "wrong"),
            ComplianceClient::new("", "s"),
        ] {
            let got = client.list(Uuid::new_v4(), Uuid::new_v4()).await;
            assert!(matches!(got, Err(AppError::ServiceUnavailable(_))), "{got:?}");
        }
    }
}
