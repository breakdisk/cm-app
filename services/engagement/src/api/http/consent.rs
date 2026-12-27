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

/// What identity turns a phone into when a customer signs in with a code.
const PHONE_LOGIN: &str = "@customer.logisticos.app";

/// The one address the customer signed in with, as `(email, phone)`. A yes
/// counts for that address alone.
fn signed_in_with(claims: &AuthClaims) -> (Option<String>, Option<String>) {
    let (login, _) = own_contacts(claims);
    match login.as_deref().and_then(|l| l.strip_suffix(PHONE_LOGIN)) {
        Some(digits) => (None, normalise_address(digits)),
        None => (login, None),
    }
}

/// The last public address in `x-forwarded-for`: our own proxies append on the
/// right, and anything further left is the caller's word.
fn client_ip(headers: &HeaderMap) -> Option<String> {
    let internal = |ip: &IpAddr| match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    };
    headers
        .get("x-forwarded-for")?
        .to_str()
        .ok()?
        .rsplit(',')
        .map_while(|entry| entry.trim().parse::<IpAddr>().ok())
        .map(|ip| ip.to_canonical())
        .find(|ip| !internal(ip))
        .map(|ip| ip.to_string())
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
    let (email, phone) = signed_in_with(&claims);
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
    let (email, phone) = signed_in_with(&claims);
    let profile_phone = own_contacts(&claims).1;
    let addresses: Vec<String> = email.iter().chain(&phone).cloned().collect();
    // A no also covers the phone on the profile.
    let phone = phone.or_else(|| profile_phone.clone().filter(|_| !answer.granted));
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
        profile_phone,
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
        profile_phone: None,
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
    fn the_address_kept_is_the_one_our_proxies_saw() {
        assert_eq!(ip(" 203.0.113.7 , 10.0.0.1").as_deref(), Some("203.0.113.7"));
        assert_eq!(ip("198.51.100.9, 203.0.113.7, 10.0.0.1").as_deref(), Some("203.0.113.7"));
        assert_eq!(ip("198.51.100.9, unknown, 10.0.0.1"), None);
        assert_eq!(ip("2001:db8::1").as_deref(), Some("2001:db8::1"));
        assert_eq!(ip("unknown, 10.0.0.1"), None);
        assert_eq!(ip(&"1".repeat(46)), None);
        assert_eq!(client_ip(&HeaderMap::new()), None);
    }
}
