//! A carrier's `api_endpoint` is typed in by a tenant: it must only ever reach
//! the public internet.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::{http::header, http::StatusCode, routing::any, Router};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use logisticos_carrier::application::services::{CarrierService, UpdateCarrierCommand};
use logisticos_carrier::domain::entities::{Carrier, CarrierId, SlaCommitment, SlaRecord, ZoneSlaRow};
use logisticos_carrier::domain::repositories::{BreachReasonRow, CarrierRepository, SlaRecordRepository};
use logisticos_carrier::infrastructure::external::{CarrierShipmentNotification, ExternalCarrierClient};
use logisticos_carrier::infrastructure::messaging::CarrierPublisher;
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_outbound::OutboundClient;
use logisticos_types::TenantId;

/// One stored carrier.
struct One(Mutex<Carrier>);

#[async_trait]
impl CarrierRepository for One {
    async fn find_by_id(&self, _: &CarrierId) -> anyhow::Result<Option<Carrier>> {
        Ok(Some(self.0.lock().unwrap().clone()))
    }
    async fn find_by_code(&self, _: &TenantId, _: &str) -> anyhow::Result<Option<Carrier>> { Ok(None) }
    async fn contact_email_in_use(&self, _: &TenantId, _: &str, _: Option<&CarrierId>) -> anyhow::Result<bool> { Ok(false) }
    async fn list(&self, _: &TenantId, _: i64, _: i64) -> anyhow::Result<Vec<Carrier>> { Ok(vec![]) }
    async fn list_active(&self, _: &TenantId) -> anyhow::Result<Vec<Carrier>> { Ok(vec![]) }
    async fn save(&self, c: &Carrier) -> anyhow::Result<()> {
        *self.0.lock().unwrap() = c.clone();
        Ok(())
    }
}

struct NoSla;

#[async_trait]
impl SlaRecordRepository for NoSla {
    async fn create(&self, _: &SlaRecord) -> anyhow::Result<()> { Ok(()) }
    async fn find_for_tenant(&self, _: Uuid, _: Uuid) -> anyhow::Result<Option<SlaRecord>> { Ok(None) }
    async fn find_by_shipment(&self, _: Uuid) -> anyhow::Result<Option<SlaRecord>> { Ok(None) }
    async fn save_outcome(&self, _: &SlaRecord) -> anyhow::Result<()> { Ok(()) }
    async fn list_by_carrier(&self, _: Uuid, _: i64, _: i64) -> anyhow::Result<Vec<SlaRecord>> { Ok(vec![]) }
    async fn breach_reasons(&self, _: Uuid, _: DateTime<Utc>, _: DateTime<Utc>) -> anyhow::Result<Vec<BreachReasonRow>> { Ok(vec![]) }
    async fn zone_summary(&self, _: Uuid, _: DateTime<Utc>, _: DateTime<Utc>) -> anyhow::Result<Vec<ZoneSlaRow>> { Ok(vec![]) }
}

fn service(stored: Option<&str>) -> (CarrierService, Arc<One>) {
    let mut carrier = Carrier::new(
        TenantId::from_uuid(Uuid::new_v4()),
        "Acme".into(),
        "ACME".into(),
        "ops@acme.test".into(),
        SlaCommitment::default(),
    );
    carrier.api_endpoint = stored.map(str::to_owned);
    let repo = Arc::new(One(Mutex::new(carrier)));
    // Updates publish nothing, so no broker is needed.
    let producer = Arc::new(KafkaProducer::new("127.0.0.1:1").expect("producer"));
    let svc = CarrierService::new(
        repo.clone(),
        Arc::new(NoSla),
        Arc::new(CarrierPublisher::new(producer)),
        Arc::new(ExternalCarrierClient::new(None).expect("client")),
    );
    (svc, repo)
}

fn change(api_endpoint: Option<&str>, contact_phone: Option<&str>) -> UpdateCarrierCommand {
    UpdateCarrierCommand {
        name: None,
        contact_email: None,
        contact_phone: contact_phone.map(str::to_owned),
        api_endpoint: api_endpoint.map(str::to_owned),
        sla: None,
        rate_cards: None,
        compliance_status: None,
    }
}

#[tokio::test]
async fn a_bad_endpoint_is_refused_and_nothing_is_saved() {
    let (svc, repo) = service(Some("https://carrier.example.com/hook"));
    for url in ["http://127.0.0.1/", "http://identity:8001/", "carrier.example.com", "ftp://example.com/"] {
        let refused = svc.update(Uuid::new_v4(), change(Some(url), Some("123"))).await;
        assert!(matches!(refused, Err(AppError::Validation(_))), "{url}: {refused:?}");
    }
    let stored = repo.0.lock().unwrap();
    assert_eq!(stored.api_endpoint.as_deref(), Some("https://carrier.example.com/hook"));
    assert_eq!(stored.contact_phone, None);
}

#[tokio::test]
async fn a_stored_bad_endpoint_does_not_block_other_changes() {
    let (svc, repo) = service(Some("http://localhost:9/hook"));

    svc.update(Uuid::new_v4(), change(None, Some("1"))).await.expect("endpoint not given");
    svc.update(Uuid::new_v4(), change(Some("http://localhost:9/hook"), Some("2")))
        .await
        .expect("endpoint unchanged");

    assert_eq!(repo.0.lock().unwrap().contact_phone.as_deref(), Some("2"));
}

#[tokio::test]
async fn a_public_endpoint_is_saved_and_an_empty_one_clears_it() {
    let (svc, repo) = service(None);

    svc.update(Uuid::new_v4(), change(Some("https://carrier.example.com/hook"), None))
        .await
        .expect("public endpoint");
    assert_eq!(repo.0.lock().unwrap().api_endpoint.as_deref(), Some("https://carrier.example.com/hook"));

    svc.update(Uuid::new_v4(), change(Some(""), None)).await.expect("clear");
    assert_eq!(repo.0.lock().unwrap().api_endpoint, None);
}

#[tokio::test]
async fn an_empty_phone_clears_it_and_a_missing_one_keeps_it() {
    let (svc, repo) = service(None);
    let id = repo.0.lock().unwrap().id.inner();
    let phone = || repo.0.lock().unwrap().contact_phone.clone();

    svc.update(id, change(None, Some(" +971500000001 "))).await.expect("set");
    assert_eq!(phone().as_deref(), Some("+971500000001"));
    svc.update(id, change(None, None)).await.expect("not sent");
    assert_eq!(phone().as_deref(), Some("+971500000001"));
    svc.update(id, change(None, Some("  "))).await.expect("cleared");
    assert_eq!(phone(), None);
}

/// A local carrier system answering `status`, counting what reaches it.
async fn carrier_system(status: u16, location: Option<String>, body: String) -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(any(move |headers: axum::http::HeaderMap| {
        // Only requests that say who they are from are counted.
        if headers.get(header::USER_AGENT).is_some_and(|a| a == "LogisticOS-CarrierWebhook/1.0") {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let (location, body) = (location.clone(), body.clone());
        async move {
            let mut out = axum::http::HeaderMap::new();
            if let Some(l) = location {
                out.insert(header::LOCATION, l.parse().unwrap());
            }
            (StatusCode::from_u16(status).unwrap(), out, body)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, hits)
}

fn allocation() -> CarrierShipmentNotification {
    CarrierShipmentNotification {
        event: "shipment.allocated",
        shipment_id: "s".into(),
        awb: String::new(),
        service_type: "standard".into(),
        zone: "z".into(),
        promised_by: String::new(),
        pickup_address: None,
        dropoff_address: None,
        weight_kg: None,
    }
}

fn allowing(addr: SocketAddr) -> ExternalCarrierClient {
    let http = OutboundClient::allowing(Duration::from_secs(5), addr).expect("client");
    ExternalCarrierClient::with_client(http, None)
}

#[tokio::test]
async fn a_local_address_is_not_called() {
    let (addr, hits) = carrier_system(200, None, String::new()).await;
    let client = ExternalCarrierClient::new(None).expect("client");

    let url = format!("http://{addr}/");
    assert!(client.post_event(&url, &allocation()).await.is_err());
    client.notify_shipment_allocated(&url, &allocation()).await;

    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failed_push_is_retried_once_but_a_refused_one_is_not() {
    let (failing, failing_hits) = carrier_system(500, None, String::new()).await;
    allowing(failing)
        .notify_shipment_allocated(&format!("http://{failing}/"), &allocation())
        .await;
    assert_eq!(failing_hits.load(Ordering::SeqCst), 2);

    let (inside, inside_hits) = carrier_system(200, None, String::new()).await;
    let (addr, hits) = carrier_system(307, Some(format!("http://{inside}/")), String::new()).await;
    allowing(addr)
        .notify_shipment_allocated(&format!("http://{addr}/"), &allocation())
        .await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(inside_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_error_body_is_capped() {
    let (addr, _) = carrier_system(500, None, "~".repeat(10_000)).await;

    let err = allowing(addr).post_event(&format!("http://{addr}/"), &allocation()).await.unwrap_err();

    assert_eq!(err.to_string().matches('~').count(), 500, "{err}");
}
