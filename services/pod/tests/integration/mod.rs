use std::sync::{Arc, Mutex};
use std::collections::HashMap;
use async_trait::async_trait;
use axum::{body::Body, http::{header, Method, Request, StatusCode}, Router};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;
use logisticos_auth::{claims::Claims, jwt::JwtService};

use logisticos_pod::{
    api::http::{router, AppState},
    application::services::PodService,
    domain::{
        entities::{OtpCode, PodPhoto, PodStatus, PopStatus, ProofOfDelivery, ProofOfPickup},
        repositories::{
            BoxPriceAnswer, BoxPriceRequest, BoxPricing, OtpRepository, PickupDue, PickupRepository, PodRepository,
            ShipmentBillingContext,
            ShipmentBillingContextSource, TelemetryEntry, TelemetryRepository,
        },
        value_objects::delivery_pin::DeliveryPinPolicy,
    },
    infrastructure::external::{
        sms::SmsAdapter,
        storage::{PresignedUpload, StorageAdapter},
    },
};
use logisticos_pod::domain::events::OutboxEvent;

const JWT_SECRET: &str = "test-secret-key-for-logisticos-testing";
/// The recipient phone order-intake holds on every booking in this suite.
const BOOKING_PHONE: &str = "+639171234567";

// ─────────────────────────────────────────────────────────────────────────────
// Mock repositories
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
struct InMemoryPodRepo {
    store: Arc<Mutex<HashMap<Uuid, ProofOfDelivery>>>,
}

#[async_trait]
impl PodRepository for InMemoryPodRepo {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfDelivery>> {
        Ok(self.store.lock().unwrap().get(&id).filter(|p| p.tenant_id == tenant_id).cloned())
    }
    async fn find_by_shipment(&self, tenant_id: Uuid, sid: Uuid) -> anyhow::Result<Option<ProofOfDelivery>> {
        Ok(self.store.lock().unwrap().values()
            .find(|p| p.tenant_id == tenant_id && p.shipment_id == sid).cloned())
    }
    async fn save_submitted(&self, pod: &ProofOfDelivery, _event: &OutboxEvent) -> anyhow::Result<bool> {
        self.save(pod).await?;
        Ok(true)
    }
    async fn replace_draft(&self, draft: Uuid, pod: &ProofOfDelivery) -> anyhow::Result<()> {
        self.store.lock().unwrap().remove(&draft);
        self.save(pod).await
    }
    async fn save(&self, pod: &ProofOfDelivery) -> anyhow::Result<()> {
        self.store.lock().unwrap().insert(pod.id, pod.clone());
        Ok(())
    }
}

#[derive(Default, Clone)]
struct InMemoryOtpRepo {
    store: Arc<Mutex<HashMap<Uuid, OtpCode>>>,
}

#[async_trait]
impl OtpRepository for InMemoryOtpRepo {
    async fn find_active_by_shipment(&self, sid: Uuid, tenant_id: Uuid) -> anyhow::Result<Option<OtpCode>> {
        let now = chrono::Utc::now();
        Ok(self.store.lock().unwrap().values()
            .filter(|o| o.tenant_id == tenant_id && o.shipment_id == sid && !o.is_used && o.expires_at > now)
            .max_by_key(|o| o.created_at)
            .cloned())
    }
    async fn save(&self, otp: &OtpCode) -> anyhow::Result<()> {
        self.store.lock().unwrap().insert(otp.id, otp.clone());
        Ok(())
    }
    async fn claim_attempt(&self, id: Uuid, max_attempts: i32) -> anyhow::Result<Option<i32>> {
        let mut store = self.store.lock().unwrap();
        Ok(store.get_mut(&id).and_then(|o| {
            (o.failed_attempts < max_attempts).then(|| {
                o.failed_attempts += 1;
                o.failed_attempts
            })
        }))
    }
    async fn release_attempt(&self, id: Uuid) -> anyhow::Result<()> {
        if let Some(o) = self.store.lock().unwrap().get_mut(&id) {
            o.failed_attempts = (o.failed_attempts - 1).max(0);
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
struct InMemoryPickupRepo {
    store: Arc<Mutex<HashMap<Uuid, ProofOfPickup>>>,
}

#[async_trait]
impl PickupRepository for InMemoryPickupRepo {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        Ok(self.store.lock().unwrap().get(&id).filter(|p| p.tenant_id == tenant_id).cloned())
    }
    async fn find_by_shipment(&self, tenant_id: Uuid, sid: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        Ok(self.store.lock().unwrap().values()
            .find(|p| p.tenant_id == tenant_id && p.shipment_id == sid).cloned())
    }
    async fn find_completed_by_shipment(&self, tenant_id: Uuid, sid: Uuid) -> anyhow::Result<Option<ProofOfPickup>> {
        Ok(self.store.lock().unwrap().values()
            .find(|p| p.tenant_id == tenant_id && p.shipment_id == sid && p.status == PopStatus::Submitted)
            .cloned())
    }
    async fn save_submitted(&self, pop: &ProofOfPickup, _event: &OutboxEvent) -> anyhow::Result<bool> {
        self.save(pop).await?;
        Ok(true)
    }
    async fn save(&self, pop: &ProofOfPickup) -> anyhow::Result<()> {
        self.store.lock().unwrap().insert(pop.id, pop.clone());
        Ok(())
    }
}

#[derive(Default, Clone)]
struct InMemoryTelemetry {
    entries: Arc<Mutex<Vec<TelemetryEntry>>>,
}

#[async_trait]
impl TelemetryRepository for InMemoryTelemetry {
    async fn append(&self, entry: TelemetryEntry) -> anyhow::Result<()> {
        self.entries.lock().unwrap().push(entry);
        Ok(())
    }
    async fn list_for_shipment(&self, tenant_id: Uuid, shipment_id: Uuid, limit: u32) -> anyhow::Result<Vec<TelemetryEntry>> {
        Ok(self.entries.lock().unwrap().iter()
            .filter(|e| e.tenant_id == tenant_id && e.shipment_id == shipment_id)
            .take(limit as usize).cloned().collect())
    }
}

/// order-intake's answer: every shipment is the caller's, with a recipient phone.
#[derive(Default, Clone)]
struct BookingSource {
    /// Set: a packing delivery with this to collect, in AED.
    packing: Option<i64>,
    /// Set: what a box pickup has to collect.
    box_due: Arc<Mutex<Option<i64>>>,
    /// The customer paid by card.
    card: bool,
    down: Arc<Mutex<bool>>,
}

#[async_trait]
impl ShipmentBillingContextSource for BookingSource {
    async fn fetch(&self, _tenant_id: Uuid, _shipment_id: Uuid) -> anyhow::Result<ShipmentBillingContext> {
        if *self.down.lock().unwrap() {
            anyhow::bail!("order-intake unreachable");
        }
        let due = self.packing.or(*self.box_due.lock().unwrap()).map(|cents| PickupDue {
            cents,
            currency: "AED".into(),
            paid_online: self.card && cents == 0,
        });
        Ok(ShipmentBillingContext {
            service_code:         if self.packing.is_some() { "packing_delivery" } else { "standard" }.into(),
            declared_value_cents: None,
            customer_phone:       Some(BOOKING_PHONE.into()),
            merchant_id: None,
            due,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Mock adapters
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
struct MockStorage {
    upload_urls: Arc<Mutex<Vec<String>>>,
    /// Set: nothing was ever uploaded.
    empty: Arc<Mutex<bool>>,
    unreachable: Arc<Mutex<bool>>,
}

#[async_trait]
impl StorageAdapter for MockStorage {
    async fn presign_upload(&self, key: &str, _ct: &str, _ttl: u32) -> anyhow::Result<PresignedUpload> {
        let url = format!("https://s3.test/{}", key);
        self.upload_urls.lock().unwrap().push(url.clone());
        Ok(PresignedUpload { url, headers: Default::default() })
    }
    async fn presign_download(&self, key: &str, _ttl: u32) -> anyhow::Result<String> {
        Ok(format!("https://s3.test/dl/{}", key))
    }
    async fn object_exists(&self, _key: &str) -> anyhow::Result<bool> {
        if *self.unreachable.lock().unwrap() {
            anyhow::bail!("storage unreachable");
        }
        Ok(!*self.empty.lock().unwrap())
    }
    async fn delete(&self, _key: &str) -> anyhow::Result<()> { Ok(()) }
}

#[derive(Default, Clone)]
struct MockSms {
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

#[async_trait]
impl SmsAdapter for MockSms {
    async fn send(&self, to: &str, body: &str) -> anyhow::Result<()> {
        self.sent.lock().unwrap().push((to.into(), body.into()));
        Ok(())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// App builder
// ─────────────────────────────────────────────────────────────────────────────

/// driver-ops stand-in: the driver holds the job.
struct Holds;

#[async_trait]
impl logisticos_pod::domain::repositories::JobHolderSource for Holds {
    async fn holds(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _driver_id: Uuid,
        _leg: logisticos_pod::domain::repositories::JobLeg,
        _task_id: Option<Uuid>,
    ) -> anyhow::Result<bool> {
        Ok(true)
    }
}

struct TestHarness {
    pod_repo:  InMemoryPodRepo,
    otp_repo:  InMemoryOtpRepo,
    storage:   MockStorage,
    sms:       MockSms,
    tenant_id: Uuid,
    driver_id: Uuid,
    /// Delivery-PIN policy under test. The default makes the PIN mandatory at
    /// submit; most tests here exercise the evidence rules and switch it off.
    pin_policy: DeliveryPinPolicy,
    booking: BookingSource,
    pricing: Pricing,
}

impl TestHarness {
    fn new() -> Self {
        Self {
            pod_repo:  Default::default(),
            otp_repo:  Default::default(),
            storage:   Default::default(),
            sms:       Default::default(),
            tenant_id: Uuid::new_v4(),
            driver_id: Uuid::new_v4(),
            pin_policy: DeliveryPinPolicy { required: false, ..Default::default() },
            booking:   Default::default(),
            pricing:   Default::default(),
        }
    }

    fn with_pin_required(mut self) -> Self {
        self.pin_policy = DeliveryPinPolicy::default();
        self
    }

    fn build_app(&self) -> Router { self.build_app_with(InMemoryPickupRepo::default()) }

    fn build_app_with(&self, pickups: InMemoryPickupRepo) -> Router {
        let svc = Arc::new(PodService::new(
            Arc::new(self.pod_repo.clone()),
            Arc::new(self.otp_repo.clone()),
            Arc::new(pickups),
            Arc::new(InMemoryTelemetry::default()),
            Arc::new(self.storage.clone()),
            Arc::new(self.storage.clone()),
            Arc::new(self.sms.clone()),
            Some(Arc::new(self.booking.clone())),
            self.pin_policy.clone(),
        )
        .with_box_pricing(Some(Arc::new(self.pricing.clone())))
        .requiring_box_payment(true)
        .checking_job_holder(Some(Arc::new(Holds)), Default::default()));
        let jwt_svc = Arc::new(JwtService::new(JWT_SECRET, 3600, 86400));
        let state = Arc::new(AppState { pod_service: svc, jwt: jwt_svc });
        // `router` mounts `require_auth` over the /v1 routes itself, as bootstrap uses it.
        router(state)
    }

    fn make_jwt_as(&self, user_id: Uuid, roles: &[&str]) -> String {
        let svc = JwtService::new(JWT_SECRET, 3600, 86400);
        let claims = Claims::new(
            user_id,
            self.tenant_id,
            "test".into(),
            "starter".into(),
            "driver@example.com".into(),
            roles.iter().map(|r| r.to_string()).collect(),
            vec!["pod:write".into(), "pod:read".into()],
            3600,
        );
        svc.issue_access_token(claims).unwrap()
    }

    fn make_jwt(&self) -> String { self.make_jwt_as(self.driver_id, &["driver"]) }

    fn bearer(&self) -> String { format!("Bearer {}", self.make_jwt()) }
    fn jbody(v: &Value) -> Body { Body::from(serde_json::to_vec(v).unwrap()) }

    async fn call(&self, req: Request<Body>) -> (StatusCode, Value) {
        let app = self.build_app();
        let r = app.oneshot(req).await.unwrap();
        let s = r.status();
        let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
        (s, v)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /v1/pods  (initiate)
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn initiate_pod_within_geofence() {
    let h = TestHarness::new();
    // Driver at exactly the delivery address — geofence verified
    let payload = serde_json::json!({
        "shipment_id": Uuid::new_v4(),
        "task_id": Uuid::new_v4(),
        "recipient_name": "Juan dela Cruz",
        "capture_lat": 14.5995,
        "capture_lng": 120.9842,
        "delivery_lat": 14.5995,
        "delivery_lng": 120.9842
    });
    let req = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b["data"]["pod_id"].is_string());
    assert_eq!(b["data"]["geofence_verified"], true);
    assert_eq!(b["data"]["status"], "draft");
}

#[tokio::test]
async fn initiate_pod_outside_geofence() {
    let h = TestHarness::new();
    // Driver ~5km away from delivery address
    let payload = serde_json::json!({
        "shipment_id": Uuid::new_v4(),
        "task_id": Uuid::new_v4(),
        "recipient_name": "Juan dela Cruz",
        "capture_lat": 14.5995,
        "capture_lng": 120.9842,
        "delivery_lat": 14.6500,  // ~5km north
        "delivery_lng": 120.9842
    });
    let req = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["geofence_verified"], false);
}

#[tokio::test]
async fn initiate_pod_idempotent_for_same_shipment() {
    let h = TestHarness::new();
    let sid = Uuid::new_v4();
    let payload = serde_json::json!({
        "shipment_id": sid, "task_id": Uuid::new_v4(),
        "recipient_name": "Maria Santos",
        "capture_lat": 14.5995, "capture_lng": 120.9842,
        "delivery_lat": 14.5995, "delivery_lng": 120.9842
    });

    // First call
    let req1 = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s1, b1) = h.call(req1).await;
    assert_eq!(s1, StatusCode::OK);
    let pod_id_1 = b1["data"]["pod_id"].as_str().unwrap().to_string();

    // Second call for same shipment — returns existing POD
    let req2 = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s2, b2) = h.call(req2).await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["data"]["pod_id"].as_str().unwrap(), pod_id_1);
    // Only one POD in the repo
    assert_eq!(h.pod_repo.store.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn initiate_pod_requires_auth() {
    let h = TestHarness::new();
    let payload = serde_json::json!({
        "shipment_id": Uuid::new_v4(), "task_id": Uuid::new_v4(),
        "recipient_name": "Test", "capture_lat": 14.5, "capture_lng": 121.0,
        "delivery_lat": 14.5, "delivery_lng": 121.0
    });
    let req = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let r = h.build_app().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

// ─────────────────────────────────────────────────────────────────────────────
// PUT /v1/pods/:id/signature
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn attach_signature_to_pod() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({ "signature_data": "data:image/png;base64,abc123" });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/signature", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Verify it was saved
    let saved = h.pod_repo.find_by_id(h.tenant_id, pod_id).await.unwrap().unwrap();
    assert!(saved.signature_data.is_some());
}

#[tokio::test]
async fn attach_signature_fails_when_pod_not_found() {
    let h = TestHarness::new();
    let payload = serde_json::json!({ "signature_data": "data:image/png;base64,abc" });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/signature", Uuid::new_v4()))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /v1/pods/:id/upload-url
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn get_upload_url_returns_presigned_url() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({ "content_type": "image/jpeg" });
    let req = Request::builder().method(Method::POST)
        .uri(format!("/v1/pods/{}/upload-url", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b["data"]["upload_url"].as_str().unwrap().starts_with("https://"));
    assert!(b["data"]["s3_key"].is_string());
}

#[tokio::test]
async fn get_upload_url_rejects_invalid_content_type() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({ "content_type": "application/pdf" });
    let req = Request::builder().method(Method::POST)
        .uri(format!("/v1/pods/{}/upload-url", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /v1/pods/:id/photos
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn attach_photo_to_pod() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({
        "pod_id": pod_id,
        "s3_key": format!("{}a.jpg", pod.upload_key_prefix()),
        "content_type": "image/jpeg",
        "size_bytes": 204800
    });
    let req = Request::builder().method(Method::POST)
        .uri(format!("/v1/pods/{}/photos", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let saved = h.pod_repo.find_by_id(h.tenant_id, pod_id).await.unwrap().unwrap();
    assert_eq!(saved.photos.len(), 1);
    assert_eq!(saved.photos[0].content_type, "image/jpeg");
}

// ─────────────────────────────────────────────────────────────────────────────
// PUT /v1/pods/:id/submit
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn submit_pod_with_signature() {
    let h = TestHarness::new();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("data:image/png;base64,signaturedata".into());
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({
        "pod_id": pod_id,
        "cod_collected_cents": null,
        "otp_code": null
    });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/submit", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["status"], "submitted");
}

#[tokio::test]
async fn submit_pod_fails_without_evidence() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({
        "pod_id": pod_id, "cod_collected_cents": null, "otp_code": null
    });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/submit", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn submit_pod_with_cod_collection() {
    let h = TestHarness::new();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("sig".into());
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({
        "pod_id": pod_id,
        "cod_collected_cents": 25000,
        "otp_code": null
    });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/submit", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    let saved = h.pod_repo.find_by_id(h.tenant_id, pod_id).await.unwrap().unwrap();
    assert_eq!(saved.cod_collected_cents, Some(25000));
    assert_eq!(saved.status, PodStatus::Submitted);
}

#[tokio::test]
async fn submit_pod_fails_when_driver_mismatch() {
    let h = TestHarness::new();
    let other_driver = Uuid::new_v4();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(),
        other_driver,  // different driver
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("sig".into());
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let payload = serde_json::json!({
        "pod_id": pod_id, "cod_collected_cents": null, "otp_code": null
    });
    let req = Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/submit", pod_id))
        .header(header::AUTHORIZATION, h.bearer())  // h.driver_id != other_driver
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /v1/otps/generate
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn generate_otp_sends_sms_and_returns_otp_id() {
    let h = TestHarness::new();
    let sid = Uuid::new_v4();
    let payload = serde_json::json!({
        "shipment_id": sid,
        // Ignored: the PIN goes to the phone on the booking, never a caller-supplied one.
        "recipient_phone": "+639990000000"
    });
    let req = Request::builder().method(Method::POST).uri("/v1/otps/generate")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b["data"]["otp_id"].is_string());

    // SMS was sent
    let sent = h.sms.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, BOOKING_PHONE);
    assert!(sent[0].1.contains("LogisticOS delivery PIN"));
}

#[tokio::test]
async fn generate_otp_persisted_in_repo() {
    let h = TestHarness::new();
    let sid = Uuid::new_v4();
    let payload = serde_json::json!({
        "shipment_id": sid,
        "recipient_phone": "+639181234567"
    });
    let req = Request::builder().method(Method::POST).uri("/v1/otps/generate")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap();
    let (s, _) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);

    let active_otp = h.otp_repo.find_active_by_shipment(sid, h.tenant_id).await.unwrap();
    assert!(active_otp.is_some());
    assert!(!active_otp.unwrap().is_used);
}

// ─────────────────────────────────────────────────────────────────────────────
// GET /v1/pods/:id
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn get_pod_returns_pod_data() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let req = Request::builder().method(Method::GET)
        .uri(format!("/v1/pods/{}", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .body(Body::empty()).unwrap();
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["pod_id"], pod_id.to_string());
}

// ─────────────────────────────────────────────────────────────────────────────
// Health check (no auth required)
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn health_check_no_auth_required() {
    let h = TestHarness::new();
    let req = Request::builder().method(Method::GET).uri("/health")
        .body(Body::empty()).unwrap();
    let r = h.build_app().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

// ─────────────────────────────────────────────────────────────────────────────
// Delivery PIN policy (required by default)
// ─────────────────────────────────────────────────────────────────────────────

fn submit_req(h: &TestHarness, pod_id: Uuid, otp: Value) -> Request<Body> {
    let payload = serde_json::json!({ "pod_id": pod_id, "cod_collected_cents": null, "otp_code": otp });
    Request::builder().method(Method::PUT)
        .uri(format!("/v1/pods/{}/submit", pod_id))
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&payload)).unwrap()
}

#[tokio::test]
async fn submit_pod_is_refused_without_a_pin_when_the_policy_requires_one() {
    let h = TestHarness::new().with_pin_required();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("sig".into());
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    let (s, _) = h.call(submit_req(&h, pod_id, Value::Null)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let saved = h.pod_repo.find_by_id(h.tenant_id, pod_id).await.unwrap().unwrap();
    assert_eq!(saved.status, PodStatus::Draft, "a refused submit must leave the POD a draft");
}

#[tokio::test]
async fn submit_pod_accepts_the_pin_issued_for_the_shipment() {
    let h = TestHarness::new().with_pin_required();
    let sid = Uuid::new_v4();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, sid, Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("sig".into());
    let pod_id = pod.id;
    h.pod_repo.save(&pod).await.unwrap();

    // The code is shown only to non-driver roles; an admin issues it.
    let admin = h.make_jwt_as(Uuid::new_v4(), &["admin"]);
    let gen = Request::builder().method(Method::POST).uri("/v1/otps/generate")
        .header(header::AUTHORIZATION, format!("Bearer {admin}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&serde_json::json!({ "shipment_id": sid }))).unwrap();
    let (s, b) = h.call(gen).await;
    assert_eq!(s, StatusCode::OK);
    let code = b["data"]["code"].as_str().expect("admin sees the code").to_string();

    let (s, _) = h.call(submit_req(&h, pod_id, Value::String("000000".into()))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a wrong PIN must be refused");

    let (s, b) = h.call(submit_req(&h, pod_id, Value::String(code))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["status"], "submitted");
    let saved = h.pod_repo.find_by_id(h.tenant_id, pod_id).await.unwrap().unwrap();
    assert!(saved.otp_verified);
}

// ─────────────────────────────────────────────────────────────────────────────
// Evidence may be added only by the proof's own driver
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn another_driver_cannot_add_evidence_to_a_proof() {
    let h = TestHarness::new();
    let pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    h.pod_repo.save(&pod).await.unwrap();
    let intruder = format!("Bearer {}", h.make_jwt_as(Uuid::new_v4(), &["driver"]));

    for (method, path, body) in [
        (Method::PUT, "signature", serde_json::json!({ "signature_data": "data:," })),
        (Method::POST, "upload-url", serde_json::json!({ "content_type": "image/jpeg" })),
        (Method::POST, "photos", serde_json::json!({
            "s3_key": "k", "content_type": "image/jpeg", "size_bytes": 1,
        })),
    ] {
        let req = Request::builder().method(method)
            .uri(format!("/v1/pods/{}/{path}", pod.id))
            .header(header::AUTHORIZATION, intruder.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(TestHarness::jbody(&body)).unwrap();
        let (status, _) = h.call(req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }

    let stored = h.pod_repo.find_by_id(h.tenant_id, pod.id).await.unwrap().unwrap();
    assert!(stored.signature_data.is_none() && stored.photos.is_empty());
}

#[tokio::test]
async fn a_photo_key_from_elsewhere_is_never_recorded_or_shown() {
    let h = TestHarness::new();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    h.pod_repo.save(&pod).await.unwrap();
    let other = format!("pod/{}/{}/{}/a.jpg", Uuid::new_v4(), pod.shipment_id, pod.id);
    let climbing = format!("{}../a.jpg", pod.upload_key_prefix());

    for key in [&other, &climbing] {
        let req = Request::builder().method(Method::POST)
            .uri(format!("/v1/pods/{}/photos", pod.id))
            .header(header::AUTHORIZATION, h.bearer())
            .header(header::CONTENT_TYPE, "application/json")
            .body(TestHarness::jbody(&serde_json::json!({
                "s3_key": key, "content_type": "image/jpeg", "size_bytes": 1,
            }))).unwrap();
        assert_eq!(h.call(req).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{key}");
    }
    let stored = h.pod_repo.find_by_id(h.tenant_id, pod.id).await.unwrap().unwrap();
    assert!(stored.photos.is_empty());

    // One recorded before keys were checked gets no link either.
    pod.attach_photo(PodPhoto {
        id: Uuid::new_v4(), s3_key: other, content_type: "image/jpeg".into(), size_bytes: 1,
        uploaded_at: chrono::Utc::now(),
    });
    h.pod_repo.save(&pod).await.unwrap();
    let req = Request::builder().method(Method::GET)
        .uri(format!("/v1/pods/{}", pod.id))
        .header(header::AUTHORIZATION, h.bearer())
        .body(axum::body::Body::empty()).unwrap();
    let (status, body) = h.call(req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.to_string().contains(&pod.id.to_string()), "{body}");
    assert!(!body.to_string().contains("/a.jpg"), "{body}");
}

#[tokio::test]
async fn another_driver_cannot_presign_a_pickup_photo() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    let pop = ProofOfPickup::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        14.5995, 120.9842, true, false, None, "standard".into(), None, None,
    );
    pickups.save(&pop).await.unwrap();

    for (user, expected) in [(Uuid::new_v4(), StatusCode::FORBIDDEN), (h.driver_id, StatusCode::OK)] {
        let req = Request::builder().method(Method::POST)
            .uri(format!("/v1/pops/{}/upload-url", pop.id))
            .header(header::AUTHORIZATION, format!("Bearer {}", h.make_jwt_as(user, &["driver"])))
            .header(header::CONTENT_TYPE, "application/json")
            .body(TestHarness::jbody(&serde_json::json!({ "content_type": "image/jpeg" }))).unwrap();
        let resp = h.build_app_with(pickups.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), expected);
    }
}

#[tokio::test]
async fn an_overlong_recipient_name_is_refused_when_the_pod_is_opened() {
    let h = TestHarness::new();
    let body = serde_json::json!({
        "shipment_id": Uuid::new_v4(), "task_id": Uuid::new_v4(), "recipient_name": "x".repeat(201),
        "capture_lat": 14.5995, "capture_lng": 120.9842,
        "delivery_lat": 14.5995, "delivery_lng": 120.9842,
    });
    let req = Request::builder().method(Method::POST).uri("/v1/pods")
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&body)).unwrap();
    let (status, _) = h.call(req).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

// ─────────────────────────────────────────────────────────────────────────────
// Packing delivery
// ─────────────────────────────────────────────────────────────────────────────

fn put(h: &TestHarness, uri: String, body: Value) -> Request<Body> {
    send(h, Method::PUT, uri, body)
}

fn send(h: &TestHarness, method: Method, uri: String, body: Value) -> Request<Body> {
    Request::builder().method(method).uri(uri)
        .header(header::AUTHORIZATION, h.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&body)).unwrap()
}

/// Opens a delivery at the door; `signed` adds the evidence.
async fn open_delivery(h: &TestHarness, signed: bool) -> Uuid {
    let req = send(h, Method::POST, "/v1/pods".into(), serde_json::json!({
        "shipment_id": Uuid::new_v4(), "task_id": Uuid::new_v4(), "recipient_name": "R",
        "capture_lat": 14.5995, "capture_lng": 120.9842,
        "delivery_lat": 14.5995, "delivery_lng": 120.9842,
        "requires_photo": false, "requires_signature": false,
    }));
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let id: Uuid = b["data"]["pod_id"].as_str().unwrap().parse().unwrap();
    if signed {
        h.pod_repo.store.lock().unwrap().get_mut(&id).unwrap().attach_signature("sig".into());
    }
    id
}

async fn deliver(h: &TestHarness, pod: Uuid, cash: Option<i64>) -> (StatusCode, Value) {
    let body = serde_json::json!({ "pod_id": pod, "cod_collected_cents": cash });
    h.call(put(h, format!("/v1/pods/{pod}/submit"), body)).await
}

fn packing(fee: i64) -> TestHarness {
    let mut h = TestHarness::new().with_pin_required();
    h.booking.packing = Some(fee);
    h
}

#[tokio::test]
async fn packing_is_delivered_only_for_its_exact_fee_and_without_a_pin() {
    let h = packing(4_500);
    let pod = open_delivery(&h, true).await;
    for cash in [None, Some(0), Some(4_499), Some(4_501)] {
        let (s, b) = deliver(&h, pod, cash).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{cash:?} {b}");
        assert_eq!(b["error"]["code"], "VALIDATION_ERROR");
        assert_eq!(b["error"]["message"], "Collect exactly AED 45.00 to complete this delivery");
    }
    // The fee was stored when the delivery was opened.
    *h.booking.down.lock().unwrap() = true;
    let (s, b) = deliver(&h, pod, Some(4_500)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let saved = h.pod_repo.find_by_id(h.tenant_id, pod).await.unwrap().unwrap();
    assert_eq!((saved.status, saved.cod_collected_cents), (PodStatus::Submitted, Some(4_500)));
}

#[tokio::test]
async fn packing_still_needs_a_photo_or_a_signature() {
    let h = packing(4_500);
    let pod = open_delivery(&h, false).await;
    let (s, b) = deliver(&h, pod, Some(4_500)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
}

#[tokio::test]
async fn no_pin_is_issued_for_a_packing_delivery() {
    let h = packing(4_500);
    let req = send(&h, Method::POST, "/v1/otps/generate".into(), serde_json::json!({ "shipment_id": Uuid::new_v4() }));
    let (s, b) = h.call(req).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(h.sms.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_ordinary_delivery_does_not_need_order_intake_at_submit() {
    let h = TestHarness::new();
    let pod = open_delivery(&h, true).await;
    *h.booking.down.lock().unwrap() = true;
    let (s, b) = deliver(&h, pod, Some(100)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn a_draft_from_before_waits_for_order_intake() {
    let h = TestHarness::new();
    let mut pod = ProofOfDelivery::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        "Test".into(), 14.5995, 120.9842, true, false, None, true, true,
    );
    pod.attach_signature("sig".into());
    h.pod_repo.save(&pod).await.unwrap();
    *h.booking.down.lock().unwrap() = true;
    let (s, _) = deliver(&h, pod.id, None).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
}

// ─────────────────────────────────────────────────────────────────────────────
// A box repriced at the door
// ─────────────────────────────────────────────────────────────────────────────

/// order-intake's repricing: a fixed answer, and what it was asked.
#[derive(Default, Clone)]
struct Pricing {
    refuse: Option<(u16, &'static str)>,
    asked: Arc<Mutex<Vec<BoxPriceRequest>>>,
    /// What order-intake says is left to collect, when part is paid by card.
    due: Option<i64>,
}

#[async_trait]
impl BoxPricing for Pricing {
    async fn box_sizes(&self, _shipment_id: Uuid) -> anyhow::Result<BoxPriceAnswer> {
        Ok(self.answer(serde_json::json!({ "sizes": [], "boxes": 1, "currency": "AED", "total_cents": 9_000 })))
    }
    async fn box_price(&self, _shipment_id: Uuid, request: &BoxPriceRequest) -> anyhow::Result<BoxPriceAnswer> {
        self.asked.lock().unwrap().push(request.clone());
        let mut price = serde_json::json!({ "total_cents": 12_000, "currency": "AED", "rows": [], "changed": true });
        if let Some(due) = self.due {
            price["due_cents"] = due.into();
            price["paid_cents"] = (12_000 - due).into();
        }
        Ok(self.answer(price))
    }
}

impl Pricing {
    fn answer(&self, body: Value) -> BoxPriceAnswer {
        match self.refuse {
            Some((status, code)) => BoxPriceAnswer::Refused {
                status,
                body: serde_json::json!({ "error": { "code": code, "message": "no" } }),
            },
            None => BoxPriceAnswer::Ok(body),
        }
    }
}

/// An open pickup of a box with 9000 to collect.
async fn open_pickup(h: &TestHarness, pickups: &InMemoryPickupRepo) -> Uuid {
    *h.booking.box_due.lock().unwrap() = Some(9_000);
    let mut pop = ProofOfPickup::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        14.5995, 120.9842, true, false, None, "standard".into(), None, None,
    );
    pop.due_cents = Some(9_000);
    pop.due_currency = Some("AED".into());
    pickups.save(&pop).await.unwrap();
    pop.id
}

async fn on(h: &TestHarness, pickups: &InMemoryPickupRepo, req: Request<Body>) -> (StatusCode, Value) {
    let r = h.build_app_with(pickups.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn price(h: &TestHarness, pop: Uuid, agreed: Option<i64>) -> Request<Body> {
    send(h, Method::POST, format!("/v1/pickups/{pop}/box-price"),
        serde_json::json!({ "size_ids": ["xl"], "agreed_total_cents": agreed }))
}

async fn due_of(pickups: &InMemoryPickupRepo, h: &TestHarness, pop: Uuid) -> Option<i64> {
    pickups.find_by_id(h.tenant_id, pop).await.unwrap().unwrap().due_cents
}

#[tokio::test]
async fn only_an_agreed_price_changes_what_is_due() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    let pop = open_pickup(&h, &pickups).await;

    let get = send(&h, Method::GET, format!("/v1/pickups/{pop}/box-sizes"), Value::Null);
    let (s, b) = on(&h, &pickups, get).await;
    assert_eq!((s, b["data"]["total_cents"].as_i64()), (StatusCode::OK, Some(9_000)), "{b}");

    let (s, b) = on(&h, &pickups, price(&h, pop, None)).await;
    assert_eq!((s, b["data"]["total_cents"].as_i64()), (StatusCode::OK, Some(12_000)), "{b}");
    assert_eq!(due_of(&pickups, &h, pop).await, Some(9_000));

    let (s, _) = on(&h, &pickups, price(&h, pop, Some(12_000))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(due_of(&pickups, &h, pop).await, Some(12_000));
    let asked = h.pricing.asked.lock().unwrap();
    assert_eq!((asked[1].agreed_total_cents, asked[1].actor_id), (Some(12_000), h.driver_id));
}

#[tokio::test]
async fn a_refused_price_is_passed_on_and_nothing_is_stored() {
    for refusal in [(409, "PRICE_CHANGED"), (409, "NOT_REPRICEABLE"), (503, "SERVICE_UNAVAILABLE")] {
        let mut h = TestHarness::new();
        h.pricing.refuse = Some(refusal);
        let pickups = InMemoryPickupRepo::default();
        let pop = open_pickup(&h, &pickups).await;
        let (s, b) = on(&h, &pickups, price(&h, pop, Some(12_000))).await;
        assert_eq!((s.as_u16(), b["error"]["code"].as_str()), (refusal.0, Some(refusal.1)), "{b}");
        assert_eq!(b["error"]["message"], "no");
        assert_eq!(due_of(&pickups, &h, pop).await, Some(9_000));
    }
}

#[tokio::test]
async fn only_the_holder_of_an_open_pickup_may_reprice() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    let pop = open_pickup(&h, &pickups).await;
    let other = Request::builder().method(Method::POST).uri(format!("/v1/pickups/{pop}/box-price"))
        .header(header::AUTHORIZATION, format!("Bearer {}", h.make_jwt_as(Uuid::new_v4(), &["driver"])))
        .header(header::CONTENT_TYPE, "application/json")
        .body(TestHarness::jbody(&serde_json::json!({ "size_ids": ["xl"] }))).unwrap();
    assert_eq!(on(&h, &pickups, other).await.0, StatusCode::FORBIDDEN);

    pickups.store.lock().unwrap().get_mut(&pop).unwrap().submit();
    let (s, _) = on(&h, &pickups, price(&h, pop, None)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(h.pricing.asked.lock().unwrap().is_empty());
}

// ─────────────────────────────────────────────────────────────────────────────
// Paid by card
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_packing_delivery_paid_by_card_takes_no_cash() {
    let mut h = packing(0);
    h.booking.card = true;
    let pod = open_delivery(&h, true).await;
    let (s, b) = deliver(&h, pod, Some(4_500)).await;
    assert_eq!((s, b["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION_ERROR")), "{b}");
    let (s, b) = deliver(&h, pod, None).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn a_box_paid_in_full_owes_nothing_with_payment_required() {
    for (service, cash, want) in [
        ("express", None, StatusCode::OK),
        ("express", Some(0), StatusCode::OK),
        ("express", Some(9_000), StatusCode::UNPROCESSABLE_ENTITY),
        ("balikbayan", None, StatusCode::OK),
        ("balikbayan", Some(0), StatusCode::OK),
        ("balikbayan", Some(9_000), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut h = TestHarness::new();
        h.booking.card = true;
        let pickups = InMemoryPickupRepo::default();
        *h.booking.box_due.lock().unwrap() = Some(0);
        let mut pop = ProofOfPickup::new(
            h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
            14.5995, 120.9842, true, false, None, service.into(), None, None,
        );
        pop.due_cents = Some(0);
        pop.due_currency = Some("AED".into());
        pickups.save(&pop).await.unwrap();
        let id = pop.id;
        let body = serde_json::json!({ "pop_id": id, "scanned_barcode": "CM-1", "cash_collected_cents": cash });
        let (s, b) = on(&h, &pickups, put(&h, format!("/v1/pops/{id}/submit"), body)).await;
        assert_eq!(s, want, "{service} {cash:?} {b}");
        if want != StatusCode::OK {
            assert!(b["error"]["message"].as_str().unwrap().contains("Paid by card. Collect nothing."), "{b}");
        }
    }
}

#[tokio::test]
async fn a_new_price_sets_what_is_due_not_the_total() {
    for due in [3_000, 0] {
        let mut h = TestHarness::new();
        h.pricing.due = Some(due);
        let pickups = InMemoryPickupRepo::default();
        let pop = open_pickup(&h, &pickups).await;
        let (s, b) = on(&h, &pickups, price(&h, pop, Some(12_000))).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!((b["data"]["due_cents"].as_i64(), b["data"]["paid_cents"].as_i64()), (Some(due), Some(12_000 - due)));
        assert_eq!(due_of(&pickups, &h, pop).await, Some(due));
    }
}

/// A bigger box paid by card, priced in order-intake and not stored here.
#[tokio::test]
async fn a_price_pod_missed_is_not_waved_through_without_cash() {
    for (live, down, want) in [
        (11_500, false, StatusCode::UNPROCESSABLE_ENTITY),
        // An outage of order-intake does not stop an ordinary pickup.
        (11_500, true, StatusCode::OK),
        (0, false, StatusCode::OK),
    ] {
        let mut h = TestHarness::new();
        h.booking.card = true;
        let pickups = InMemoryPickupRepo::default();
        *h.booking.box_due.lock().unwrap() = Some(live);
        *h.booking.down.lock().unwrap() = down;
        let mut pop = ProofOfPickup::new(
            h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
            14.5995, 120.9842, true, false, None, "express".into(), None, None,
        );
        pop.due_cents = Some(0);
        pop.due_currency = Some("AED".into());
        pickups.save(&pop).await.unwrap();
        let id = pop.id;
        let body = serde_json::json!({ "pop_id": id, "scanned_barcode": "CM-1" });
        let (s, b) = on(&h, &pickups, put(&h, format!("/v1/pops/{id}/submit"), body)).await;
        assert_eq!(s, want, "{live} {down} {b}");
        if want != StatusCode::OK {
            assert_eq!(b["error"]["code"], "BOX_NOT_PAID", "{b}");
        }
    }
}

/// order-intake stored the new price and pod did not: the amount is read again.
#[tokio::test]
async fn an_agreed_price_pod_missed_is_accepted_at_submit() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    let pop = open_pickup(&h, &pickups).await;
    *h.booking.box_due.lock().unwrap() = Some(12_000);
    let body = |cash: i64| serde_json::json!({ "pop_id": pop, "scanned_barcode": "CM-1", "cash_collected_cents": cash });

    let (s, b) = on(&h, &pickups, put(&h, format!("/v1/pops/{pop}/submit"), body(11_000))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(b["error"]["message"].as_str().unwrap().contains("12000"), "{b}");

    let (s, b) = on(&h, &pickups, put(&h, format!("/v1/pops/{pop}/submit"), body(12_000))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(due_of(&pickups, &h, pop).await, Some(12_000));
}

/// An air box is booked as `express`; its cash is the amount due.
#[tokio::test]
async fn an_express_pickup_takes_exactly_what_is_due() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    *h.booking.box_due.lock().unwrap() = Some(5_000);
    let mut pop = ProofOfPickup::new(
        h.tenant_id, Uuid::new_v4(), Uuid::new_v4(), h.driver_id,
        14.5995, 120.9842, true, false, None, "express".into(), None, None,
    );
    pop.due_cents = Some(5_000);
    pop.due_currency = Some("AED".into());
    pickups.save(&pop).await.unwrap();
    let id = pop.id;
    for (cash, want) in [(4_000, StatusCode::UNPROCESSABLE_ENTITY), (5_000, StatusCode::OK)] {
        let body = serde_json::json!({ "pop_id": id, "scanned_barcode": "CM-1", "cash_collected_cents": cash });
        let (s, b) = on(&h, &pickups, put(&h, format!("/v1/pops/{id}/submit"), body)).await;
        assert_eq!(s, want, "{b}");
    }
}

#[tokio::test]
async fn packing_evidence_is_a_real_signature_or_an_uploaded_photo() {
    let h = packing(4_500);
    let pod = open_delivery(&h, false).await;
    let set = |signature: Option<&str>, key: Option<String>| {
        let mut store = h.pod_repo.store.lock().unwrap();
        let p = store.get_mut(&pod).unwrap();
        p.signature_data = signature.map(str::to_owned);
        p.photos = key.into_iter().map(|s3_key| PodPhoto {
            id: Uuid::new_v4(), s3_key, content_type: "image/jpeg".into(), size_bytes: 1,
            uploaded_at: chrono::Utc::now(),
        }).collect();
    };
    let own = format!("{}a.jpg", h.pod_repo.store.lock().unwrap()[&pod].upload_key_prefix());

    for blank in ["", "   "] {
        set(Some(blank), None);
        assert_eq!(deliver(&h, pod, Some(4_500)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    set(None, Some("pod/elsewhere.jpg".into()));
    assert_eq!(deliver(&h, pod, Some(4_500)).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    set(None, Some(own));
    *h.storage.empty.lock().unwrap() = true;
    assert_eq!(deliver(&h, pod, Some(4_500)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    *h.storage.unreachable.lock().unwrap() = true;
    assert_eq!(deliver(&h, pod, Some(4_500)).await.0, StatusCode::SERVICE_UNAVAILABLE);

    *h.storage.unreachable.lock().unwrap() = false;
    *h.storage.empty.lock().unwrap() = false;
    let (s, b) = deliver(&h, pod, Some(4_500)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// The door price reached order-intake but was not stored here.
#[tokio::test]
async fn the_stored_amount_is_checked_against_the_booking_even_when_the_cash_matches_it() {
    let h = TestHarness::new();
    let pickups = InMemoryPickupRepo::default();
    let pop = open_pickup(&h, &pickups).await;
    let submit = || {
        put(&h, format!("/v1/pops/{pop}/submit"),
            serde_json::json!({ "pop_id": pop, "scanned_barcode": "CM-1", "cash_collected_cents": 9_000 }))
    };

    *h.booking.box_due.lock().unwrap() = Some(12_000);
    let (s, b) = on(&h, &pickups, submit()).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(b["error"]["message"].as_str().unwrap().contains("12000"), "{b}");

    // order-intake away: the stored amount stands.
    *h.booking.down.lock().unwrap() = true;
    let (s, b) = on(&h, &pickups, submit()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}
