//! HTTP client for carrier's mesh-internal itemised-quote endpoint.
//!
//! No JWT is attached: carrier mounts `/v1/internal/quote-breakdown` outside its
//! auth layer and Istio mTLS asserts the caller. This exists so a consumer can be
//! priced off a carrier rate card without holding `marketplace:book` — a
//! permission libs/auth has a test asserting the `customer` role must not have.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::value_objects::box_offer::{
    BoxOfferQuery, BoxOffers, BoxPricer, BoxPricerError, BoxSizes, PackingOffers, PackingQuery,
};

pub struct CarrierClient {
    base_url: String,
    http: reqwest::Client,
}

impl CarrierClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("carrier HTTP client");
        Self { base_url: base_url.into(), http }
    }
}

#[derive(Serialize)]
struct QuoteBreakdownRequest {
    tenant_id: Uuid,
    distance_km: f32,
    billable_kg: f32,
}

/// Mirrors carrier's `QuoteBreakdown`. The three rows sum to `total_cents` on the
/// far side; `get_quote` re-checks that rather than trusting it.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct Breakdown {
    pub base_cents: i64,
    pub distance_cents: i64,
    pub weight_cents: i64,
    pub total_cents: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CarrierQuoteBreakdown {
    pub listing_id: Uuid,
    pub carrier_id: Uuid,
    pub size_class: String,
    pub vehicle_label: String,
    pub breakdown: Breakdown,
    pub per_km_cents: i64,
    pub per_kg_cents: i64,
}

#[async_trait::async_trait]
impl BoxPricer for CarrierClient {
    async fn offers(&self, query: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError> {
        let url = self.internal("box-offers");
        self.answer("box offers", self.http.post(url).json(query), false).await
    }

    async fn packing_offers(&self, query: &PackingQuery) -> Result<PackingOffers, BoxPricerError> {
        let url = self.internal("packing-offers");
        self.answer("packing offers", self.http.post(url).json(query), false).await
    }

    async fn box_sizes(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        rate_version: Option<i32>,
        placed_order: bool,
    ) -> Result<BoxSizes, BoxPricerError> {
        let mut url = self.internal(&format!(
            "carriers/{carrier_id}/box-sizes?tenant_id={tenant_id}&placed_order={placed_order}"
        ));
        if let Some(version) = rate_version {
            url.push_str(&format!("&rate_version={version}"));
        }
        // Carrier's 404 here: no card for this partner, or it is closed to new work.
        self.answer("box sizes", self.http.get(url), true).await
    }
}

impl CarrierClient {
    fn internal(&self, path: &str) -> String {
        format!("{}/v1/internal/{path}", self.base_url.trim_end_matches('/'))
    }

    async fn answer<T: serde::de::DeserializeOwned>(
        &self,
        what: &str,
        request: reqwest::RequestBuilder,
        gone_on_404: bool,
    ) -> Result<T, BoxPricerError> {
        let unavailable = |why: String| BoxPricerError::Unavailable(why);
        let resp = request
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .send()
            .await
            .map_err(|e| unavailable(format!("carrier {what} request failed: {e}")))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            return Err(BoxPricerError::Invalid(resp.text().await.unwrap_or_default()));
        }
        if gone_on_404 && status == reqwest::StatusCode::NOT_FOUND {
            return Err(BoxPricerError::Gone);
        }
        if !status.is_success() {
            return Err(unavailable(format!("carrier {what} returned {status}")));
        }
        resp.json()
            .await
            .map_err(|e| unavailable(format!("carrier {what} response did not parse: {e}")))
    }
}

impl CarrierClient {
    pub async fn quote_breakdown(
        &self,
        tenant_id: Uuid,
        distance_km: f32,
        billable_kg: f32,
    ) -> Result<CarrierQuoteBreakdown, String> {
        let url = format!(
            "{}/v1/internal/quote-breakdown",
            self.base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .json(&QuoteBreakdownRequest { tenant_id, distance_km, billable_kg })
            .send()
            .await
            .map_err(|e| format!("carrier quote request failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("carrier quote returned {status}: {body}"));
        }

        resp.json::<CarrierQuoteBreakdown>()
            .await
            .map_err(|e| format!("carrier quote response did not parse: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn the_box_sizes_question_always_says_whether_the_order_was_placed() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
            seen.lock().unwrap().push(uri.query().unwrap_or_default().to_owned());
            axum::Json(serde_json::json!({ "sizes": [] }))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = CarrierClient::new(format!("http://{}", listener.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let tenant = Uuid::new_v4();
        client.box_sizes(tenant, Uuid::new_v4(), Some(3), true).await.unwrap();
        client.box_sizes(tenant, Uuid::new_v4(), None, false).await.unwrap();

        assert_eq!(
            *asked.lock().unwrap(),
            [
                format!("tenant_id={tenant}&placed_order=true&rate_version=3"),
                format!("tenant_id={tenant}&placed_order=false"),
            ]
        );
    }

    #[tokio::test]
    async fn only_a_missing_box_sizes_answer_means_the_partner_is_gone() {
        let app = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
            if uri.query().is_some_and(|q| q.contains("rate_version=5")) {
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            } else {
                axum::http::StatusCode::NOT_FOUND
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = CarrierClient::new(format!("http://{}", listener.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (tenant, partner) = (Uuid::new_v4(), Uuid::new_v4());
        let missing = client.box_sizes(tenant, partner, Some(3), false).await;
        assert!(matches!(missing, Err(BoxPricerError::Gone)), "{missing:?}");
        let broken = client.box_sizes(tenant, partner, Some(5), false).await;
        assert!(matches!(broken, Err(BoxPricerError::Unavailable(_))), "{broken:?}");
        let query = PackingQuery {
            tenant_id: tenant,
            currency: "PHP".into(),
            carrier_id: None,
            from: crate::domain::value_objects::box_offer::OfferFrom { country_code: "AE".into(), city: None },
        };
        let offers = client.packing_offers(&query).await;
        assert!(matches!(offers, Err(BoxPricerError::Unavailable(_))), "{offers:?}");
    }
}
