//! Making a user a store's rider in driver-ops, which dispatch requires before
//! it will give that rider a batch.

use std::time::Duration;

use logisticos_auth::internal;
use logisticos_errors::{AppError, AppResult};
use serde_json::{json, Value};
use uuid::Uuid;

pub struct DriverOpsClient {
    base_url: String,
    secret:   String,
    http:     reqwest::Client,
}

impl DriverOpsClient {
    pub fn new(base_url: impl Into<String>, secret: impl Into<String>) -> Self {
        Self { base_url: base_url.into(), secret: secret.into(), http: reqwest::Client::new() }
    }

    /// Clear `drivers.carrier_id` if it is this store. Refused while the rider
    /// has open work. Safe to repeat.
    pub async fn clear_partner(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> AppResult<()> {
        let url = format!("{}/v1/internal/drivers/{user_id}/partner", self.base_url.trim_end_matches('/'));
        let resp = self.http
            .delete(&url)
            .query(&[("tenant_id", tenant_id), ("carrier_id", carrier_id)])
            .header(internal::HEADER, &self.secret)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        match resp.status().as_u16() {
            200..=299 => Ok(()),
            409 => Err(AppError::Conflict("driver_busy: this rider still has open deliveries".into())),
            other => Err(unavailable(&format!("status {other}"))),
        }
    }

    /// Set `drivers.carrier_id`. Safe to repeat.
    pub async fn set_partner(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> AppResult<()> {
        let url = format!("{}/v1/internal/drivers/{user_id}/partner", self.base_url.trim_end_matches('/'));
        let resp = self.http
            .post(&url)
            .header(internal::HEADER, &self.secret)
            .timeout(Duration::from_secs(10))
            .json(&json!({ "tenant_id": tenant_id, "carrier_id": carrier_id }))
            .send()
            .await
            .map_err(|e| unavailable(&e.to_string()))?;

        match resp.status().as_u16() {
            200..=299 => Ok(()),
            404 => Err(AppError::NotFound { resource: "Driver", id: user_id.to_string() }),
            409 => Err(AppError::Conflict(refusal(&resp.json().await.unwrap_or_default()))),
            other => Err(unavailable(&format!("status {other}"))),
        }
    }
}

/// driver-ops names why in its error body.
fn refusal(body: &Value) -> String {
    let text = body.to_string();
    if text.contains("other_partner") {
        "other_partner: this driver already rides for another carrier or MicroHub".into()
    } else if text.contains("driver_busy") {
        "driver_busy: this driver has an open assignment; try again when it is finished".into()
    } else {
        "this driver cannot be made the MicroHub's rider".into()
    }
}

fn unavailable(cause: &str) -> AppError {
    tracing::warn!(cause, "driver-ops could not set the rider's store");
    AppError::ServiceUnavailable("the rider could not be linked right now; try again".into())
}
