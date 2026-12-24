//! Offers a placed order to field-ops couriers.
//!
//! OmniDeliv is a product tier and field-ops is the platform tier that owns
//! couriers (ADR-0015), so this is a product calling a platform service —
//! the allowed direction. The `CourierDispatch` trait it implements belongs to
//! OmniDeliv, so the dependency points inward and field-ops knows nothing about
//! this caller.
//!
//! ## Why the token is minted per call rather than configured
//!
//! field-ops guards its operational routes with `require_auth`, which validates
//! a JWT and enforces `exp` (`libs/auth/src/jwt.rs`). A static `SERVICE_TOKEN`
//! in the environment therefore cannot work, for two independent reasons:
//!
//! 1. **It expires.** Any token that validates today stops validating when it
//!    ages out, and a deployment whose checkout silently starts 500ing an hour
//!    after a restart is the worst possible failure shape.
//! 2. **It carries one tenant.** field-ops reads `tenant_id` from the token and
//!    deliberately refuses to take it from the request body, because a
//!    caller-supplied tenant would be no isolation at all. A single fixed token
//!    would therefore offer *every* tenant's orders to *one* tenant's couriers.
//!
//! Signing HS256 costs microseconds, so minting one per request is cheaper than
//! any cache that would have to reason about expiry. The TTL is deliberately
//! tiny: the token exists for the duration of one internal HTTP call.

use std::sync::Arc;

use async_trait::async_trait;
use logisticos_auth::{claims::Claims, jwt::JwtService};
use serde::Deserialize;
use uuid::Uuid;

use crate::application::services::CourierDispatch;

/// Stable identity for the omnideliv service in field-ops' audit trail. Fixed
/// rather than random per call so the actor is greppable, and obviously
/// synthetic so it can never collide with a real `identity.users` row.
const OMNIDELIV_SERVICE_USER: Uuid = Uuid::from_u128(0xf1e1_d0f5_0000_4000_8000_0000_0000_0001);

/// Long enough to cover one internal call and any sane clock skew, short enough
/// that a leaked token is worthless before it can be replayed.
const SERVICE_TOKEN_TTL_SECS: i64 = 60;

pub struct FieldOpsDispatch {
    http:     reqwest::Client,
    base_url: String,
    /// Shared with field-ops via `AUTH__JWT_SECRET`. Holding the signer rather
    /// than a signed string is what lets the tenant vary per call.
    jwt: Arc<JwtService>,
    /// What share of a trip's pay a courier keeps when the delivery fails after
    /// they claimed it, in basis points (R5). The fee is computed here, at the
    /// one place every offer passes through, so no caller of `offer` has to know
    /// about it — and none can forget it.
    failed_attempt_fee_bps: i64,
}

/// R5's default: half the trip. A business number that still needs sign-off —
/// see `Config::failed_attempt_fee_bps`.
pub const DEFAULT_FAILED_ATTEMPT_FEE_BPS: i64 = 5_000;

/// `trip_cents * bps / 10_000`, rounded down, never negative.
///
/// Rounds down because the platform is the one paying it, and computes in
/// 128 bits so a large trip and a large rate cannot overflow into a wrong fee.
pub fn attempt_fee_cents(trip_cents: i64, bps: i64) -> i64 {
    let fee = (trip_cents.max(0) as i128 * bps.max(0) as i128) / 10_000;
    fee.min(i64::MAX as i128) as i64
}

impl FieldOpsDispatch {
    pub fn new(base_url: String, jwt: Arc<JwtService>) -> Self {
        Self {
            http: reqwest::Client::new(), base_url, jwt,
            failed_attempt_fee_bps: DEFAULT_FAILED_ATTEMPT_FEE_BPS,
        }
    }

    /// Sets the failed-attempt fee rate (`Config::failed_attempt_fee_bps`).
    #[must_use]
    pub fn with_failed_attempt_fee_bps(mut self, bps: i64) -> Self {
        self.failed_attempt_fee_bps = bps;
        self
    }

    /// The JSON body of an offer. Pulled out of `offer` so the one field R5 adds
    /// is testable without a network.
    #[allow(clippy::too_many_arguments)]
    fn offer_body(
        &self,
        order_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
        trip_cents: i64,
        tip_cents: i64,
        cod_amount_cents: i64,
        offer_card: Option<serde_json::Value>,
        pickup_refs: Vec<Uuid>,
    ) -> serde_json::Value {
        serde_json::json!({
            "product":      "omnideliv",
            "external_ref": order_id,
            "lat":          lat,
            "lng":          lng,
            "radius_km":    radius_km,
            "trip_cents":   trip_cents,
            "tip_cents":    tip_cents,
            "cod_amount_cents": cod_amount_cents,
            // What the courier is paid if they claim the job and it then fails
            // (R5). field-ops stores it on the assignment and credits it on a
            // `failed` resolution; it never decides the amount itself.
            "attempt_fee_cents": attempt_fee_cents(trip_cents, self.failed_attempt_fee_bps),
            // Forwarded untouched. field-ops stores it and hands it back to
            // the courier without reading it; serialising `None` as JSON
            // null is what its `#[serde(default)]` expects.
            "offer_card":   offer_card,
            // Vendor ids, opaque to field-ops.
            "pickup_refs":  pickup_refs,
        })
    }

    /// A single-purpose token scoped to one tenant.
    ///
    /// No roles, and exactly three permissions, one per field-ops route that
    /// asks for one. Offering and withdrawing jobs are reserved to product
    /// services. The assignment-position route admits either the courier the
    /// assignment is addressed to, or a service holding
    /// `field-ops:read-position`; OmniDeliv is the latter — it reads positions
    /// to render customer tracking and has no courier identity of its own.
    ///
    /// Granting more than the callee checks would be a standing invitation to
    /// widen the blast radius later, so this list stays pinned by a test that
    /// asserts the *exact* set rather than merely that it is non-empty.
    fn mint(&self, tenant_id: Uuid) -> anyhow::Result<String> {
        let claims = Claims::new(
            OMNIDELIV_SERVICE_USER,
            tenant_id,
            "service".to_string(),
            "internal".to_string(),
            "omnideliv@service.internal".to_string(),
            Vec::new(),
            vec![
                "field-ops:read-position".to_string(),
                // Withdrawing the open offers of a job every restaurant refused.
                "field-ops:withdraw-offers".to_string(),
                "field-ops:offer-jobs".to_string(),
            ],
            SERVICE_TOKEN_TTL_SECS,
        );
        self.jwt
            .issue_access_token(claims)
            .map_err(|e| anyhow::anyhow!("could not mint a field-ops service token: {e}"))
    }
}

/// Every withdraw here is of an order that has ended, so a courier who already
/// claimed it is released too (field-ops keeps one who has collected goods).
fn withdraw_body(order_id: Uuid) -> serde_json::Value {
    serde_json::json!({ "product": "omnideliv", "external_ref": order_id, "release_claimed": true })
}

#[derive(Debug, Deserialize)]
struct WithdrawResponse {
    withdrawn: u64,
}

#[derive(Debug, Deserialize)]
struct SupplyResponse {
    available: usize,
}

#[async_trait]
impl crate::application::services::CourierSupply for FieldOpsDispatch {
    async fn available_near(
        &self,
        tenant_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
    ) -> anyhow::Result<usize> {
        let token = self.mint(tenant_id)?;

        let res = self
            .http
            .get(format!("{}/v1/field-ops/couriers/supply", self.base_url))
            .bearer_auth(token)
            .query(&[("lat", lat), ("lng", lng), ("radius_km", radius_km)])
            .send()
            .await?;

        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            anyhow::bail!("field-ops supply lookup failed: {status} {body}");
        }

        Ok(res.json::<SupplyResponse>().await?.available)
    }
}

#[derive(Debug, Deserialize)]
struct OfferResponse {
    assignment_ids: Vec<Uuid>,
}

#[async_trait]
impl CourierDispatch for FieldOpsDispatch {
    async fn offer(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
        trip_cents: i64,
        tip_cents: i64,
        cod_amount_cents: i64,
        offer_card: Option<serde_json::Value>,
        pickup_refs: Vec<Uuid>,
    ) -> anyhow::Result<Vec<Uuid>> {
        // Tenant is not sent in the body: field-ops reads it from the token, and
        // a caller-supplied tenant would let one tenant offer work to another's
        // couriers. The order id travels as `external_ref` — field-ops stores it
        // opaquely and never interprets it, which is what keeps the platform
        // tier product-agnostic.
        let token = self.mint(tenant_id)?;

        let res = self
            .http
            .post(format!("{}/v1/field-ops/assignments/offer", self.base_url))
            .bearer_auth(token)
            .json(&self.offer_body(
                order_id, lat, lng, radius_km, trip_cents, tip_cents, cod_amount_cents, offer_card,
                pickup_refs,
            ))
            .send()
            .await?;

        // An auth or routing failure must not read as "no couriers available".
        // Both end in an empty list at the call site, but only one of them is a
        // reason to tell the customer to try again later — the other is an
        // outage that needs to page someone.
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            anyhow::bail!("field-ops offer failed: {status} {body}");
        }

        Ok(res.json::<OfferResponse>().await?.assignment_ids)
    }

    async fn withdraw(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
        let token = self.mint(tenant_id)?;
        let res = self
            .http
            .post(format!("{}/v1/field-ops/assignments/withdraw", self.base_url))
            .bearer_auth(token)
            .json(&withdraw_body(order_id))
            .send()
            .await?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            anyhow::bail!("field-ops withdraw failed: {status} {body}");
        }
        Ok(res.json::<WithdrawResponse>().await?.withdrawn)
    }
}

#[derive(Debug, Deserialize)]
struct PositionResponse {
    lat:                f64,
    lng:                f64,
    heading_deg:        Option<f32>,
    smoothed_speed_kph: Option<f64>,
    age_seconds:        i64,
}

#[async_trait]
impl crate::application::services::CourierTelemetry for FieldOpsDispatch {
    async fn position(
        &self,
        tenant_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<Option<crate::application::services::CourierFix>> {
        let token = self.mint(tenant_id)?;

        let res = self
            .http
            .get(format!(
                "{}/v1/field-ops/assignments/{assignment_id}/position",
                self.base_url
            ))
            .bearer_auth(token)
            .send()
            .await?;

        // 404 is the ordinary answer for a courier who has not reported yet.
        // It is not an error and must not be logged as one, or a normal early
        // minute of every order fills the log with noise that hides real faults.
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            anyhow::bail!("field-ops position lookup failed: {status} {body}");
        }

        let p = res.json::<PositionResponse>().await?;
        Ok(Some(crate::application::services::CourierFix {
            lat:                p.lat,
            lng:                p.lng,
            heading_deg:        p.heading_deg,
            smoothed_speed_kph: p.smoothed_speed_kph,
            age_seconds:        p.age_seconds,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_withdraw_also_releases_a_claim() {
        assert_eq!(withdraw_body(Uuid::nil())["release_claimed"], true);
    }

    fn dispatch() -> FieldOpsDispatch {
        FieldOpsDispatch::new(
            "http://field-ops:8090".into(),
            Arc::new(JwtService::new("test-secret-at-least-32-chars-long!!", 3600, 86400)),
        )
    }

    #[test]
    fn the_attempt_fee_is_a_share_of_the_trip_rounded_down() {
        assert_eq!(attempt_fee_cents(5_800, 5_000), 2_900, "R5's default is half the trip");
        assert_eq!(attempt_fee_cents(5_801, 5_000), 2_900, "rounds down, never up");
        assert_eq!(attempt_fee_cents(5_800, 0), 0, "a zero rate pays nothing");
        assert_eq!(attempt_fee_cents(5_800, 10_000), 5_800, "100% is the whole trip");
        assert_eq!(attempt_fee_cents(0, 5_000), 0);
        assert_eq!(attempt_fee_cents(-100, 5_000), 0, "never negative");
        assert_eq!(attempt_fee_cents(i64::MAX, 10_000), i64::MAX, "no overflow");
    }

    /// field-ops reads `attempt_fee_cents` off the offer. It must be there, it
    /// must be the configured share of this offer's trip, and the existing fields
    /// must be untouched.
    #[test]
    fn an_offer_carries_the_attempt_fee_computed_from_its_own_trip_pay() {
        let order = Uuid::new_v4();
        let body = dispatch().offer_body(order, 14.5, 121.0, 5.0, 5_800, 1_000, 7_900, None, vec![]);

        assert_eq!(body["attempt_fee_cents"], 2_900);
        assert_eq!(body["trip_cents"], 5_800);
        assert_eq!(body["external_ref"], serde_json::json!(order));
        assert_eq!(body["product"], "omnideliv");
        assert!(body["offer_card"].is_null());

        let tight = dispatch().with_failed_attempt_fee_bps(2_500)
            .offer_body(order, 14.5, 121.0, 5.0, 5_800, 0, 0, None, vec![]);
        assert_eq!(tight["attempt_fee_cents"], 1_450);
    }

    #[test]
    fn an_offer_names_the_pickups_still_to_collect() {
        let refs = vec![Uuid::new_v4(), Uuid::new_v4()];
        let body = dispatch().offer_body(
            Uuid::new_v4(), 14.5, 121.0, 5.0, 5_800, 0, 0, None, refs.clone());

        assert_eq!(body["pickup_refs"], serde_json::json!(refs));
    }

    /// The property that a static token cannot have: the tenant in the token
    /// follows the caller. Without this, every tenant's orders would be offered
    /// to whichever tenant the configured token happened to name.
    #[test]
    fn the_minted_token_carries_the_callers_tenant() {
        let d = dispatch();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();

        let ca = d.jwt.validate_access_token(&d.mint(a).unwrap()).unwrap().claims;
        let cb = d.jwt.validate_access_token(&d.mint(b).unwrap()).unwrap().claims;

        assert_eq!(ca.tenant_id, a);
        assert_eq!(cb.tenant_id, b);
        assert_ne!(ca.tenant_id, cb.tenant_id);
    }

    /// field-ops validates `exp`, so the token must be short-lived by
    /// construction rather than by whoever pasted it into an env file.
    #[test]
    fn the_minted_token_expires_within_the_ttl() {
        let d = dispatch();
        let c = d.jwt.validate_access_token(&d.mint(Uuid::new_v4()).unwrap()).unwrap().claims;

        let life = c.exp - c.iat;
        assert_eq!(life, SERVICE_TOKEN_TTL_SECS);
        assert!(life <= 300, "a service token good for {life}s is a replay window");
    }

    /// It must validate against the same secret field-ops holds — that shared
    /// secret is the whole trust relationship.
    #[test]
    fn a_token_signed_with_a_different_secret_is_rejected() {
        let d = dispatch();
        let token = d.mint(Uuid::new_v4()).unwrap();

        let other = JwtService::new("a-completely-different-secret-value!!", 3600, 86400);
        assert!(other.validate_access_token(&token).is_err());
    }

    /// The token's authority is exactly what the callees check: one permission
    /// each for the offer, position and withdraw routes.
    ///
    /// Asserted as an **exact set**, never merely non-empty — "not empty" would
    /// stop guarding anything the moment a second permission is added for an
    /// unrelated reason. A future reviewer widening this has to change a test.
    #[test]
    fn the_service_token_grants_no_roles_and_exactly_three_permissions() {
        let d = dispatch();
        let c = d.jwt.validate_access_token(&d.mint(Uuid::new_v4()).unwrap()).unwrap().claims;

        assert!(c.roles.is_empty());
        assert_eq!(
            c.permissions,
            vec![
                "field-ops:read-position".to_string(),
                "field-ops:withdraw-offers".to_string(),
                "field-ops:offer-jobs".to_string(),
            ],
        );
        assert_eq!(c.user_id, OMNIDELIV_SERVICE_USER);
    }
}
