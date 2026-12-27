//! HTTP client for promotions' mesh-internal pricing and redemption.
//!
//! No JWT: promotions mounts `/v1/internal/promotions/*` outside its auth layer,
//! the gateway refuses every `/internal/` path, and Istio mTLS asserts the
//! caller. The account is sent explicitly — it is the booking user from this
//! service's own validated token, never something the app supplied.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::value_objects::customer_price::{DiscountRequest, Discounter, Discounts};
use crate::domain::value_objects::quote_token::TokenDiscount;

/// A price is on screen while these run: give up early and go undiscounted.
const POINTS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Serialize)]
struct PointsRequest<'a> {
    tenant_id: Uuid,
    account_id: Uuid,
    gross_cents: i64,
    currency: &'a str,
    redeem: bool,
    member_discount: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    shipment_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct PointsAnswer {
    tier_off_cents: i64,
    points_off_cents: i64,
    points_spent: i64,
}

pub struct PromotionsClient {
    base_url: String,
    http: reqwest::Client,
}

#[derive(Serialize)]
struct PriceRequest<'a> {
    tenant_id: Uuid,
    account_id: Uuid,
    code: Option<&'a str>,
    currency: &'a str,
    carriage_cents: i64,
    accessorial_cents: i64,
    loyalty_enabled: bool,
}

/// One discount on the quote, as promotions priced it.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct DiscountLine {
    /// "code" | "corporate" | "tier" | "credit".
    pub kind: String,
    pub label: String,
    pub amount_cents: i64,
    /// The ceiling cut this line short.
    pub clipped: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Priced {
    pub lines: Vec<DiscountLine>,
    pub total_off_cents: i64,
    pub ceiling_binds: bool,
    /// Set when the code took something off; only then is it redeemed.
    pub code_applied: Option<String>,
    pub refusal: Option<String>,
    pub message: Option<String>,
    /// The code was valid, but the account's corporate rate took more.
    #[serde(default)]
    pub code_lost_to_corporate: bool,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Serialize)]
struct RedeemRequest<'a> {
    tenant_id: Uuid,
    account_id: Uuid,
    shipment_id: Uuid,
    currency: &'a str,
    code: Option<&'a str>,
    lines: &'a [TokenDiscount],
}

#[derive(Serialize)]
struct ReleaseRequest {
    shipment_id: Uuid,
}

/// Why a redemption did not go through.
#[derive(Debug, PartialEq, Eq)]
pub enum RedeemError {
    /// The ledger refused it: this month's code, or a once-per-account code,
    /// was already spent — usually by another booking since the quote.
    Refused(String),
    /// The account's credit no longer covers the credit line, spent by
    /// another booking since the quote.
    CreditChanged,
    /// Promotions could not be reached or failed.
    Unavailable(String),
}

impl PromotionsClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("promotions HTTP client");
        Self { base_url: base_url.into(), http }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.trim_end_matches('/'))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn price(
        &self,
        tenant_id: Uuid,
        account_id: Uuid,
        code: Option<&str>,
        currency: &str,
        carriage_cents: i64,
        accessorial_cents: i64,
        loyalty_enabled: bool,
    ) -> Result<Priced, String> {
        let resp = self
            .http
            .post(self.url("/v1/internal/promotions/price"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&PriceRequest { tenant_id, account_id, code, currency, carriage_cents, accessorial_cents, loyalty_enabled })
            .send()
            .await
            .map_err(|e| format!("promotions price request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("promotions price returned {}", resp.status()));
        }
        resp.json::<Envelope<Priced>>()
            .await
            .map(|e| e.data)
            .map_err(|e| format!("promotions price response unreadable: {e}"))
    }

    /// Spend every line of a booking together: the code, the credit, and the
    /// tier and corporate lines recorded against their budgets.
    pub async fn redeem(
        &self,
        tenant_id: Uuid,
        account_id: Uuid,
        shipment_id: Uuid,
        currency: &str,
        code: Option<&str>,
        lines: &[TokenDiscount],
    ) -> Result<(), RedeemError> {
        let resp = self
            .http
            .post(self.url("/v1/internal/promotions/redeem"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&RedeemRequest { tenant_id, account_id, shipment_id, currency, code, lines })
            .send()
            .await
            .map_err(|e| RedeemError::Unavailable(e.to_string()))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::CONFLICT && body.contains("CREDIT_CHANGED") {
            Err(RedeemError::CreditChanged)
        } else if status == reqwest::StatusCode::CONFLICT {
            Err(RedeemError::Refused(body))
        } else {
            Err(RedeemError::Unavailable(format!("{status}: {body}")))
        }
    }

    async fn points(&self, path: &str, req: DiscountRequest<'_>, shipment_id: Option<Uuid>) -> Result<Discounts, String> {
        let resp = self
            .http
            .post(self.url(path))
            .timeout(POINTS_TIMEOUT)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&PointsRequest {
                tenant_id: req.tenant_id,
                account_id: req.account_id,
                gross_cents: req.gross_cents,
                currency: req.currency,
                redeem: req.redeem_points,
                member_discount: req.member_discount,
                shipment_id,
            })
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("status {}", resp.status()));
        }
        let a = resp.json::<Envelope<PointsAnswer>>().await.map_err(|e| e.to_string())?.data;
        Ok(Discounts {
            // An older promotions ignores the flag and may still answer an amount.
            tier_off_cents: if req.member_discount { a.tier_off_cents } else { 0 },
            points_off_cents: a.points_off_cents,
            points_spent: a.points_spent,
        })
    }

    /// Best-effort: a booking that failed after spending its code and credit
    /// gives them back. A miss is left to the `shipment.cancelled` path or ops.
    pub async fn release(&self, shipment_id: Uuid) {
        let sent = self
            .http
            .post(self.url("/v1/internal/promotions/release"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&ReleaseRequest { shipment_id })
            .send()
            .await;
        match sent {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::error!(%shipment_id, status = %r.status(), "promotions release refused — code, credit and points stay spent"),
            Err(e) => tracing::error!(%shipment_id, err = %e, "promotions release unreachable — code, credit and points stay spent"),
        }
    }
}

#[async_trait::async_trait]
impl Discounter for PromotionsClient {
    async fn price(&self, req: DiscountRequest<'_>) -> Option<Discounts> {
        self.points("/v1/internal/promotions/points/price", req, None)
            .await
            .map_err(|e| tracing::warn!(err = %e, "points price failed — pricing without discount"))
            .ok()
    }

    async fn spend(&self, req: DiscountRequest<'_>, shipment_id: Uuid) -> Option<Discounts> {
        self.points("/v1/internal/promotions/points/spend", req, Some(shipment_id))
            .await
            .map_err(|e| tracing::warn!(%shipment_id, err = %e, "points spend failed — booking without discount"))
            .ok()
    }

    async fn release(&self, shipment_id: Uuid) {
        PromotionsClient::release(self, shipment_id).await;
    }
}
