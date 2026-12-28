//! `/v1/shipments/checkout-steps` and `/checkout-summary`: how many checkouts
//! are opened and how many end in an order. No personal data.

use axum::{extract::State, http::StatusCode, response::Json};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_auth::partner::PartnerScope;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::AppState;
use crate::infrastructure::db::checkout_steps::{self, NewStep, Summary, SCREENS};

const STEPS: [&str; 5] = ["opened", "offer_shown", "offer_added", "offer_removed", "ordered"];
const OFFER_MAX: usize = 40;
const TOTAL_MAX_CENTS: i64 = 100_000_000;

#[derive(Debug, Deserialize)]
pub struct StepRequest {
    pub checkout_id: Uuid,
    pub screen: String,
    pub step: String,
    #[serde(default)]
    pub offer: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub total_cents: Option<i64>,
}

/// Only known words and short codes are stored, so nothing personal fits.
fn validate(req: &StepRequest) -> Result<(), AppError> {
    let refused = |what: &str| Err(AppError::Validation(format!("Unknown or invalid {what}")));
    if !SCREENS.contains(&req.screen.as_str()) {
        return refused("screen");
    }
    if !STEPS.contains(&req.step.as_str()) {
        return refused("step");
    }
    if req.offer.as_deref().is_some_and(|o| {
        o.len() > OFFER_MAX || !o.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    }) {
        return refused("offer");
    }
    if req.currency.as_deref().is_some_and(|c| c.len() != 3 || !c.bytes().all(|b| b.is_ascii_uppercase())) {
        return refused("currency");
    }
    if req.total_cents.is_some_and(|t| !(0..=TOTAL_MAX_CENTS).contains(&t)) {
        return refused("total_cents");
    }
    Ok(())
}

fn is_customer(claims: &AuthClaims) -> bool {
    claims.roles.iter().any(|r| r == "customer")
}

fn may_record(claims: &AuthClaims) -> Result<(), AppError> {
    if !is_customer(claims) {
        return Err(AppError::Forbidden { resource: "checkout steps".into() });
    }
    claims.require_permission(permissions::SHIPMENT_CREATE)
}

/// Company-wide counts: never for a customer's or a partner's token.
fn may_read_summary(claims: &AuthClaims) -> Result<(), AppError> {
    if is_customer(claims) || claims.partner_scope() != PartnerScope::NotPartner {
        return Err(AppError::Forbidden { resource: "checkout summary".into() });
    }
    claims.require_permission(permissions::CAMPAIGNS_CREATE)
}

pub async fn record(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<StepRequest>,
) -> Result<StatusCode, AppError> {
    may_record(&claims)?;
    validate(&req)?;
    let step = NewStep {
        checkout_id: req.checkout_id,
        screen: &req.screen,
        step: &req.step,
        offer: req.offer.as_deref().unwrap_or_default(),
        currency: req.currency.as_deref(),
        total_cents: req.total_cents,
    };
    checkout_steps::record(&s.pool, claims.tenant_id, &step).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn summary(State(s): State<AppState>, claims: AuthClaims) -> Result<Json<Summary>, AppError> {
    may_read_summary(&claims)?;
    Ok(Json(checkout_steps::summary(&s.pool, claims.tenant_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use logisticos_auth::claims::Claims;
    use logisticos_auth::rbac::default_permissions_for_role;

    fn claims(role: &str, pid: Option<Uuid>) -> AuthClaims {
        let permissions = default_permissions_for_role(role).iter().map(|p| (*p).to_string()).collect();
        AuthClaims(
            Claims::new(Uuid::new_v4(), Uuid::new_v4(), "t".into(), "starter".into(), "a@x.test".into(),
                vec![role.into()], permissions, 60)
            .with_partner(pid),
        )
    }

    fn step() -> StepRequest {
        StepRequest {
            checkout_id: Uuid::new_v4(),
            screen: "box_booking".into(),
            step: "offer_added".into(),
            offer: Some("extra_tape".into()),
            currency: Some("AED".into()),
            total_cents: Some(100_000_000),
        }
    }

    #[test]
    fn a_step_is_taken_only_from_the_known_words() {
        assert!(validate(&step()).is_ok());
        assert!(validate(&StepRequest { offer: None, currency: None, total_cents: None, ..step() }).is_ok());
        assert!(validate(&StepRequest { total_cents: Some(0), offer: Some("a".repeat(40)), ..step() }).is_ok());
        for bad in [
            StepRequest { screen: "home".into(), ..step() },
            StepRequest { step: "paid".into(), ..step() },
            StepRequest { offer: Some("a".repeat(41)), ..step() },
            StepRequest { offer: Some("Tape".into()), ..step() },
            StepRequest { offer: Some("tape 2".into()), ..step() },
            StepRequest { currency: Some("aed".into()), ..step() },
            StepRequest { currency: Some("AEDS".into()), ..step() },
            StepRequest { total_cents: Some(-1), ..step() },
            StepRequest { total_cents: Some(100_000_001), ..step() },
        ] {
            let refused = validate(&bad).expect_err(&format!("{bad:?}"));
            assert_eq!(refused.status_code(), 422, "{bad:?}");
        }
    }

    #[test]
    fn only_a_customer_records_steps() {
        assert!(may_record(&claims("customer", None)).is_ok());
        for role in ["admin", "merchant", "partner", "driver"] {
            assert!(may_record(&claims(role, None)).is_err(), "{role}");
        }
    }

    #[test]
    fn only_campaign_staff_read_the_summary() {
        for role in ["admin", "tenant_admin"] {
            assert!(may_read_summary(&claims(role, None)).is_ok(), "{role}");
        }
        for role in ["customer", "dispatcher", "merchant", "partner", "driver"] {
            assert!(may_read_summary(&claims(role, None)).is_err(), "{role}");
        }
        // Whatever it was granted, a partner's token reads nothing company-wide.
        assert!(may_read_summary(&claims("admin", Some(Uuid::new_v4()))).is_err());
        let mut customer = claims("admin", None);
        customer.0.roles.push("customer".into());
        assert!(may_read_summary(&customer).is_err());
    }
}
