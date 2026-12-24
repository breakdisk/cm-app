//! Linking a portal user to a carrier, which identity records as a partner
//! membership. Carrier owns the check that the carrier is in the tenant; identity
//! owns the checks on the user.

use std::time::Duration;

use logisticos_auth::internal;
use logisticos_errors::{AppError, AppResult};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct Membership {
    pub carrier_id:  Uuid,
    pub role:        String,
    pub status:      String,
    pub user_active: bool,
}

pub struct IdentityClient {
    base_url: String,
    secret:   String,
    http:     reqwest::Client,
}

impl IdentityClient {
    pub fn new(base_url: impl Into<String>, secret: impl Into<String>) -> Self {
        Self { base_url: base_url.into(), secret: secret.into(), http: reqwest::Client::new() }
    }

    /// Read only: `None` without a membership. Linking is not a check, because
    /// it creates a membership that had been removed.
    pub async fn membership(&self, tenant_id: Uuid, user_id: Uuid) -> AppResult<Option<Membership>> {
        let url = format!("{}/v1/internal/partner-memberships/{user_id}", self.base_url.trim_end_matches('/'));
        let resp = self.http
            .get(&url)
            .query(&[("tenant_id", tenant_id)])
            .header(internal::HEADER, &self.secret)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| unavailable(&e.to_string()))?;
        match resp.status().as_u16() {
            404 => Ok(None),
            200 => {
                #[derive(Deserialize)]
                struct Body { data: Membership }
                resp.json::<Body>().await.map(|b| Some(b.data)).map_err(|e| unavailable(&e.to_string()))
            }
            other => Err(unavailable(&format!("status {other}"))),
        }
    }

    /// Suspend a store member, take their store roles and end their sign-ins.
    /// Safe to repeat.
    pub async fn remove_member(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> AppResult<()> {
        let url = format!("{}/v1/internal/partner-memberships/{user_id}", self.base_url.trim_end_matches('/'));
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
            404 => Err(AppError::NotFound { resource: "StoreMember", id: user_id.to_string() }),
            other => Err(unavailable(&format!("status {other}"))),
        }
    }

    /// Idempotent. Returns the membership as identity stores it.
    pub async fn link_partner(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> AppResult<Value> {
        self.post_membership(tenant_id, user_id, carrier_id, "partner", false).await
    }

    /// [`Self::link_partner`] with the membership role given, and bringing back
    /// a removed member.
    pub async fn link(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid, role: &str) -> AppResult<Value> {
        self.post_membership(tenant_id, user_id, carrier_id, role, true).await
    }

    async fn post_membership(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        carrier_id: Uuid,
        role: &str,
        reactivate: bool,
    ) -> AppResult<Value> {
        let url = format!("{}/v1/internal/partner-memberships", self.base_url.trim_end_matches('/'));
        let mut membership = json!({
            "tenant_id": tenant_id, "user_id": user_id,
            "carrier_id": carrier_id, "role": role,
        });
        if reactivate {
            membership["reactivate"] = json!(true);
        }
        let resp = self.http
            .post(&url)
            .header(internal::HEADER, &self.secret)
            .timeout(Duration::from_secs(10))
            .json(&membership)
            .send()
            .await
            .map_err(|e| unavailable(&e.to_string()))?;

        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or_default();
        match status {
            200 => body.get("data").cloned().ok_or_else(|| unavailable("response had no membership")),
            404 => Err(AppError::NotFound { resource: "User", id: user_id.to_string() }),
            409 => Err(AppError::Conflict(reason(&body))),
            other => Err(unavailable(&format!("status {other}"))),
        }
    }
}

/// The cause goes to the log; the caller only learns that it can retry.
fn unavailable(cause: &str) -> AppError {
    tracing::warn!(cause, "identity could not link the partner user");
    AppError::ServiceUnavailable("the user could not be linked right now; try again".into())
}

fn reason(body: &Value) -> String {
    let message = body["error"]["message"].as_str().unwrap_or("the user cannot be linked to this carrier");
    message.strip_prefix("Conflict: ").unwrap_or(message).to_owned()
}
