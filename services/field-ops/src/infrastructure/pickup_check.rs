//! Asking the offering product which pickups it still expects.
//!
//! Only consulted when a job is reported delivered with a declared pickup that
//! was never reported collected.

use std::{sync::Arc, time::Duration};

use logisticos_auth::{claims::Claims, jwt::JwtService};
use serde::Deserialize;
use uuid::Uuid;

/// A trait so the dispatch service can be tested without a network.
#[async_trait::async_trait]
pub trait PickupCheck: Send + Sync {
    /// `false` when there is nobody to ask about this product's jobs.
    fn can_ask(&self, _product: &str) -> bool {
        true
    }

    /// What the product still expects of one job.
    async fn outstanding(
        &self,
        tenant_id: Uuid,
        product: &str,
        external_ref: Uuid,
    ) -> anyhow::Result<Outstanding>;
}

/// The product's answer about one job.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
pub struct Outstanding {
    pub pickup_refs: Vec<Uuid>,
    /// Pickups that will not be supplied. Empty from a product that does not say.
    #[serde(default)]
    pub refused_refs: Vec<Uuid>,
    /// Cash still due at the door. `None` from a product that does not say.
    #[serde(default)]
    pub cash_due_cents: Option<i64>,
}

/// What a service built without a check answers: an error, so a delivery that
/// needs the answer is deferred rather than assumed.
pub struct UnconfiguredPickupCheck;

#[async_trait::async_trait]
impl PickupCheck for UnconfiguredPickupCheck {
    async fn outstanding(&self, _: Uuid, _: &str, _: Uuid) -> anyhow::Result<Outstanding> {
        anyhow::bail!("no pickup check is configured")
    }
}

/// The only product that can be asked today.
const OMNIDELIV: &str = "omnideliv";

/// Stable identity for this service in a product's logs. Synthetic, so it can
/// never collide with a real user.
const FIELD_OPS_SERVICE_USER: Uuid = Uuid::from_u128(0xf1e1_d0f5_0000_4000_8000_0000_0000_0002);

/// Covers one internal call and clock skew.
const SERVICE_TOKEN_TTL_SECS: i64 = 60;

/// The whole authority of the token this service presents.
const READ_PICKUPS: &str = "omnideliv:read-pickups";

/// Short: a courier is waiting on the request this is made from.
const TIMEOUT: Duration = Duration::from_secs(3);

pub struct HttpPickupCheck {
    http:          reqwest::Client,
    omnideliv_url: String,
    jwt:           Arc<JwtService>,
}

impl HttpPickupCheck {
    pub fn new(omnideliv_url: String, jwt: Arc<JwtService>) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            omnideliv_url,
            jwt,
        })
    }

    /// Minted per call: the tenant varies and the token is short-lived.
    fn mint(&self, tenant_id: Uuid) -> anyhow::Result<String> {
        let claims = Claims::new(
            FIELD_OPS_SERVICE_USER,
            tenant_id,
            "service".to_string(),
            "internal".to_string(),
            "field-ops@service.internal".to_string(),
            Vec::new(),
            vec![READ_PICKUPS.to_string()],
            SERVICE_TOKEN_TTL_SECS,
        );
        self.jwt
            .issue_access_token(claims)
            .map_err(|e| anyhow::anyhow!("could not mint a service token: {e}"))
    }
}

#[async_trait::async_trait]
impl PickupCheck for HttpPickupCheck {
    fn can_ask(&self, product: &str) -> bool {
        product == OMNIDELIV
    }

    async fn outstanding(
        &self,
        tenant_id: Uuid,
        product: &str,
        external_ref: Uuid,
    ) -> anyhow::Result<Outstanding> {
        anyhow::ensure!(self.can_ask(product), "no pickup check for product {product}");
        let res = self
            .http
            .get(format!(
                "{}/v1/omnideliv/internal/orders/{external_ref}/outstanding-pickups",
                self.omnideliv_url
            ))
            .bearer_auth(self.mint(tenant_id)?)
            .send()
            .await?
            .error_for_status()?;
        Ok(res.json::<Outstanding>().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{extract::Path, http::{HeaderMap, StatusCode}, routing::get, Json, Router};

    fn jwt() -> Arc<JwtService> {
        Arc::new(JwtService::new("test-secret-at-least-32-chars-long!!", 3600, 86400))
    }

    /// A stand-in product that answers only a caller with the right token.
    async fn product(tenant: Uuid, job: Uuid, pickup: Uuid) -> String {
        let jwt = jwt();
        let app = Router::new().route(
            "/v1/omnideliv/internal/orders/:id/outstanding-pickups",
            get(move |Path(id): Path<Uuid>, headers: HeaderMap| async move {
                let claims = headers
                    .get("authorization")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|h| h.strip_prefix("Bearer "))
                    .and_then(|t| jwt.validate_access_token(t).ok())
                    .map(|d| d.claims)
                    .ok_or(StatusCode::UNAUTHORIZED)?;
                if claims.permissions != [READ_PICKUPS] || !claims.roles.is_empty()
                    || claims.exp - claims.iat != SERVICE_TOKEN_TTL_SECS
                {
                    return Err(StatusCode::FORBIDDEN);
                }
                if claims.tenant_id != tenant || id != job {
                    return Err(StatusCode::NOT_FOUND);
                }
                Ok(Json(serde_json::json!({ "pickup_refs": [pickup] })))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn it_asks_as_the_jobs_tenant_and_reads_the_refs() {
        let (tenant, job, pickup) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let check = HttpPickupCheck::new(product(tenant, job, pickup).await, jwt()).unwrap();

        let answer = check.outstanding(tenant, OMNIDELIV, job).await.unwrap();
        assert_eq!(answer.pickup_refs, vec![pickup]);
        // An older product sends no cash figure.
        assert_eq!(answer.cash_due_cents, None);
        assert!(answer.refused_refs.is_empty());
        // A refusal is an error, never "nothing outstanding".
        assert!(check.outstanding(Uuid::new_v4(), OMNIDELIV, job).await.is_err());
    }

    #[test]
    fn the_cash_due_is_read_when_the_product_sends_it() {
        let answer: Outstanding =
            serde_json::from_str(r#"{"pickup_refs":[],"cash_due_cents":14900}"#).unwrap();
        assert_eq!(answer.cash_due_cents, Some(14_900));
    }

    #[test]
    fn only_omnideliv_can_be_asked() {
        let check = HttpPickupCheck::new("http://unused".into(), jwt()).unwrap();
        assert!(check.can_ask(OMNIDELIV));
        assert!(!check.can_ask("logistics"));
    }
}
