//! What other services say about a shipment before it may travel: is it paid,
//! was it picked up, and how many boxes does it have.

use std::time::Duration;

use anyhow::{ensure, Context};
use reqwest::{Response, StatusCode};
use serde::Deserialize;
use uuid::Uuid;

/// The ids travel in the web address, which has a length limit.
const PER_CALL: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where to ask. An empty address skips that check, for environments that do
/// not run the service.
#[derive(Clone, Default)]
pub struct Gates {
    pub payments_url: String,
    pub pod_url: String,
    pub order_intake_url: String,
}

#[derive(Deserialize)]
struct Clearances {
    clearances: Vec<Clearance>,
}

#[derive(Deserialize)]
struct Clearance {
    shipment_id: Uuid,
    is_cleared: bool,
}

#[derive(Deserialize)]
struct Pickups {
    statuses: Vec<Pickup>,
}

#[derive(Deserialize)]
struct Pickup {
    shipment_id: Uuid,
    has_completed_pop: bool,
}

#[derive(Deserialize)]
struct Dims {
    dims: Vec<Dim>,
}

#[derive(Deserialize)]
struct Dim {
    shipment_id: Uuid,
    /// Absent from an order-intake older than this field.
    #[serde(default)]
    piece_count: Option<i16>,
}

impl Gates {
    /// The checks that are skipped because their service has no address.
    pub fn off(&self) -> Vec<&'static str> {
        [
            (&self.order_intake_url, "box count"),
            (&self.payments_url, "unpaid invoice"),
            (&self.pod_url, "proof of pickup"),
        ]
        .into_iter()
        .filter(|(url, _)| url.is_empty())
        .map(|(_, check)| check)
        .collect()
    }

    /// The shipments among `shipments` with an unpaid invoice. An answer that
    /// leaves one out is an error: silence is not payment.
    pub async fn unpaid(&self, shipments: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        if self.payments_url.is_empty() {
            return Ok(vec![]);
        }
        let mut unpaid = vec![];
        for group in shipments.chunks(PER_CALL) {
            let url = format!("{}/v1/internal/billing-clearance?{}", self.payments_url, query(group));
            let answer: Clearances = read(ask(&url).await?, "payments billing-clearance").await?;
            ensure!(
                group.iter().all(|id| answer.clearances.iter().any(|c| c.shipment_id == *id)),
                "payments billing-clearance left out a shipment"
            );
            unpaid.extend(answer.clearances.iter().filter(|c| !c.is_cleared).map(|c| c.shipment_id));
        }
        Ok(unpaid)
    }

    /// The shipments among `shipments` without a completed proof of pickup.
    pub async fn missing_pickup(&self, tenant: Uuid, shipments: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        if self.pod_url.is_empty() {
            return Ok(vec![]);
        }
        let mut missing = vec![];
        for group in shipments.chunks(PER_CALL) {
            let url = format!("{}/v1/internal/pop-status?tenant_id={tenant}&{}", self.pod_url, query(group));
            let response = ask(&url).await?;
            // A pod image from before proof of pickup has no such route. Letting
            // the load through beats stopping every container.
            if response.status() == StatusCode::NOT_FOUND {
                tracing::warn!("pod has no pop-status route; proof of pickup is not checked");
                return Ok(vec![]);
            }
            let answer: Pickups = read(response, "pod pop-status").await?;
            ensure!(
                group.iter().all(|id| answer.statuses.iter().any(|s| s.shipment_id == *id)),
                "pod pop-status left out a shipment"
            );
            missing.extend(answer.statuses.iter().filter(|s| !s.has_completed_pop).map(|s| s.shipment_id));
        }
        Ok(missing)
    }

    /// How many boxes the shipment was booked with. `None` when order-intake
    /// does not say.
    pub async fn box_count(&self, shipment: Uuid) -> anyhow::Result<Option<i16>> {
        if self.order_intake_url.is_empty() {
            return Ok(None);
        }
        let url = format!("{}/v1/internal/shipments/dims?{}", self.order_intake_url, query(&[shipment]));
        let answer: Dims = read(ask(&url).await?, "order-intake shipment dims").await?;
        Ok(answer.dims.into_iter().find(|d| d.shipment_id == shipment).and_then(|d| d.piece_count))
    }
}

fn query(shipments: &[Uuid]) -> String {
    shipments.iter().map(|id| format!("shipment_ids={id}")).collect::<Vec<_>>().join("&")
}

async fn ask(url: &str) -> anyhow::Result<Response> {
    Ok(reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()?
        .get(url)
        .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
        .send()
        .await?)
}

async fn read<T: serde::de::DeserializeOwned>(response: Response, what: &str) -> anyhow::Result<T> {
    let status = response.status();
    ensure!(status.is_success(), "{what} returned HTTP {status}");
    response.json().await.with_context(|| format!("{what} sent an answer that cannot be read"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::RawQuery, http::StatusCode, routing::get, Json, Router};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    /// Answers `path` with whatever `reply` makes of the asked-for ids, and
    /// records how many ids each call carried.
    async fn service<F>(path: &'static str, reply: F) -> (String, Arc<Mutex<Vec<usize>>>)
    where
        F: Fn(Vec<Uuid>) -> (StatusCode, Value) + Clone + Send + Sync + 'static,
    {
        let calls = Arc::new(Mutex::new(vec![]));
        let seen = calls.clone();
        let app = Router::new().route(path, get(move |RawQuery(q): RawQuery| {
            let ids: Vec<Uuid> = q.unwrap_or_default().split('&')
                .filter_map(|p| p.strip_prefix("shipment_ids="))
                .map(|id| id.parse().unwrap())
                .collect();
            seen.lock().unwrap().push(ids.len());
            let (status, body) = reply(ids);
            async move { (status, Json(body)) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, calls)
    }

    const PAYMENTS: &str = "/v1/internal/billing-clearance";
    const POD: &str = "/v1/internal/pop-status";
    const ORDERS: &str = "/v1/internal/shipments/dims";

    #[tokio::test]
    async fn asks_in_groups_of_100() {
        let ids: Vec<Uuid> = (0..250).map(|_| Uuid::new_v4()).collect();
        let owing = ids[249];
        let (payments_url, calls) = service(PAYMENTS, move |ids| {
            let clearances: Vec<Value> = ids.iter()
                .map(|id| json!({"shipment_id": id, "is_cleared": *id != owing, "unpaid_invoice_ids": []}))
                .collect();
            (StatusCode::OK, json!({"clearances": clearances, "all_cleared": !ids.contains(&owing)}))
        }).await;
        let gates = Gates { payments_url, ..Gates::default() };
        assert_eq!(gates.unpaid(&ids).await.unwrap(), vec![owing]);
        assert_eq!(*calls.lock().unwrap(), vec![100, 100, 50]);
    }

    #[tokio::test]
    async fn a_failing_payments_service_is_an_error() {
        for (status, body) in [(StatusCode::INTERNAL_SERVER_ERROR, json!({})), (StatusCode::OK, json!({}))] {
            let (payments_url, _) = service(PAYMENTS, move |_| (status, body.clone())).await;
            let gates = Gates { payments_url, ..Gates::default() };
            assert!(gates.unpaid(&[Uuid::new_v4()]).await.is_err(), "{status}");
        }
    }

    #[tokio::test]
    async fn a_shipment_payments_does_not_mention_is_an_error() {
        let (payments_url, _) = service(PAYMENTS, |_| (StatusCode::OK, json!({"clearances": [], "all_cleared": true}))).await;
        let gates = Gates { payments_url, ..Gates::default() };
        assert!(gates.unpaid(&[Uuid::new_v4()]).await.is_err());
    }

    #[tokio::test]
    async fn names_the_shipments_without_a_pickup() {
        let (done, not_done) = (Uuid::new_v4(), Uuid::new_v4());
        let (pod_url, _) = service(POD, move |ids| {
            let statuses: Vec<Value> = ids.iter()
                .map(|id| json!({"shipment_id": id, "has_completed_pop": *id == done}))
                .collect();
            (StatusCode::OK, json!({"statuses": statuses, "all_completed": false}))
        }).await;
        let gates = Gates { pod_url, ..Gates::default() };
        assert_eq!(gates.missing_pickup(Uuid::new_v4(), &[done, not_done]).await.unwrap(), vec![not_done]);
    }

    #[tokio::test]
    async fn an_old_order_intake_gives_no_count() {
        let (order_intake_url, _) = service(ORDERS, |ids| {
            (StatusCode::OK, json!({"dims": [{"shipment_id": ids[0], "weight_g": 1000}]}))
        }).await;
        let gates = Gates { order_intake_url, ..Gates::default() };
        assert_eq!(gates.box_count(Uuid::new_v4()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn reads_the_box_count() {
        let (order_intake_url, _) = service(ORDERS, |ids| {
            (StatusCode::OK, json!({"dims": [{"shipment_id": ids[0], "piece_count": 3}]}))
        }).await;
        let gates = Gates { order_intake_url, ..Gates::default() };
        assert_eq!(gates.box_count(Uuid::new_v4()).await.unwrap(), Some(3));
    }

    #[tokio::test]
    async fn no_address_means_no_check() {
        let gates = Gates::default();
        let id = [Uuid::new_v4()];
        assert_eq!(gates.unpaid(&id).await.unwrap(), Vec::<Uuid>::new());
        assert_eq!(gates.missing_pickup(id[0], &id).await.unwrap(), Vec::<Uuid>::new());
    }
}
