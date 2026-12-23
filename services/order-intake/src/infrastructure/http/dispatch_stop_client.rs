//! Mesh-internal: asks dispatch to stop a parcel at a hub or a store. Dispatch
//! holds the custody state, so it decides.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct StopRequest<'a> {
    pub tenant_id: Uuid,
    pub actor_id: Uuid,
    pub reason_code: &'a str,
    pub note: Option<&'a str>,
    /// We have the shipment as `at_hub`.
    pub at_hub: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeldBy {
    Hub,
    Store,
}

impl HeldBy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Store => "store",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StopAnswer {
    Stopped(HeldBy),
    Refused { code: String, message: String },
    NotFound,
}

#[derive(Deserialize)]
struct Stopped {
    held_by: HeldBy,
}

#[derive(Deserialize)]
struct Refusal {
    error: RefusalBody,
}

#[derive(Deserialize)]
struct RefusalBody {
    code: String,
    message: String,
}

pub struct DispatchStopClient {
    base_url: Option<String>,
    http: reqwest::Client,
}

impl DispatchStopClient {
    #[must_use]
    pub fn new(base_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap_or_default();
        Self { base_url, http }
    }

    /// An error means there is no usable answer: nothing may be written for it.
    pub async fn stop(&self, shipment_id: Uuid, request: &StopRequest<'_>) -> anyhow::Result<StopAnswer> {
        let Some(base) = self.base_url.as_deref() else {
            anyhow::bail!("SERVICES__DISPATCH_URL is not set");
        };
        let url = format!("{}/v1/internal/shipments/{shipment_id}/stop", base.trim_end_matches('/'));
        let response = self
            .http
            .post(url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(request)
            .send()
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(StopAnswer::Stopped(response.json::<Stopped>().await?.held_by));
        }
        let refusal = response.json::<Refusal>().await.map(|r| r.error);
        match (status, refusal) {
            (reqwest::StatusCode::CONFLICT, Ok(r)) => Ok(StopAnswer::Refused { code: r.code, message: r.message }),
            // A dispatch without the route answers 404 too, with no such code.
            (reqwest::StatusCode::NOT_FOUND, Ok(r)) if r.code == "not_found" => Ok(StopAnswer::NotFound),
            _ => anyhow::bail!("dispatch stop returned {status}"),
        }
    }
}
