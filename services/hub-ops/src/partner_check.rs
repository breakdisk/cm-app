//! Carrier's answer to "may this partner be handed parcels for last mile".

use std::time::Duration;

use async_trait::async_trait;
use logisticos_auth::internal;
use serde::Deserialize;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Open,
    /// `reason` is carrier's code, such as `proof_expired`.
    Closed { partner: String, reason: String },
}

#[async_trait]
pub trait PartnerCheck: Send + Sync {
    /// An error means carrier cannot be asked.
    async fn last_mile(&self, tenant: Uuid, carrier: Uuid) -> anyhow::Result<Answer>;
}

#[derive(Deserialize)]
struct LastMile {
    open: bool,
    reason: Option<String>,
    /// Carrier has no name for a partner it does not know.
    partner: Option<String>,
}

pub struct CarrierPartnerCheck {
    http: reqwest::Client,
    url: String,
    secret: String,
}

impl CarrierPartnerCheck {
    pub fn new(carrier_url: String, secret: String) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(TIMEOUT).build()?,
            url: carrier_url.trim_end_matches('/').to_owned(),
            secret,
        })
    }
}

#[async_trait]
impl PartnerCheck for CarrierPartnerCheck {
    async fn last_mile(&self, tenant: Uuid, carrier: Uuid) -> anyhow::Result<Answer> {
        anyhow::ensure!(!self.url.is_empty(), "SERVICES__CARRIER_URL is not set");
        let res = self
            .http
            .get(format!("{}/v1/internal/carriers/{carrier}/services/last_mile?tenant_id={tenant}", self.url))
            .header(internal::HEADER, &self.secret)
            .send()
            .await?;
        anyhow::ensure!(res.status() == reqwest::StatusCode::OK, "carrier answered {}", res.status());
        let LastMile { open, reason, partner } = res.json().await?;
        if open {
            return Ok(Answer::Open);
        }
        let reason = reason.ok_or_else(|| anyhow::anyhow!("carrier said closed without a reason"))?;
        Ok(Answer::Closed { partner: partner.unwrap_or_default(), reason })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{extract::{Path, RawQuery}, http::{HeaderMap, StatusCode}, routing::get, Router};
    use logisticos_auth::internal;

    use super::*;

    /// A carrier that answers every question with `status` and `body`, after `delay`,
    /// and records the path id, query and secret it was asked with.
    async fn carrier(status: StatusCode, body: &'static str, delay: Duration) -> (String, Asked) {
        let asked = Asked::default();
        let seen = asked.clone();
        let app = Router::new().route(
            "/v1/internal/carriers/:carrier_id/services/last_mile",
            get(move |Path(carrier): Path<Uuid>, RawQuery(query): RawQuery, headers: HeaderMap| {
                let seen = seen.clone();
                async move {
                    let secret = headers.get(internal::HEADER).and_then(|v| v.to_str().ok()).map(str::to_owned);
                    seen.lock().unwrap().push((carrier, query.unwrap_or_default(), secret.unwrap_or_default()));
                    tokio::time::sleep(delay).await;
                    (status, body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}/"), asked)
    }

    type Asked = Arc<Mutex<Vec<(Uuid, String, String)>>>;

    async fn ask(url: &str) -> anyhow::Result<Answer> {
        CarrierPartnerCheck::new(url.to_owned(), "s3cret".to_owned())?
            .last_mile(Uuid::new_v4(), Uuid::new_v4())
            .await
    }

    #[tokio::test]
    async fn carrier_is_asked_about_the_tenants_partner_with_the_internal_secret() {
        let (url, asked) = carrier(StatusCode::OK, r#"{"open":true,"reason":null,"partner":"Sample Partner"}"#, Duration::ZERO).await;
        let (tenant, partner) = (Uuid::new_v4(), Uuid::new_v4());
        let check = CarrierPartnerCheck::new(url, "s3cret".into()).expect("client");
        assert_eq!(check.last_mile(tenant, partner).await.expect("answer"), Answer::Open);
        assert_eq!(*asked.lock().unwrap(), [(partner, format!("tenant_id={tenant}"), "s3cret".to_owned())]);
    }

    #[tokio::test]
    async fn a_closed_partner_comes_with_its_name_and_reason() {
        let (url, _) = carrier(StatusCode::OK, r#"{"open":false,"reason":"proof_expired","partner":"Sample Partner"}"#, Duration::ZERO).await;
        assert_eq!(
            ask(&url).await.expect("answer"),
            Answer::Closed { partner: "Sample Partner".into(), reason: "proof_expired".into() },
        );
    }

    #[tokio::test]
    async fn a_partner_carrier_cannot_name_is_still_an_answer() {
        for body in [
            r#"{"open":false,"reason":"unknown_partner","partner":null}"#,
            r#"{"open":false,"reason":"unknown_partner"}"#,
        ] {
            let (url, _) = carrier(StatusCode::OK, body, Duration::ZERO).await;
            assert_eq!(
                ask(&url).await.expect("answer"),
                Answer::Closed { partner: String::new(), reason: "unknown_partner".into() },
                "{body}",
            );
        }
    }

    #[tokio::test]
    async fn anything_but_a_readable_200_means_carrier_cannot_be_asked() {
        let open = r#"{"open":true,"reason":null,"partner":"P"}"#;
        for (status, body) in [
            (StatusCode::CREATED, open),
            (StatusCode::NOT_FOUND, open),
            (StatusCode::INTERNAL_SERVER_ERROR, open),
            (StatusCode::OK, "<html>"),
            (StatusCode::OK, r#"{"partner":"P"}"#),
            (StatusCode::OK, r#"{"open":false,"reason":null,"partner":"P"}"#),
        ] {
            let (url, _) = carrier(status, body, Duration::ZERO).await;
            assert!(ask(&url).await.is_err(), "{status} {body}");
        }
        assert!(ask("").await.is_err(), "no address");
        assert!(ask("http://127.0.0.1:1").await.is_err(), "nothing listening");
    }

    #[tokio::test]
    async fn a_silent_carrier_is_given_up_on_after_three_seconds() {
        let (url, _) = carrier(StatusCode::OK, r#"{"open":true,"reason":null,"partner":"P"}"#, Duration::from_secs(20)).await;
        let started = std::time::Instant::now();
        assert!(ask(&url).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }
}
