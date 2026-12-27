//! `/v1/box-orders/points-owed`: what partners are owed for the points
//! customers used on their boxes, by month.

use axum::{
    extract::{Query, State},
    response::Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_errors::AppError;

use crate::api::http::box_orders::{caller_of, Doing};
use crate::api::http::AppState;
use crate::application::services::box_order_service::Caller;
use crate::domain::value_objects::box_order::local_day;
use crate::infrastructure::db::points_owed::{self, PartnerOwed};

#[derive(Debug, Deserialize)]
pub struct MonthQuery {
    pub month: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PointsOwed {
    pub month: String,
    pub partners: Vec<PartnerOwed>,
}

/// The partner the caller is held to; staff see them all, a customer none.
fn only_partner(claims: &AuthClaims) -> Result<Option<Uuid>, AppError> {
    match caller_of(claims, Doing::Acting)? {
        Caller::Customer => Err(AppError::Forbidden { resource: "points owed".into() }),
        Caller::Partner(pid) => Ok(Some(pid)),
        Caller::Staff => Ok(None),
    }
}

/// The month asked for, or the current one where the caller's currency is spent.
fn month_of(asked: Option<&str>, currency: &str, now: DateTime<Utc>) -> Result<String, AppError> {
    let Some(month) = asked else {
        let country = if currency == "AED" { "AE" } else { "PH" };
        return Ok(local_day(now, country).format("%Y-%m").to_string());
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let valid = month.split_once('-').is_some_and(|(y, m)| {
        y.len() == 4 && m.len() == 2 && digits(y) && digits(m) && ("01"..="12").contains(&m)
    });
    if valid {
        Ok(month.to_owned())
    } else {
        Err(AppError::Validation("month must be YYYY-MM".into()))
    }
}

pub async fn list(
    State(s): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<MonthQuery>,
) -> Result<Json<PointsOwed>, AppError> {
    let partner = only_partner(&claims)?;
    let month = month_of(q.month.as_deref(), claims.currency.as_deref().unwrap_or("PHP"), Utc::now())?;
    let partners = points_owed::list(&s.pool, claims.tenant_id, partner, &month).await?;
    Ok(Json(PointsOwed { month, partners }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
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

    #[test]
    fn staff_see_every_partner_and_a_partner_only_itself() {
        let pid = Uuid::new_v4();
        assert_eq!(only_partner(&claims("admin", None)).unwrap(), None);
        assert_eq!(only_partner(&claims("partner", Some(pid))).unwrap(), Some(pid));
        for role in ["customer", "driver", "merchant", "hub_scanner"] {
            let refused = only_partner(&claims(role, None)).expect_err(role);
            assert_eq!(refused.status_code(), 403, "{role}");
        }
    }

    #[test]
    fn a_month_is_year_and_month() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 21, 0, 0).unwrap();
        assert_eq!(month_of(Some("2026-11"), "AED", now).unwrap(), "2026-11");
        // With none asked, it is the month where the caller is.
        assert_eq!(month_of(None, "AED", now).unwrap(), "2027-01");
        assert_eq!(month_of(None, "PHP", now).unwrap(), "2027-01");
        assert_eq!(month_of(None, "AED", now - chrono::Duration::hours(2)).unwrap(), "2026-12");
        for bad in ["", "2026", "2026-13", "2026-00", "2026-1", "26-01", "2026-01-01", "2026/01", "+026-01", "abcd-ef"] {
            let refused = month_of(Some(bad), "AED", now).expect_err(bad);
            assert_eq!(refused.status_code(), 422, "{bad}");
        }
    }
}
