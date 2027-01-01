//! `/v1/box-orders`: order packing, then send the boxes.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::{partner_access, PartnerAccess};
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::{refusal_response, tenant_code_of, AppState};
use crate::application::services::box_order_service::{
    Asker, BoxOrderView, Caller, CreateBoxOrder, ReadyRequest,
};
use crate::domain::value_objects::box_offer::{OfferFrom, PackingOffers};

/// What the caller is doing: creating a shipment or order needs more than
/// reading or acting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Doing {
    Creating,
    Acting,
}

/// Who may do this, and whose orders they see. A token that only drives or
/// scans gets nothing; a partner is held to its own `pid` whether or not scoping is
/// enforced elsewhere.
pub(super) fn caller_of(claims: &AuthClaims, doing: Doing) -> Result<Caller, AppError> {
    let has = |role: &str| claims.roles.iter().any(|r| r == role);
    let refused = || AppError::Forbidden { resource: "box orders".into() };
    if !claims.roles.is_empty() && claims.roles.iter().all(|r| matches!(r.as_str(), "driver" | "courier" | "hub_scanner")) {
        return Err(refused());
    }
    let need = |permission: &str| claims.has_permission(permission).then_some(()).ok_or_else(refused);
    if has("customer") {
        need(match doing {
            Doing::Creating => permissions::SHIPMENT_CREATE,
            Doing::Acting => permissions::SHIPMENT_READ,
        })?;
        return Ok(Caller::Customer);
    }
    match partner_access(claims)? {
        PartnerAccess::Scoped(pid) => {
            need(permissions::CARRIERS_MANAGE_OWN)?;
            Ok(Caller::Partner(pid))
        }
        PartnerAccess::Unscoped if has("partner") => Err(AppError::PartnerContextRequired),
        PartnerAccess::Unscoped => {
            need(permissions::SHIPMENT_UPDATE)?;
            if doing == Doing::Creating {
                need(permissions::SHIPMENT_CREATE)?;
            }
            Ok(Caller::Staff)
        }
    }
}

fn asker(claims: &AuthClaims, doing: Doing) -> Result<Asker, AppError> {
    Ok(Asker {
        caller: caller_of(claims, doing)?,
        tenant_id: claims.tenant_id,
        user_id: claims.user_id,
        currency: if claims.currency.as_deref() == Some("AED") { "AED" } else { "PHP" },
        tenant_code: tenant_code_of(&claims.tenant_slug),
        email: claims.email.trim().to_owned(),
        phone: claims.phone.clone(),
    })
}

#[derive(Debug, Deserialize)]
pub struct OffersRequest {
    pub address: OffersFrom,
}

#[derive(Debug, Deserialize)]
pub struct OffersFrom {
    pub country_code: String,
    #[serde(default)]
    pub city: Option<String>,
}

pub async fn packing_offers(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(req): Json<OffersRequest>,
) -> Result<Json<PackingOffers>, AppError> {
    let asker = asker(&claims, Doing::Acting)?;
    let from = OfferFrom { country_code: req.address.country_code, city: req.address.city };
    Ok(Json(s.box_orders().packing_offers(&asker, from).await?))
}

pub async fn create(
    State(s): State<AppState>,
    claims: AuthClaims,
    Json(body): Json<CreateBoxOrder>,
) -> Result<Response, AppError> {
    let asker = asker(&claims, Doing::Creating)?;
    // Theirs is the only partner a partner may name.
    if matches!(asker.caller, Caller::Partner(pid) if pid != body.carrier_id) {
        return Err(AppError::NotFound { resource: "Partner", id: body.carrier_id.to_string() });
    }
    match s.box_orders().create(&asker, body).await {
        Ok(order) => Ok((StatusCode::CREATED, Json(order)).into_response()),
        Err(e) => refusal_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub phone: Option<String>,
    pub state: Option<String>,
    /// Company staff only: one partner's orders.
    pub carrier_id: Option<Uuid>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

pub async fn list(
    State(s): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let asker = asker(&claims, Doing::Acting)?;
    let (data, total) = s
        .box_orders()
        .list(&asker, q.phone, q.state, q.carrier_id, q.limit.unwrap_or(20), q.offset.unwrap_or(0))
        .await?;
    Ok(Json(serde_json::json!({ "data": data, "total": total })))
}

pub async fn get_order(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<BoxOrderView>, AppError> {
    let asker = asker(&claims, Doing::Acting)?;
    Ok(Json(s.box_orders().view(&asker, id).await?))
}

pub async fn ready_price(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ReadyRequest>,
) -> Result<Response, AppError> {
    let asker = asker(&claims, Doing::Creating)?;
    match s.box_orders().ready_price(&asker, id, req).await {
        Ok(price) => Ok(Json(price).into_response()),
        Err(e) => refusal_response(e),
    }
}

pub async fn ready(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<ReadyRequest>,
) -> Result<Response, AppError> {
    let asker = asker(&claims, Doing::Creating)?;
    match s.box_orders().ready(&asker, id, req).await {
        Ok(result) => Ok(super::booked(result)),
        Err(e) => refusal_response(e),
    }
}

pub async fn cancel(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<BoxOrderView>, AppError> {
    let asker = asker(&claims, Doing::Acting)?;
    Ok(Json(s.box_orders().cancel(&asker, id).await?))
}

#[derive(Debug, Deserialize)]
pub struct PayCash {
    pub shipment_id: Uuid,
}

pub async fn pay_cash(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(req): Json<PayCash>,
) -> Result<Response, AppError> {
    let asker = asker(&claims, Doing::Creating)?;
    match s.box_orders().pay_cash(&asker, id, req.shipment_id).await {
        Ok(order) => Ok(Json(order).into_response()),
        Err(e) => refusal_response(e),
    }
}

pub async fn close(
    State(s): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<BoxOrderView>, AppError> {
    let asker = asker(&claims, Doing::Acting)?;
    Ok(Json(s.box_orders().close(&asker, id).await?))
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

    #[test]
    fn each_role_gets_what_it_may() {
        let pid = Uuid::new_v4();
        for doing in [Doing::Creating, Doing::Acting] {
            assert_eq!(caller_of(&claims("customer", None), doing).unwrap(), Caller::Customer);
            assert_eq!(caller_of(&claims("partner", Some(pid)), doing).unwrap(), Caller::Partner(pid));
            assert_eq!(caller_of(&claims("admin", None), doing).unwrap(), Caller::Staff);
            assert!(matches!(caller_of(&claims("partner", None), doing), Err(AppError::PartnerContextRequired)));
            for (role, pid) in [("driver", None), ("driver", Some(pid)), ("merchant", None), ("hub_scanner", None), ("hub_scanner", Some(pid)), ("readonly", None), ("store_manager", Some(pid))] {
                assert!(caller_of(&claims(role, pid), doing).is_err(), "{role}");
            }
        }
        // A dispatcher works on orders but does not book for a caller.
        assert_eq!(caller_of(&claims("dispatcher", None), Doing::Acting).unwrap(), Caller::Staff);
        assert!(caller_of(&claims("dispatcher", None), Doing::Creating).is_err());
    }
}
