//! HTTP client for driver-ops' internal job-holder route.

use async_trait::async_trait;
use uuid::Uuid;

use crate::domain::repositories::{JobHolderSource, JobLeg};

const LOOKUP_TIMEOUT_SECS: u64 = 5;

pub struct DriverOpsClient {
    base_url: String,
    http:     reqwest::Client,
}

impl DriverOpsClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            http:     reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(LOOKUP_TIMEOUT_SECS))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }
}

#[derive(serde::Deserialize)]
struct HolderResponse {
    data: Holder,
}

#[derive(serde::Deserialize)]
struct Holder {
    holds: bool,
}

#[async_trait]
impl JobHolderSource for DriverOpsClient {
    async fn holds(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        driver_id: Uuid,
        leg: JobLeg,
        task_id: Option<Uuid>,
    ) -> anyhow::Result<bool> {
        let url = format!(
            "{}/v1/internal/shipments/{}/holder",
            self.base_url.trim_end_matches('/'),
            shipment_id,
        );
        let mut query = vec![
            ("tenant_id", tenant_id.to_string()),
            ("driver_id", driver_id.to_string()),
            ("leg", leg.as_str().to_owned()),
        ];
        query.extend(task_id.map(|id| ("task_id", id.to_string())));

        // Every non-success, 404 included, is an outage: an older driver-ops has no such route.
        let resp = self.http
            .get(&url)
            .query(&query)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .send()
            .await?
            .error_for_status()?
            .json::<HolderResponse>()
            .await?;
        Ok(resp.data.holds)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{extract::{Path, RawQuery}, http::{HeaderMap, StatusCode}, routing::get, Router};

    use super::*;

    type Seen = Arc<Mutex<Option<(Uuid, String, Option<String>)>>>;

    /// A driver-ops that answers `status` and `body`, and remembers the request.
    async fn server(status: StatusCode, body: &'static str) -> (DriverOpsClient, Seen) {
        let seen = Seen::default();
        let record = Arc::clone(&seen);
        let app = Router::new().route(
            "/v1/internal/shipments/:id/holder",
            get(move |Path(id): Path<Uuid>, RawQuery(q): RawQuery, headers: HeaderMap| async move {
                let secret = headers
                    .get(logisticos_auth::internal::HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                *record.lock().expect("lock") = Some((id, q.unwrap_or_default(), secret));
                (status, [("content-type", "application/json")], body)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        (DriverOpsClient::new(url), seen)
    }

    async fn ask(client: &DriverOpsClient) -> anyhow::Result<bool> {
        client.holds(Uuid::nil(), Uuid::nil(), Uuid::nil(), JobLeg::Delivery, None).await
    }

    #[tokio::test]
    async fn the_request_carries_the_job_and_the_secret() {
        let (client, seen) = server(StatusCode::OK, r#"{"data":{"holds":true}}"#).await;
        let [tenant, shipment, driver, task] = [(); 4].map(|()| Uuid::new_v4());
        assert!(client.holds(tenant, shipment, driver, JobLeg::Pickup, Some(task)).await.expect("answer"));
        let (id, query, secret) = seen.lock().expect("lock").take().expect("called");
        assert_eq!(id, shipment);
        assert_eq!(query, format!("tenant_id={tenant}&driver_id={driver}&leg=pickup&task_id={task}"));
        assert_eq!(secret, Some(logisticos_auth::internal::secret()));
    }

    #[tokio::test]
    async fn no_is_false_and_no_task_id_is_sent_when_there_is_none() {
        let (client, seen) = server(StatusCode::OK, r#"{"data":{"holds":false}}"#).await;
        assert!(!ask(&client).await.expect("answer"));
        let (_, query, _) = seen.lock().expect("lock").take().expect("called");
        assert!(query.ends_with("leg=delivery"), "{query}");
    }

    #[tokio::test]
    async fn anything_but_an_answer_is_an_error() {
        for (status, body) in [
            (StatusCode::NOT_FOUND, r#"{"data":{"holds":true}}"#),
            (StatusCode::INTERNAL_SERVER_ERROR, r#"{"data":{"holds":true}}"#),
            (StatusCode::OK, r#"{"data":{}}"#),
        ] {
            let (client, _) = server(status, body).await;
            assert!(ask(&client).await.is_err(), "{status} {body}");
        }
    }
}
