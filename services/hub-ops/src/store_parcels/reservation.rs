//! Dispatch's partner-job reservation and release calls.

use std::time::Duration;

use logisticos_auth::internal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::StoreError;

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Serialize)]
pub struct ReserveRequest<'a> {
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub awb: &'a str,
    pub carrier_id: Uuid,
    pub hub_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct Reserved {
    pub job_id: Uuid,
    pub status: String,
}

#[derive(Deserialize)]
struct Refusal {
    error: RefusalCode,
}

#[derive(Deserialize)]
struct RefusalCode {
    code: String,
}

pub struct ReservationClient {
    http: reqwest::Client,
    url: String,
    secret: String,
}

impl ReservationClient {
    pub fn new(dispatch_url: String, secret: String) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            url: format!("{}/v1/internal/partner-jobs", dispatch_url.trim_end_matches('/')),
            secret,
        })
    }

    /// A 409 passes dispatch's code through. Anything else that is not a
    /// reservation means "hold this parcel".
    pub(super) async fn reserve(&self, req: &ReserveRequest<'_>) -> Result<Reserved, StoreError> {
        let hold = |why: String| {
            tracing::warn!(shipment_id = %req.shipment_id, why, "partner job reservation unavailable");
            StoreError::HoldParcel
        };
        let res = self
            .http
            .post(format!("{}/reserve", self.url))
            .header(internal::HEADER, &self.secret)
            .json(req)
            .send()
            .await
            .map_err(|e| hold(e.to_string()))?;
        match res.status() {
            s if s.is_success() => res.json().await.map_err(|e| hold(e.to_string())),
            reqwest::StatusCode::CONFLICT => {
                let body: Refusal = res.json().await.map_err(|e| hold(e.to_string()))?;
                Err(StoreError::Refused(body.error.code))
            }
            s => Err(hold(format!("dispatch answered {s}"))),
        }
    }

    /// Give back a job that got no parcel. An error means it may still be held.
    pub(super) async fn release(&self, tenant_id: Uuid, job_id: Uuid) -> anyhow::Result<()> {
        let res = self
            .http
            .post(format!("{}/{job_id}/release", self.url))
            .header(internal::HEADER, &self.secret)
            .json(&serde_json::json!({ "tenant_id": tenant_id }))
            .send()
            .await?;
        anyhow::ensure!(res.status().is_success(), "dispatch answered {}", res.status());
        Ok(())
    }
}
