//! Consent to marketing messages: the customer's own answer, and what staff may
//! see and stop. There is no route by which staff can write a yes.

use std::net::IpAddr;

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions::{CUSTOMERS_MANAGE, CUSTOMERS_VIEW};
use logisticos_errors::AppError;

use crate::{
    api::http::{
        inbox::{normalise_address, own_contacts},
        AppState,
    },
    infrastructure::db::consent::{Consent, ConsentDb, NewConsent, Source},
};

/// The version of the consent text a customer says yes to.
pub const CURRENT_WORDING: &str = "2026-12-27";

#[derive(Debug, Deserialize)]
pub struct MyAnswer {
    pub granted: bool,
    pub wording: Option<String>,
}

/// An address, as staff name it.
#[derive(Debug, Deserialize)]
pub struct Contact {
    pub phone: Option<String>,
    pub email: Option<String>,
}

fn refused() -> AppError {
    AppError::Forbidden { resource: "consent".into() }
}

fn require_customer(claims: &AuthClaims) -> Result<(), AppError> {
    if claims.has_role("customer") { Ok(()) } else { Err(refused()) }
}

fn require_staff(claims: &AuthClaims, permission: &'static str) -> Result<(), AppError> {
    if claims.has_role("customer") {
        return Err(refused());
    }
    claims.require_permission(permission)?;
    Ok(())
}

/// The first entry of `x-forwarded-for`, if it is an address.
fn client_ip(headers: &HeaderMap) -> Option<String> {
    let first = headers.get("x-forwarded-for")?.to_str().ok()?.split(',').next()?.trim();
    (first.len() <= 45 && first.parse::<IpAddr>().is_ok()).then(|| first.to_owned())
}

fn shape(found: Option<&Consent>) -> Value {
    json!({
        "granted": found.is_some_and(|c| c.granted),
        "at":      found.map(|c| c.at),
        "wording": found.and_then(|c| c.wording.as_deref()),
    })
}

fn shape_for_staff(found: Option<&Consent>) -> Value {
    let mut data = shape(found);
    data["source"] = json!(found.map(|c| c.source.as_str()));
    json!({ "data": data })
}

async fn latest(db: &ConsentDb, tenant: Uuid, addresses: &[String]) -> Result<Option<Consent>, AppError> {
    db.latest(tenant, addresses).await.map_err(AppError::Internal)
}

/// `GET /v1/engagement/consent/me`
pub async fn mine(State(state): State<AppState>, claims: AuthClaims) -> Result<Json<Value>, AppError> {
    require_customer(&claims)?;
    let (email, phone) = own_contacts(&claims);
    let addresses: Vec<String> = email.into_iter().chain(phone).collect();
    let found = latest(&ConsentDb::new(state.db.clone()), claims.tenant_id, &addresses).await?;
    Ok(Json(json!({ "data": shape(found.as_ref()) })))
}

/// `PUT /v1/engagement/consent/me`
pub async fn set_mine(
    State(state): State<AppState>,
    claims: AuthClaims,
    headers: HeaderMap,
    Json(answer): Json<MyAnswer>,
) -> Result<Json<Value>, AppError> {
    require_customer(&claims)?;
    let wording = answer.wording.filter(|w| w == CURRENT_WORDING);
    if answer.granted && wording.is_none() {
        return Err(AppError::Validation(format!("wording must be {CURRENT_WORDING}")));
    }
    let (email, phone) = own_contacts(&claims);
    let addresses: Vec<String> = email.iter().chain(&phone).cloned().collect();
    if addresses.is_empty() {
        return Err(AppError::Validation("Your account has no phone number or email".into()));
    }

    let db = ConsentDb::new(state.db.clone());
    db.record(NewConsent {
        tenant_id: claims.tenant_id,
        account_id: Some(claims.user_id),
        phone,
        email,
        granted: answer.granted,
        source: Source::App,
        wording,
        actor_id: Some(claims.user_id),
        ip_address: client_ip(&headers),
    })
    .await
    .map_err(AppError::Internal)?;

    let found = latest(&db, claims.tenant_id, &addresses).await?;
    Ok(Json(json!({ "data": shape(found.as_ref()) })))
}

/// `GET /v1/engagement/consent?phone=&email=`
pub async fn look_up(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(contact): Query<Contact>,
) -> Result<Json<Value>, AppError> {
    require_staff(&claims, CUSTOMERS_VIEW)?;
    let addresses: Vec<String> = contact
        .phone
        .iter()
        .chain(&contact.email)
        .filter_map(|a| normalise_address(a))
        .collect();
    if addresses.is_empty() {
        return Err(AppError::Validation("Give a phone number or an email".into()));
    }
    let found = latest(&ConsentDb::new(state.db.clone()), claims.tenant_id, &addresses).await?;
    Ok(Json(shape_for_staff(found.as_ref())))
}

/// `POST /v1/engagement/consent/stop`
pub async fn stop(
    State(state): State<AppState>,
    claims: AuthClaims,
    headers: HeaderMap,
    Json(contact): Json<Contact>,
) -> Result<Json<Value>, AppError> {
    require_staff(&claims, CUSTOMERS_MANAGE)?;
    // Without the country code the number would not match what WhatsApp and the
    // sign-in hold, and the stop would hold nothing back.
    let phone = match contact.phone.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => Some(
            normalise_address(p)
                .filter(|_| p.starts_with('+'))
                .ok_or_else(|| AppError::Validation("Use the full number with the country code".into()))?,
        ),
        None => None,
    };
    let email = match contact.email.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => Some(
            normalise_address(e)
                .filter(|e| e.contains('@'))
                .ok_or_else(|| AppError::Validation("That is not an email address".into()))?,
        ),
        None => None,
    };
    let addresses: Vec<String> = phone.iter().chain(&email).cloned().collect();
    if addresses.is_empty() {
        return Err(AppError::Validation("Give a phone number or an email".into()));
    }

    let db = ConsentDb::new(state.db.clone());
    db.record(NewConsent {
        tenant_id: claims.tenant_id,
        account_id: None,
        phone,
        email,
        granted: false,
        source: Source::Staff,
        wording: None,
        actor_id: Some(claims.user_id),
        ip_address: client_ip(&headers),
    })
    .await
    .map_err(AppError::Internal)?;

    let found = latest(&db, claims.tenant_id, &addresses).await?;
    Ok(Json(shape_for_staff(found.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(forwarded: &str) -> Option<String> {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", forwarded.parse().expect("header"));
        client_ip(&headers)
    }

    #[test]
    fn the_first_forwarded_entry_is_kept_only_if_it_is_an_address() {
        assert_eq!(ip(" 203.0.113.7 , 10.0.0.1").as_deref(), Some("203.0.113.7"));
        assert_eq!(ip("2001:db8::1").as_deref(), Some("2001:db8::1"));
        assert_eq!(ip("unknown, 10.0.0.1"), None);
        assert_eq!(ip(&"1".repeat(46)), None);
        assert_eq!(client_ip(&HeaderMap::new()), None);
    }
}
