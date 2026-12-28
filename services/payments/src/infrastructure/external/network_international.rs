//! Network International (N-Genius) hosted-checkout adapter.
//!
//! LogisticOS never collects card data — the customer is redirected to NI's
//! own payment page, which keeps `services/payments` at PCI SAQ-A.
//!
//! Every order and payment call carries a short-lived Bearer token obtained
//! with the API key. References are the only thing taken from a response to
//! build a later request, and only when they are plain tokens.
//!
//! Confirmations are not body-signed: NI attaches the secret header configured
//! in its portal, and optionally encrypts the body (AES-256-CBC, base64, IV
//! prepended). See `parse_webhook_body` for how an event is read.

use std::time::{Duration, Instant};

use aes::Aes256;
use async_trait::async_trait;
use base64::Engine as _;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Method, Response, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

use crate::config::NetworkInternationalConfig;
use crate::domain::repositories::payment_gateway::{
    CreateSessionRequest, GatewayError, GatewaySession, OrderOutcome, PaymentAction, PaymentGateway,
    WebhookEvent,
};

const IDENTITY_MEDIA: &str = "application/vnd.ni-identity.v1+json";
const PAYMENT_MEDIA: &str = "application/vnd.ni-payment.v2+json";
/// A token this close to its end is replaced rather than used.
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

struct Token {
    value: String,
    renew_at: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

pub struct NetworkInternationalGateway {
    cfg: NetworkInternationalConfig,
    http: reqwest::Client,
    token: Mutex<Option<Token>>,
}

impl NetworkInternationalGateway {
    pub fn new(cfg: NetworkInternationalConfig) -> Self {
        // No redirects: a payment request is never re-sent somewhere else.
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("NI HTTP client");
        Self { cfg, http, token: Mutex::new(None) }
    }

    fn base_url(&self) -> &str {
        self.cfg.base_url.trim_end_matches('/')
    }

    fn orders_url(&self) -> String {
        format!("{}/transactions/outlets/{}/orders", self.base_url(), self.cfg.outlet_ref)
    }

    fn payment_url(&self, order_ref: &str, payment_ref: &str) -> Result<String, GatewayError> {
        Ok(format!(
            "{}/{}/payments/{}",
            self.orders_url(),
            path_ref(order_ref, "urn:order:")?,
            path_ref(payment_ref, "urn:payment:")?,
        ))
    }

    /// The cached token, or a new one. The lock is held while fetching, so
    /// callers arriving together share one sign-in.
    async fn access_token(&self) -> anyhow::Result<String> {
        let mut cached = self.token.lock().await;
        if let Some(t) = cached.as_ref().filter(|t| Instant::now() < t.renew_at) {
            return Ok(t.value.clone());
        }
        let token = self.sign_in().await?;
        let renew_at = Instant::now() + Duration::from_secs(token.expires_in).saturating_sub(TOKEN_MARGIN);
        let value = token.access_token.clone();
        *cached = Some(Token { value: token.access_token, renew_at });
        Ok(value)
    }

    /// Errors carry the status only: nothing from the request or the reply.
    async fn sign_in(&self) -> anyhow::Result<TokenResponse> {
        let failed = |why: String| GatewayError::Rejected(format!("NI sign-in failed: {why}"));
        let mut key = HeaderValue::from_str(&format!("Basic {}", self.cfg.api_key.trim()))
            .map_err(|_| failed("the API key is not a valid header value".into()))?;
        key.set_sensitive(true);
        let resp = self
            .http
            .post(format!("{}/identity/auth/access-token", self.base_url()))
            .header(AUTHORIZATION, key)
            .header(CONTENT_TYPE, IDENTITY_MEDIA)
            .header(CONTENT_LENGTH, 0)
            .send()
            .await
            .map_err(|e| failed(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(failed(format!("status {}", resp.status())).into());
        }
        resp.json::<TokenResponse>()
            .await
            .map_err(|_| failed("unreadable reply".into()).into())
    }

    /// Sends one order or payment call. A 401 means NI did not act, so it signs
    /// in again and repeats once; nothing else is ever repeated.
    ///
    /// A sign-in failure is `Rejected` (nothing was sent), a transport failure
    /// `Ambiguous`.
    async fn send(&self, method: Method, url: &str, body: Option<&Value>) -> anyhow::Result<Response> {
        let body = body.map(serde_json::to_vec).transpose()?;
        let mut retried = false;
        loop {
            let token = self.access_token().await?;
            let mut request = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&token)
                .header(ACCEPT, PAYMENT_MEDIA)
                .header(CONTENT_TYPE, PAYMENT_MEDIA);
            match &body {
                Some(bytes) => request = request.body(bytes.clone()),
                None if method != Method::GET => request = request.header(CONTENT_LENGTH, 0),
                None => {}
            }
            let resp = request
                .send()
                .await
                .map_err(|e| GatewayError::Ambiguous(format!("NI transport error: {e}")))?;
            if resp.status() != StatusCode::UNAUTHORIZED || retried {
                return Ok(resp);
            }
            retried = true;
            let mut cached = self.token.lock().await;
            // Another caller may already have replaced it.
            if cached.as_ref().is_some_and(|t| t.value == token) {
                *cached = None;
            }
        }
    }

    /// The reply body of a failed call, with our credentials removed in case
    /// NI quotes them back.
    async fn error_body(&self, resp: Response) -> String {
        let mut text = resp.text().await.unwrap_or_default();
        let key = self.cfg.api_key.trim();
        if !key.is_empty() {
            text = text.replace(key, "[redacted]");
        }
        if let Some(t) = self.token.lock().await.as_ref() {
            text = text.replace(&t.value, "[redacted]");
        }
        text
    }

    /// Turns a non-2xx reply to `op` into a classified error.
    async fn succeeded(&self, op: &str, resp: Response) -> anyhow::Result<Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = self.error_body(resp).await;
        Err(classify_failure(op, status.as_u16(), &format!("status {status}"), &body).into())
    }

    /// The order as NI holds it, or `None` when it knows no such order.
    async fn order(&self, order_ref: &str) -> anyhow::Result<Option<Value>> {
        let url = format!("{}/{}", self.orders_url(), path_ref(order_ref, "urn:order:")?);
        let resp = self.send(Method::GET, &url, None).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = self.succeeded("NI order lookup", resp).await?;
        Ok(Some(resp.json::<Value>().await?))
    }
}

fn is_plain_ref(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A reference fit to put in a URL path. Refused before anything is sent.
fn path_ref<'a>(value: &'a str, urn: &str) -> Result<&'a str, GatewayError> {
    let bare = value.strip_prefix(urn).unwrap_or(value);
    if is_plain_ref(bare) {
        Ok(bare)
    } else {
        Err(GatewayError::Rejected("NI reference is not a plain token; nothing was sent".into()))
    }
}

/// The reference of a payment's latest capture: the last path segment of its
/// link. The link itself is never called.
fn capture_reference(payment: &Value) -> Option<&str> {
    let capture = payment.get("_embedded")?.get("cnp:capture")?.as_array()?.last()?;
    let href = capture.get("_links")?.get("self")?.get("href")?.as_str()?;
    href.rsplit('/').next().filter(|r| is_plain_ref(r))
}

/// What NI already shows as returned on a payment: every refund entry not
/// clearly failed. An entry that cannot be read leaves the total unknown.
fn refunded_so_far(payment: &Value) -> Result<i64, GatewayError> {
    let unreadable =
        || GatewayError::Ambiguous("NI shows a refund that cannot be read; nothing was sent".into());
    let Some(entries) = payment.get("_embedded").and_then(|e| e.get("cnp:refund")) else {
        return Ok(0);
    };
    let mut total = 0i64;
    for entry in entries.as_array().ok_or_else(unreadable)? {
        if in_state(entry, FAILED_REFUND_STATES) {
            continue;
        }
        let value = entry
            .get("amount")
            .and_then(|a| a.get("value"))
            .and_then(Value::as_i64)
            .filter(|v| *v >= 0)
            .ok_or_else(unreadable)?;
        total = total.saturating_add(value);
    }
    Ok(total)
}

#[derive(Deserialize)]
struct CreateOrderResponse {
    reference: String,
    #[serde(rename = "_links")]
    links: OrderLinks,
}

#[derive(Deserialize)]
struct OrderLinks {
    payment: LinkHref,
}

#[derive(Deserialize)]
struct LinkHref {
    href: String,
}

#[async_trait]
impl PaymentGateway for NetworkInternationalGateway {
    async fn create_session(&self, req: CreateSessionRequest<'_>) -> anyhow::Result<GatewaySession> {
        // "AUTH" places a hold without taking the money; "SALE" captures
        // immediately.
        let action = match req.action {
            PaymentAction::Sale => "SALE",
            PaymentAction::Authorize => "AUTH",
        };
        let body = json!({
            "action": action,
            "amount": { "currencyCode": req.currency, "value": req.amount_cents },
            "merchantOrderReference": req.intent_id.to_string(),
            "merchantAttributes": { "redirectUrl": req.return_url },
        });
        let resp = self.send(Method::POST, &self.orders_url(), Some(&body)).await?;
        let resp = self.succeeded("NI create_session", resp).await?;
        let resp = resp.json::<CreateOrderResponse>().await?;

        Ok(GatewaySession {
            checkout_url: resp.links.payment.href,
            gateway_order_ref: resp.reference,
        })
    }

    fn verify_webhook(&self, headers: &reqwest::header::HeaderMap, raw_body: &[u8]) -> anyhow::Result<WebhookEvent> {
        let Some((name, expected)) = self.cfg.webhook_header() else {
            anyhow::bail!("Network International webhook verification is not configured");
        };
        let actual = headers
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("missing webhook header {name:?}"))?;
        if actual.as_bytes().ct_eq(expected.as_bytes()).unwrap_u8() != 1 {
            anyhow::bail!("webhook header value mismatch for {name:?}");
        }

        let decrypted;
        let body_for_parsing: &[u8] = match self.cfg.webhook_encryption_key() {
            Some(key) => {
                decrypted = decrypt_webhook_body(key, raw_body.trim_ascii())?;
                &decrypted
            }
            None => raw_body,
        };

        parse_webhook_body(body_for_parsing)
    }

    /// `POST .../payments/{pay}/captures/{cap}/refund`. `amount_cents` is the
    /// total owed back on the payment: the order is read first and only what it
    /// does not already show as returned is sent, so calling again after an
    /// unanswered request does not pay twice.
    async fn refund(
        &self,
        gateway_order_ref: &str,
        gateway_payment_ref: &str,
        amount_cents: i64,
        currency: &str,
    ) -> anyhow::Result<()> {
        let url = self.payment_url(gateway_order_ref, gateway_payment_ref)?;
        let wanted = path_ref(gateway_payment_ref, "urn:payment:")?;
        let nothing_sent = |why: &str| GatewayError::Rejected(format!("{why}; nothing was sent"));
        let order = self
            .order(gateway_order_ref)
            .await?
            .ok_or_else(|| nothing_sent("NI knows no order for this refund"))?;
        let payment = payments(&order)
            .iter()
            .find(|p| payment_reference(p).as_deref() == Some(wanted))
            .ok_or_else(|| nothing_sent("NI shows no such payment on the order"))?;
        let remaining = amount_cents.saturating_sub(refunded_so_far(payment)?);
        if remaining <= 0 {
            tracing::info!("NI already shows this refund; nothing sent");
            return Ok(());
        }
        let capture = capture_reference(payment)
            .ok_or_else(|| nothing_sent("NI shows no capture for this payment"))?;
        let body = json!({ "amount": { "currencyCode": currency, "value": remaining } });
        let resp = self
            .send(Method::POST, &format!("{url}/captures/{capture}/refund"), Some(&body))
            .await?;
        self.succeeded("NI refund", resp).await?;
        Ok(())
    }

    async fn order_outcome(&self, gateway_order_ref: &str) -> anyhow::Result<OrderOutcome> {
        let Some(order) = self.order(gateway_order_ref).await? else {
            return Ok(OrderOutcome::NotPaid);
        };
        let attempts = payments(&order);
        let identified = |payment: &Value| {
            payment_reference(payment)
                .ok_or_else(|| anyhow::anyhow!("NI shows a successful payment with no reference"))
        };
        if let Some(paid) = attempts.iter().find(|p| in_state(p, CAPTURED_STATES)) {
            return Ok(OrderOutcome::Captured { payment_ref: identified(paid)? });
        }
        if holds_are_final(&order) {
            if let Some(held) = attempts.iter().find(|p| in_state(p, AUTHORISED_STATES)) {
                return Ok(OrderOutcome::Authorized { payment_ref: identified(held)? });
            }
        }
        Ok(OrderOutcome::NotPaid)
    }

    /// `POST .../payments/{pay}/captures`.
    async fn capture(
        &self,
        gateway_order_ref: &str,
        gateway_payment_ref: &str,
        amount_cents: i64,
        currency: &str,
    ) -> anyhow::Result<String> {
        let url = format!("{}/captures", self.payment_url(gateway_order_ref, gateway_payment_ref)?);
        let body = json!({ "amount": { "currencyCode": currency, "value": amount_cents } });
        let resp = self.send(Method::POST, &url, Some(&body)).await?;
        let resp = self.succeeded("NI capture", resp).await?;
        let reply = resp.json::<Value>().await.unwrap_or_default();
        Ok(match capture_reference(&reply) {
            Some(capture) => capture.to_string(),
            None => {
                // The money has moved; refunds look the capture up again.
                tracing::warn!("NI capture reply had no capture link; recording the payment reference");
                path_ref(gateway_payment_ref, "urn:payment:")?.to_string()
            }
        })
    }

    /// Releases a hold that was never captured:
    /// `PUT .../payments/{pay}/cancel`. A reversal cannot be undone, and may
    /// only be possible on the day of the authorisation.
    async fn void(&self, gateway_order_ref: &str, gateway_payment_ref: &str) -> anyhow::Result<()> {
        let url = format!("{}/cancel", self.payment_url(gateway_order_ref, gateway_payment_ref)?);
        let resp = self.send(Method::PUT, &url, None).await?;
        self.succeeded("NI void", resp).await?;
        Ok(())
    }
}

/// Classifies a non-2xx capture/void response. Conservative: `Rejected` (the
/// claim may be released) only when NI positively did not act. Table:
///
/// | response                                           | class     |
/// |----------------------------------------------------|-----------|
/// | transport error / timeout (before this fn)         | Ambiguous |
/// | 400, 401, 403, 404, 422 with a JSON-object body    | Rejected  |
/// | 400, 401, 403, 404, 422 with empty/non-JSON body   | Ambiguous |
/// | 408, 409, 429                                      | Ambiguous |
/// | any other 4xx, 3xx                                 | Ambiguous |
/// | 5xx                                                | Ambiguous |
///
/// 409 is Ambiguous on purpose: a conflict on capture may mean it already
/// happened. NI's error-body schema is NOT confirmed against the docs or a
/// sandbox, so "structured body" is only checked as "a JSON object".
fn classify_failure(op: &str, status: u16, err: &str, body: &str) -> GatewayError {
    let msg = format!("{op} failed: {err} — body: {body}");
    let definite_status = matches!(status, 400 | 401 | 403 | 404 | 422);
    let structured = matches!(serde_json::from_str::<Value>(body), Ok(Value::Object(_)));
    if definite_status && structured {
        GatewayError::Rejected(msg)
    } else {
        GatewayError::Ambiguous(msg)
    }
}

type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// Decrypts a webhook body per NI's webhook-encryption-decryption-guide:
/// the wire body is base64, decoding to a 16-byte IV prepended to
/// AES-256-CBC ciphertext (PKCS5/PKCS7 padding). `key` must already be
/// validated as exactly 32 bytes — `Config::load` enforces that at boot
/// (`NetworkInternationalConfig::webhook_encryption_key`), so a length
/// mismatch here would mean that guard was bypassed (e.g. constructed
/// directly in a test), not a normal runtime condition.
///
/// Returns `Err` — never silently falls through to treating the ciphertext
/// as plaintext JSON — if the body isn't valid base64, is too short to
/// contain an IV, or fails to decrypt (wrong key, or the body was not
/// actually encrypted despite a key being configured).
fn decrypt_webhook_body(key: &str, raw_body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(raw_body)
        .map_err(|_| {
            anyhow::anyhow!(
                "webhook body encryption is configured (WEBHOOK_ENCRYPTION_KEY) but the \
                 body is not valid base64"
            )
        })?;

    if decoded.len() < 16 {
        anyhow::bail!("webhook body is too short to contain the 16-byte IV NI prepends");
    }
    let (iv, ciphertext) = decoded.split_at(16);

    let cipher = Aes256CbcDec::new_from_slices(key.as_bytes(), iv)
        .map_err(|e| anyhow::anyhow!("invalid AES-256 key/IV while decrypting webhook body: {e}"))?;

    cipher.decrypt_padded_vec_mut::<Pkcs7>(ciphertext).map_err(|_| {
        anyhow::anyhow!(
            "webhook body encryption is configured (WEBHOOK_ENCRYPTION_KEY) but decryption \
             failed — wrong key, or the body was not actually encrypted"
        )
    })
}

const CAPTURED_STATES: &[&str] = &["CAPTURED", "PURCHASED"];
const AUTHORISED_STATES: &[&str] = &["AUTHORISED"];
const FAILED_REFUND_STATES: &[&str] = &["FAILED", "DECLINED", "CANCELLED", "REVERSED"];
const DECLINED_STATES: &[&str] = &["FAILED", "DECLINED"];
const FAILED_EVENTS: &[&str] = &[
    "DECLINED",
    "AUTHORISATION_FAILED",
    "PURCHASE_DECLINED",
    "PURCHASE_FAILED",
    "GATEWAY_RISK_PRE_AUTH_REJECTED",
    "PRE_AUTH_FRAUD_CHECK_REJECTED",
];

/// Every payment attempt on an order, given the order itself.
fn payments(order: &Value) -> &[Value] {
    order
        .get("_embedded")
        .and_then(|e| e.get("payment"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn payment_reference(payment: &Value) -> Option<String> {
    payment
        .get("reference")
        .or_else(|| payment.get("_id"))
        .and_then(Value::as_str)
        .map(|r| r.strip_prefix("urn:payment:").unwrap_or(r).to_string())
}

fn state_of(payment: &Value) -> Option<String> {
    payment.get("state").and_then(Value::as_str).map(str::to_ascii_uppercase)
}

fn in_state(payment: &Value, states: &[&str]) -> bool {
    state_of(payment).is_some_and(|s| states.contains(&s.as_str()))
}

/// A hold is the outcome only of an `AUTH` order (or one that does not say).
/// For a sale or purchase the capture follows on its own.
fn holds_are_final(order: &Value) -> bool {
    order
        .get("action")
        .and_then(Value::as_str)
        .is_none_or(|a| a.eq_ignore_ascii_case("AUTH"))
}

/// The attempt an event is about: one in an expected state, else one that
/// states nothing. `Err` when every attempt says something else.
fn matching_payment<'a>(attempts: &'a [Value], states: &[&str]) -> anyhow::Result<Option<&'a Value>> {
    let found = attempts
        .iter()
        .find(|p| in_state(p, states))
        .or_else(|| attempts.iter().find(|p| state_of(p).is_none()));
    if found.is_none() && !attempts.is_empty() {
        anyhow::bail!("webhook event name and payment state disagree");
    }
    Ok(found)
}

/// Reads a (decrypted) confirmation. `eventName` decides and the payment state
/// must not contradict it; without one, the states decide. Anything not
/// understood is ignored, never read as a failure.
fn parse_webhook_body(body: &[u8]) -> anyhow::Result<WebhookEvent> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| anyhow::anyhow!("failed to parse webhook body as JSON: {e}"))?;

    let empty = Value::Null;
    let order = value.get("order").unwrap_or(&empty);
    let mut attempts = payments(order);
    // The flat shape: one payment described by top-level fields.
    let flat;
    if attempts.is_empty() {
        if let Some(status) = value.get("status") {
            flat = [json!({ "state": status, "reference": value.get("transactionReference") })];
            attempts = &flat;
        }
    }
    let event_name = value.get("eventName").and_then(Value::as_str).map(str::to_ascii_uppercase);
    let any_in = |states: &[&str]| attempts.iter().any(|p| in_state(p, states));
    let ignored = |reason: &str| Ok(WebhookEvent::Ignored { reason: reason.to_string() });

    let (states, captured) = match event_name.as_deref() {
        Some("CAPTURED" | "PURCHASED") => (CAPTURED_STATES, true),
        Some("AUTHORISED") if holds_are_final(order) => (AUTHORISED_STATES, false),
        Some(name) if FAILED_EVENTS.contains(&name) => {
            if any_in(CAPTURED_STATES) || any_in(AUTHORISED_STATES) {
                anyhow::bail!("webhook event name and payment state disagree");
            }
            return failed(&value);
        }
        Some(name) => return ignored(name),
        None if any_in(CAPTURED_STATES) => (CAPTURED_STATES, true),
        None if any_in(AUTHORISED_STATES) && holds_are_final(order) => (AUTHORISED_STATES, false),
        None if any_in(AUTHORISED_STATES) => return ignored("AUTHORISED on a sale order"),
        None if any_in(DECLINED_STATES) => return failed(&value),
        None => return ignored("no event name and no final state"),
    };

    let gateway_order_ref = order_reference(&value)?;
    // Without it the payment could never be captured, voided or refunded.
    let gateway_payment_ref = matching_payment(attempts, states)?
        .and_then(payment_reference)
        .or_else(|| {
            value.get("transactionReference").and_then(Value::as_str).map(str::to_string)
        })
        .ok_or_else(|| anyhow::anyhow!("webhook carries no payment reference"))?;

    Ok(if captured {
        WebhookEvent::Captured { gateway_order_ref, gateway_payment_ref }
    } else {
        WebhookEvent::Authorized { gateway_order_ref, gateway_payment_ref }
    })
}

fn failed(value: &Value) -> anyhow::Result<WebhookEvent> {
    Ok(WebhookEvent::Failed { gateway_order_ref: order_reference(value)? })
}

fn order_reference(value: &Value) -> anyhow::Result<String> {
    value
        .get("order")
        .and_then(|o| o.get("reference"))
        .or_else(|| value.get("orderReference"))
        .or_else(|| value.get("reference"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("webhook payload has no order reference"))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use serde_json::json;

    use super::*;

    const API_KEY: &str = "fake-api-key-for-tests";

    fn config(base_url: &str) -> NetworkInternationalConfig {
        NetworkInternationalConfig {
            base_url: base_url.into(),
            api_key: API_KEY.into(),
            webhook_secret: None,
            outlet_ref: "outlet-1".into(),
            webhook_header_key: None,
            webhook_header_value: Some("fake-header-value".into()),
            webhook_encryption_key: None,
        }
    }

    #[test]
    fn failure_classification_is_conservative() {
        let rej = |s, b| matches!(classify_failure("op", s, "e", b), GatewayError::Rejected(_));
        // Definite refusals: client-error status AND a JSON-object body.
        for s in [400, 401, 403, 404, 422] {
            assert!(rej(s, r#"{"errors":[{"message":"declined"}]}"#), "{s} with body");
            assert!(!rej(s, ""), "{s} with empty body is ambiguous");
            assert!(!rej(s, "<html>bad gateway</html>"), "{s} non-JSON is ambiguous");
        }
        for s in [300, 408, 409, 410, 429, 500, 502, 503, 504] {
            assert!(!rej(s, r#"{"errors":[]}"#), "{s} must be ambiguous");
        }
    }

    // ── A stand-in provider on 127.0.0.1 ──────────────────────────────────

    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    impl Seen {
        fn header(&self, name: &str) -> &str {
            self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
        }
        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).expect("JSON body")
        }
    }

    struct Provider {
        seen: Mutex<Vec<Seen>>,
        replies: Mutex<VecDeque<(u16, String)>>,
        tokens: AtomicU32,
        token_status: u16,
        expires_in: u64,
    }

    impl Provider {
        fn new() -> Self {
            Self {
                seen: Mutex::default(),
                replies: Mutex::default(),
                tokens: AtomicU32::new(0),
                token_status: 200,
                expires_in: 300,
            }
        }

        fn reply(self, status: u16, body: Value) -> Self {
            self.replies.lock().unwrap().push_back((status, body.to_string()));
            self
        }

        /// Starts serving and returns a gateway pointed at it.
        async fn start(self) -> (Arc<Provider>, NetworkInternationalGateway) {
            let provider = Arc::new(self);
            let state = provider.clone();
            let app = axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: axum::body::Bytes| {
                let p = state.clone();
                async move {
                    let path = uri.path().to_string();
                    p.seen.lock().unwrap().push(Seen {
                        method: method.to_string(),
                        path: path.clone(),
                        headers,
                        body: body.to_vec(),
                    });
                    let (status, body) = if path == "/identity/auth/access-token" {
                        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                        let n = p.tokens.fetch_add(1, Ordering::SeqCst) + 1;
                        let body = json!({ "access_token": format!("fake-token-{n}"), "expires_in": p.expires_in });
                        (p.token_status, body.to_string())
                    } else {
                        p.replies.lock().unwrap().pop_front().unwrap_or((200, "{}".into()))
                    };
                    (StatusCode::from_u16(status).unwrap(), body)
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            (provider, NetworkInternationalGateway::new(config(&url)))
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }

        /// Every request except the sign-ins, as `METHOD path`.
        fn calls(&self) -> Vec<String> {
            self.seen()
                .iter()
                .filter(|s| s.path != "/identity/auth/access-token")
                .map(|s| format!("{} {}", s.method, s.path))
                .collect()
        }

        fn sign_ins(&self) -> u32 {
            self.tokens.load(Ordering::SeqCst)
        }
    }

    const PAYMENT: &str = "/transactions/outlets/outlet-1/orders/ord-1/payments/pay-1";

    async fn void(gw: &NetworkInternationalGateway) -> anyhow::Result<()> {
        gw.void("ord-1", "pay-1").await
    }

    fn captured_order(capture_href: &str) -> Value {
        json!({ "action": "SALE", "_embedded": { "payment": [
            { "_id": "urn:payment:pay-0", "state": "FAILED" },
            { "_id": "urn:payment:pay-1", "reference": "pay-1", "state": "CAPTURED",
              "_embedded": { "cnp:capture": [ { "_links": { "self": { "href": capture_href } } } ] } }
        ] } })
    }

    // ── Sign-in ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn sign_in_sends_the_key_as_given_with_an_empty_body() {
        let (p, gw) = Provider::new().start().await;
        void(&gw).await.unwrap();

        let sign_in = &p.seen()[0];
        assert_eq!(sign_in.method, "POST");
        assert_eq!(sign_in.path, "/identity/auth/access-token");
        assert_eq!(sign_in.header("authorization"), format!("Basic {API_KEY}"));
        assert_eq!(sign_in.header("content-type"), "application/vnd.ni-identity.v1+json");
        assert_eq!(sign_in.header("content-length"), "0");
        assert!(sign_in.body.is_empty());
    }

    #[tokio::test]
    async fn a_token_is_reused_while_it_has_time_left() {
        let (p, gw) = Provider::new().start().await;
        void(&gw).await.unwrap();
        void(&gw).await.unwrap();
        assert_eq!(p.sign_ins(), 1);
    }

    #[tokio::test]
    async fn a_token_within_a_minute_of_its_end_is_renewed() {
        let (p, gw) = Provider { expires_in: 59, ..Provider::new() }.start().await;
        void(&gw).await.unwrap();
        void(&gw).await.unwrap();
        assert_eq!(p.sign_ins(), 2);
    }

    #[tokio::test]
    async fn parallel_calls_share_one_sign_in() {
        let (p, gw) = Provider::new().start().await;
        let results = futures::future::join_all((0..8).map(|_| void(&gw))).await;
        assert!(results.iter().all(Result::is_ok));
        assert_eq!(p.sign_ins(), 1);
    }

    #[tokio::test]
    async fn a_401_signs_in_again_and_repeats_once() {
        let (p, gw) = Provider::new().reply(401, json!({})).start().await;
        void(&gw).await.unwrap();
        assert_eq!(p.sign_ins(), 2);
        assert_eq!(p.calls().len(), 2);
        assert_eq!(p.seen().last().unwrap().header("authorization"), "Bearer fake-token-2");

        let (p, gw) = Provider::new().reply(401, json!({})).reply(401, json!({})).start().await;
        assert!(void(&gw).await.is_err());
        assert_eq!(p.calls().len(), 2, "no third attempt");
    }

    #[tokio::test]
    async fn nothing_else_is_repeated() {
        let (p, gw) = Provider::new().reply(500, json!({})).start().await;
        assert!(void(&gw).await.is_err());
        assert_eq!(p.calls().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_sign_in_means_nothing_was_sent() {
        let (p, gw) = Provider { token_status: 500, ..Provider::new() }.start().await;
        let capture = gw.capture("ord-1", "pay-1", 100, "AED").await.unwrap_err();
        let voided = void(&gw).await.unwrap_err();
        assert!(GatewayError::is_rejected(&capture));
        assert!(GatewayError::is_rejected(&voided));
        assert!(p.calls().is_empty());
    }

    #[tokio::test]
    async fn errors_never_carry_the_key_or_a_token() {
        let echo = json!({ "message": format!("got Bearer fake-token-1 and Basic {API_KEY}") });
        let (_p, gw) = Provider::new().reply(400, echo.clone()).reply(500, echo).start().await;
        let first = format!("{:?}", void(&gw).await.unwrap_err());
        let second = format!("{:#}", gw.capture("ord-1", "pay-1", 1, "AED").await.unwrap_err());
        let (_p, gw) = Provider { token_status: 401, ..Provider::new() }.start().await;
        let third = format!("{:?}", void(&gw).await.unwrap_err());
        for text in [first, second, third, format!("{:?}", config("http://x"))] {
            assert!(!text.contains(API_KEY), "{text}");
            assert!(!text.contains("fake-token"), "{text}");
            assert!(!text.contains("fake-header-value"), "{text}");
        }
    }

    // ── The five calls ────────────────────────────────────────────────────

    fn assert_payment_headers(seen: &Seen) {
        assert_eq!(seen.header("authorization"), "Bearer fake-token-1");
        assert_eq!(seen.header("accept"), "application/vnd.ni-payment.v2+json");
        assert_eq!(seen.header("content-type"), "application/vnd.ni-payment.v2+json");
    }

    #[tokio::test]
    async fn create_session_sends_the_documented_order() {
        let (p, gw) = Provider::new()
            .reply(201, json!({ "reference": "ord-9", "_links": { "payment": { "href": "https://paypage.example/?code=x" } } }))
            .start()
            .await;
        let id = uuid::Uuid::new_v4();
        let session = gw
            .create_session(CreateSessionRequest {
                amount_cents: 2200,
                currency: "AED",
                intent_id: id,
                return_url: "https://shop.example/done",
                action: PaymentAction::Authorize,
            })
            .await
            .unwrap();

        assert_eq!(session.gateway_order_ref, "ord-9");
        assert_eq!(session.checkout_url, "https://paypage.example/?code=x");
        assert_eq!(p.calls(), ["POST /transactions/outlets/outlet-1/orders"]);
        let sent = &p.seen()[1];
        assert_payment_headers(sent);
        assert_eq!(
            sent.json(),
            json!({
                "action": "AUTH",
                "amount": { "currencyCode": "AED", "value": 2200 },
                "merchantOrderReference": id.to_string(),
                "merchantAttributes": { "redirectUrl": "https://shop.example/done" }
            })
        );
    }

    #[tokio::test]
    async fn capture_posts_the_amount_and_returns_the_capture_reference() {
        let reply = json!({ "reference": "pay-1", "_embedded": { "cnp:capture": [
            { "_links": { "self": { "href": "https://x.example/payments/pay-1/captures/cap-old" } } },
            { "_links": { "self": { "href": "https://x.example/payments/pay-1/captures/cap-7" } } }
        ] } });
        let (p, gw) = Provider::new().reply(201, reply).start().await;
        let capture_ref = gw.capture("ord-1", "urn:payment:pay-1", 750, "AED").await.unwrap();

        assert_eq!(capture_ref, "cap-7");
        assert_eq!(p.calls(), [format!("POST {PAYMENT}/captures")]);
        let sent = &p.seen()[1];
        assert_payment_headers(sent);
        assert_eq!(sent.json(), json!({ "amount": { "currencyCode": "AED", "value": 750 } }));
    }

    #[tokio::test]
    async fn a_capture_reply_without_a_capture_link_falls_back_to_the_payment_reference() {
        for reply in [
            json!({ "reference": "some-other-thing" }),
            json!({ "_embedded": { "cnp:capture": [ { "_links": { "self": { "href": "https://x.example/a.b" } } } ] } }),
        ] {
            let (_p, gw) = Provider::new().reply(201, reply).start().await;
            assert_eq!(gw.capture("ord-1", "pay-1", 1, "AED").await.unwrap(), "pay-1");
        }
    }

    #[tokio::test]
    async fn void_puts_cancel_with_no_body() {
        let (p, gw) = Provider::new().start().await;
        gw.void("ord-1", "urn:payment:pay-1").await.unwrap();
        assert_eq!(p.calls(), [format!("PUT {PAYMENT}/cancel")]);
        let sent = &p.seen()[1];
        assert_payment_headers(sent);
        assert!(sent.body.is_empty());
        assert_eq!(sent.header("content-length"), "0");
    }

    #[tokio::test]
    async fn refund_looks_up_the_capture_then_refunds_it() {
        // The host in the link is never called: only the reference is used.
        let order = captured_order("https://elsewhere.invalid/whatever/captures/cap-7");
        let (p, gw) = Provider::new().reply(200, order).start().await;
        gw.refund("ord-1", "urn:payment:pay-1", 500, "AED").await.unwrap();

        assert_eq!(
            p.calls(),
            [
                "GET /transactions/outlets/outlet-1/orders/ord-1".to_string(),
                format!("POST {PAYMENT}/captures/cap-7/refund"),
            ]
        );
        let seen = p.seen();
        assert_payment_headers(&seen[1]);
        assert_payment_headers(&seen[2]);
        assert_eq!(seen[2].json(), json!({ "amount": { "currencyCode": "AED", "value": 500 } }));
    }

    #[tokio::test]
    async fn refund_with_no_usable_capture_sends_nothing() {
        for order in [
            json!({ "_embedded": { "payment": [ { "reference": "pay-1", "state": "CAPTURED" } ] } }),
            captured_order("https://x.example/captures/cap%2E%2E"),
            captured_order("https://x.example/captures/"),
            json!({}),
        ] {
            let (p, gw) = Provider::new().reply(200, order).start().await;
            let err = gw.refund("ord-1", "pay-1", 500, "AED").await.unwrap_err();
            assert!(GatewayError::is_rejected(&err), "nothing was sent: {err}");
            assert_eq!(p.calls(), ["GET /transactions/outlets/outlet-1/orders/ord-1"]);
        }
        // The capture of a different payment does not count.
        let (p, gw) = Provider::new().reply(200, captured_order("https://x.example/captures/cap-7")).start().await;
        assert!(gw.refund("ord-1", "pay-2", 500, "AED").await.is_err());
        assert_eq!(p.calls().len(), 1);
    }

    /// A captured order on which `refunds` have already been made.
    fn refunded_order(refunds: Value) -> Value {
        let mut order = captured_order("https://x.example/captures/cap-7");
        order["_embedded"]["payment"][1]["_embedded"]["cnp:refund"] = refunds;
        order
    }

    fn entry(state: &str, value: i64) -> Value {
        json!({ "state": state, "amount": { "currencyCode": "AED", "value": value } })
    }

    /// Refunds 500 in total against `order`; returns the amounts POSTed.
    async fn posted(order: Value) -> (anyhow::Result<()>, Vec<i64>) {
        let (p, gw) = Provider::new().reply(200, order).start().await;
        let result = gw.refund("ord-1", "pay-1", 500, "AED").await;
        let amounts = p
            .seen()
            .iter()
            .filter(|s| s.method == "POST" && s.path.ends_with("/refund"))
            .map(|s| s.json()["amount"]["value"].as_i64().unwrap())
            .collect();
        (result, amounts)
    }

    #[tokio::test]
    async fn only_what_has_not_been_returned_is_refunded() {
        for (refunds, expected) in [
            (json!([]), vec![500]),
            (json!([entry("SUCCESS", 500)]), vec![]),
            (json!([entry("SUCCESS", 300), entry("PENDING", 300)]), vec![]),
            (json!([entry("SUCCESS", 200)]), vec![300]),
            (json!([{ "amount": { "value": 100 } }]), vec![400]),
            (
                json!([entry("FAILED", 500), entry("Declined", 500), entry("CANCELLED", 500), entry("REVERSED", 500)]),
                vec![500],
            ),
            (json!([{ "state": "FAILED" }, entry("SUCCESS", 100)]), vec![400]),
        ] {
            let (result, amounts) = posted(refunded_order(refunds.clone())).await;
            result.unwrap();
            assert_eq!(amounts, expected, "{refunds}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_refund_entry_sends_nothing() {
        for refunds in [
            json!([{ "state": "SUCCESS" }]),
            json!([entry("SUCCESS", 100), { "state": "SUCCESS", "amount": { "value": "400" } }]),
            json!([entry("SUCCESS", -1)]),
            json!({ "state": "SUCCESS" }),
        ] {
            let (result, amounts) = posted(refunded_order(refunds.clone())).await;
            let err = result.unwrap_err();
            assert!(!GatewayError::is_rejected(&err), "{refunds}: {err}");
            assert_eq!(amounts, Vec::<i64>::new(), "{refunds}");
        }
    }

    #[tokio::test]
    async fn a_refund_lookup_keeps_the_class_of_its_failure() {
        for (status, rejected) in [(404, true), (403, true), (500, false)] {
            let (p, gw) = Provider::new().reply(status, json!({})).start().await;
            let err = gw.refund("ord-1", "pay-1", 500, "AED").await.unwrap_err();
            assert_eq!(GatewayError::is_rejected(&err), rejected, "{status}: {err}");
            assert_eq!(p.calls().len(), 1, "{status}");
        }
    }

    #[tokio::test]
    async fn a_reference_that_is_not_a_plain_token_is_never_put_in_a_path() {
        let (p, gw) = Provider::new().start().await;
        for bad in ["", "a/b", "..", "a?b=1", "urn:order:x:y"] {
            assert!(GatewayError::is_rejected(&gw.void("ord-1", bad).await.unwrap_err()), "{bad}");
            assert!(gw.void(bad, "pay-1").await.is_err(), "{bad}");
            assert!(gw.order_outcome(bad).await.is_err(), "{bad}");
        }
        assert!(p.seen().is_empty());
    }

    #[tokio::test]
    async fn order_outcome_reads_every_attempt_and_a_paid_one_wins() {
        let order = |action: &str, states: &[&str]| {
            let payments: Vec<Value> = states
                .iter()
                .enumerate()
                .map(|(i, s)| json!({ "_id": format!("urn:payment:pay-{i}"), "state": s }))
                .collect();
            json!({ "action": action, "_embedded": { "payment": payments } })
        };
        let captured = |r: &str| OrderOutcome::Captured { payment_ref: r.into() };
        let held = OrderOutcome::Authorized { payment_ref: "pay-0".into() };
        for (status, reply, expected) in [
            (200, order("SALE", &["FAILED", "CAPTURED"]), captured("pay-1")),
            (200, order("PURCHASE", &["PURCHASED"]), captured("pay-0")),
            (200, order("AUTH", &["AUTHORISED", "CAPTURED"]), captured("pay-1")),
            (200, order("AUTH", &["AUTHORISED"]), held),
            (200, order("SALE", &["AUTHORISED"]), OrderOutcome::NotPaid),
            (200, order("SALE", &["FAILED", "STARTED"]), OrderOutcome::NotPaid),
            (200, json!({}), OrderOutcome::NotPaid),
            (404, json!({ "message": "unknown" }), OrderOutcome::NotPaid),
        ] {
            let (p, gw) = Provider::new().reply(status, reply.clone()).start().await;
            assert_eq!(gw.order_outcome("ord-1").await.unwrap(), expected, "{reply}");
            assert_eq!(p.calls(), ["GET /transactions/outlets/outlet-1/orders/ord-1"]);
            assert_payment_headers(&p.seen()[1]);
        }
        for (status, reply) in [(500, json!({})), (200, order("SALE", &[""]))] {
            let (_p, gw) = Provider::new().reply(status, reply).start().await;
            let result = gw.order_outcome("ord-1").await;
            if status == 500 {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), OrderOutcome::NotPaid);
            }
        }
        // Paid but unidentifiable is not "not paid".
        let (_p, gw) = Provider::new()
            .reply(200, json!({ "_embedded": { "payment": [ { "state": "CAPTURED" } ] } }))
            .start()
            .await;
        assert!(gw.order_outcome("ord-1").await.is_err());
    }

    // ── Confirmations ─────────────────────────────────────────────────────

    fn gateway() -> NetworkInternationalGateway {
        NetworkInternationalGateway::new(config("https://example.invalid"))
    }

    fn headers(name: &'static str, value: &str) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(name, value.parse().unwrap());
        h
    }

    fn verify(body: &Value) -> anyhow::Result<WebhookEvent> {
        gateway().verify_webhook(&headers("x-webhook-secret", "fake-header-value"), body.to_string().as_bytes())
    }

    fn event(name: Option<&str>, action: Option<&str>, states: &[Option<&str>]) -> Value {
        let payments: Vec<Value> = states
            .iter()
            .enumerate()
            .map(|(i, s)| match s {
                Some(s) => json!({ "_id": format!("urn:payment:pay-{i}"), "state": s }),
                None => json!({ "_id": format!("urn:payment:pay-{i}") }),
            })
            .collect();
        let mut v = json!({ "order": { "reference": "ord-1", "_embedded": { "payment": payments } } });
        if let Some(name) = name {
            v["eventName"] = json!(name);
        }
        if let Some(action) = action {
            v["order"]["action"] = json!(action);
        }
        v
    }

    fn kind(result: anyhow::Result<WebhookEvent>) -> String {
        match result {
            Ok(WebhookEvent::Captured { gateway_order_ref, gateway_payment_ref }) => {
                assert_eq!(gateway_order_ref, "ord-1");
                format!("captured {gateway_payment_ref}")
            }
            Ok(WebhookEvent::Authorized { gateway_payment_ref, .. }) => format!("authorized {gateway_payment_ref}"),
            Ok(WebhookEvent::Failed { .. }) => "failed".into(),
            Ok(WebhookEvent::Ignored { .. }) => "ignored".into(),
            Err(_) => "refused".into(),
        }
    }

    /// `(eventName, order.action, payment states, outcome)`
    type Case<'a> = (Option<&'a str>, Option<&'a str>, &'a [Option<&'a str>], &'a str);

    #[test]
    fn the_event_name_decides() {
        let cases: &[Case] = &[
            (Some("CAPTURED"), Some("SALE"), &[Some("CAPTURED")], "captured pay-0"),
            (Some("CAPTURED"), Some("AUTH"), &[None], "captured pay-0"),
            (Some("PURCHASED"), Some("PURCHASE"), &[Some("PURCHASED")], "captured pay-0"),
            (Some("CAPTURED"), None, &[Some("FAILED"), Some("CAPTURED")], "captured pay-1"),
            (Some("CAPTURED"), None, &[Some("FAILED")], "refused"),
            (Some("PURCHASED"), None, &[Some("AUTHORISED")], "refused"),
            (Some("AUTHORISED"), Some("AUTH"), &[Some("AUTHORISED")], "authorized pay-0"),
            (Some("AUTHORISED"), None, &[None], "authorized pay-0"),
            (Some("AUTHORISED"), Some("SALE"), &[Some("AUTHORISED")], "ignored"),
            (Some("AUTHORISED"), Some("PURCHASE"), &[Some("AUTHORISED")], "ignored"),
            (Some("AUTHORISED"), Some("AUTH"), &[Some("FAILED")], "refused"),
            (Some("DECLINED"), None, &[Some("FAILED")], "failed"),
            (Some("AUTHORISATION_FAILED"), None, &[Some("FAILED")], "failed"),
            (Some("PURCHASE_DECLINED"), None, &[None], "failed"),
            (Some("PURCHASE_FAILED"), None, &[Some("FAILED")], "failed"),
            (Some("GATEWAY_RISK_PRE_AUTH_REJECTED"), None, &[], "failed"),
            (Some("PRE_AUTH_FRAUD_CHECK_REJECTED"), None, &[], "failed"),
            (Some("DECLINED"), None, &[Some("FAILED"), Some("CAPTURED")], "refused"),
            (Some("REFUNDED"), None, &[Some("CAPTURED")], "ignored"),
            (Some("ORDER_CLOSED"), None, &[Some("CAPTURED")], "ignored"),
            (Some("FULL_AUTH_REVERSED"), None, &[Some("REVERSED")], "ignored"),
            (Some("CAPTURE_FAILED"), None, &[Some("AUTHORISED")], "ignored"),
            (Some("PARTIALLY_CAPTURED"), None, &[Some("CAPTURED")], "ignored"),
            (Some("SOMETHING_NEW"), None, &[Some("FAILED")], "ignored"),
            (None, None, &[Some("CAPTURED")], "captured pay-0"),
            (None, None, &[Some("FAILED"), Some("PURCHASED")], "captured pay-1"),
            (None, Some("AUTH"), &[Some("AUTHORISED")], "authorized pay-0"),
            (None, Some("SALE"), &[Some("AUTHORISED")], "ignored"),
            (None, None, &[Some("FAILED")], "failed"),
            (None, None, &[Some("DECLINED")], "failed"),
            (None, None, &[Some("AWAIT_3DS")], "ignored"),
            (None, None, &[], "ignored"),
        ];
        for (name, action, states, expected) in cases {
            let body = event(*name, *action, states);
            assert_eq!(kind(verify(&body)), *expected, "{body}");
        }
    }

    #[test]
    fn the_nested_payload_reference_may_come_without_the_urn_prefix() {
        let body = json!({ "eventName": "CAPTURED", "order": { "reference": "ord-1",
            "_embedded": { "payment": [ { "state": "CAPTURED", "reference": "pay-nested" } ] } } });
        assert_eq!(kind(verify(&body)), "captured pay-nested");
    }

    #[test]
    fn a_payment_with_no_reference_is_refused() {
        let body = json!({ "eventName": "CAPTURED", "order": { "reference": "ord-1",
            "_embedded": { "payment": [ { "state": "CAPTURED" } ] } } });
        let err = verify(&body).expect_err("nothing to refund against");
        assert!(err.to_string().contains("payment reference"), "{err}");
    }

    const CAPTURED_BODY: &[u8] =
        br#"{"status":"CAPTURED","orderReference":"ord-1","transactionReference":"txn-1"}"#;

    #[test]
    fn the_secret_header_is_required_and_compared() {
        let gw = gateway();
        assert!(gw.verify_webhook(&headers("x-webhook-secret", "fake-header-value"), CAPTURED_BODY).is_ok());
        for wrong in [
            headers("x-webhook-secret", "wrong"),
            headers("x-webhook-secret", "fake-header-valu"),
            headers("x-ni-signature", "fake-header-value"),
            reqwest::header::HeaderMap::new(),
        ] {
            assert!(gw.verify_webhook(&wrong, CAPTURED_BODY).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_configured_header_name_replaces_the_default() {
        let gw = NetworkInternationalGateway::new(NetworkInternationalConfig {
            webhook_header_key: Some("X-Merchant-Secret".into()),
            ..config("https://example.invalid")
        });
        assert!(gw.verify_webhook(&headers("x-merchant-secret", "fake-header-value"), CAPTURED_BODY).is_ok());
        assert!(gw.verify_webhook(&headers("x-webhook-secret", "fake-header-value"), CAPTURED_BODY).is_err());
    }

    #[test]
    fn the_webhook_secret_serves_as_the_header_value() {
        let gw = NetworkInternationalGateway::new(NetworkInternationalConfig {
            webhook_header_value: Some(String::new()),
            webhook_secret: Some("fake-secret".into()),
            ..config("https://example.invalid")
        });
        assert!(gw.verify_webhook(&headers("x-webhook-secret", "fake-secret"), CAPTURED_BODY).is_ok());
        assert!(gw.verify_webhook(&headers("x-webhook-secret", ""), CAPTURED_BODY).is_err());

        let none = NetworkInternationalGateway::new(NetworkInternationalConfig {
            webhook_header_value: None,
            ..config("https://example.invalid")
        });
        assert!(none.verify_webhook(&headers("x-webhook-secret", ""), CAPTURED_BODY).is_err());
    }

    // ── Body encryption ───────────────────────────────────────────────────

    /// NI's own 32-character example from webhook-encryption-decryption-guide.
    const TEST_ENCRYPTION_KEY: &str = "f9K@82nNc%P!r4QwLxTzA#10UvM&b6Xe";

    fn encrypting_gateway() -> NetworkInternationalGateway {
        NetworkInternationalGateway::new(NetworkInternationalConfig {
            webhook_encryption_key: Some(TEST_ENCRYPTION_KEY.into()),
            ..config("https://example.invalid")
        })
    }

    /// The inverse of `decrypt_webhook_body`.
    fn encrypt_for_test(key: &str, iv: [u8; 16], plaintext: &[u8]) -> Vec<u8> {
        use cbc::cipher::BlockEncryptMut;
        type Aes256CbcEnc = cbc::Encryptor<Aes256>;

        let ciphertext = Aes256CbcEnc::new_from_slices(key.as_bytes(), &iv)
            .unwrap()
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext);

        let mut framed = iv.to_vec();
        framed.extend_from_slice(&ciphertext);
        base64::engine::general_purpose::STANDARD.encode(framed).into_bytes()
    }

    #[test]
    fn an_encrypted_body_is_trimmed_and_decrypted() {
        let mut wire = encrypt_for_test(TEST_ENCRYPTION_KEY, [7u8; 16], CAPTURED_BODY);
        wire.extend_from_slice(b"\r\n");
        wire.insert(0, b' ');
        let event = encrypting_gateway()
            .verify_webhook(&headers("x-webhook-secret", "fake-header-value"), &wire);
        assert_eq!(kind(event), "captured txn-1");
    }

    #[test]
    fn a_plaintext_body_is_refused_when_encryption_is_configured() {
        let err = encrypting_gateway()
            .verify_webhook(&headers("x-webhook-secret", "fake-header-value"), CAPTURED_BODY)
            .expect_err("must not be read as plaintext");
        assert!(err.to_string().contains("base64"), "{err}");
    }
}
