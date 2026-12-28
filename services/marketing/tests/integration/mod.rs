//! Integration tests for the marketing service HTTP API.
//!
//! These tests construct an in-process Axum application backed by an
//! in-memory mock repository and a no-op event publisher, then drive it
//! with `axum_test::TestServer` (or equivalent `tower::ServiceExt` calls).
//!
//! No database or Kafka broker is required.

use std::sync::Arc;
use std::collections::HashMap;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tower::ServiceExt; // for `.oneshot()`
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::permissions};
use logisticos_marketing::{
    api::http,
    application::services::{CampaignService, EventPublisher},
    domain::{
        entities::{Campaign, CampaignId, CampaignRecipient, CampaignStatus},
        repositories::{AbTestLookup, CampaignRepository},
    },
    infrastructure::db::{PgAbTestRepository, PgJourneyRepository},
    AppState,
};
use sqlx::postgres::PgPoolOptions;
use logisticos_types::TenantId;

// ---------------------------------------------------------------------------
// Mock repository
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockCampaignRepo {
    store: Mutex<HashMap<Uuid, Campaign>>,
    trigger_keys: Mutex<std::collections::HashSet<(Uuid, Uuid)>>,
    /// Returned by the next read instead of what is stored: a request that
    /// read the campaign before another one changed it.
    stale_read: Mutex<Option<Campaign>>,
}

#[async_trait]
impl CampaignRepository for MockCampaignRepo {
    async fn find_by_id(&self, id: &CampaignId) -> anyhow::Result<Option<Campaign>> {
        if let Some(stale) = self.stale_read.lock().await.take() {
            return Ok(Some(stale));
        }
        let found = self.store.lock().await.get(&id.inner()).cloned();
        // Lets two requests both read before either writes, as they can
        // against a real database.
        tokio::task::yield_now().await;
        Ok(found)
    }

    async fn list(&self, tenant_id: &TenantId, limit: i64, offset: i64) -> anyhow::Result<Vec<Campaign>> {
        let store = self.store.lock().await;
        let mut results: Vec<Campaign> = store
            .values()
            .filter(|c| &c.tenant_id == tenant_id)
            .cloned()
            .collect();
        // Stable ordering by created_at for deterministic pagination tests.
        results.sort_by_key(|c| c.created_at);
        let start = (offset as usize).min(results.len());
        let end = (start + limit as usize).min(results.len());
        Ok(results[start..end].to_vec())
    }

    async fn list_by_status(&self, tenant_id: &TenantId, status: &CampaignStatus) -> anyhow::Result<Vec<Campaign>> {
        let store = self.store.lock().await;
        Ok(store
            .values()
            .filter(|c| &c.tenant_id == tenant_id && &c.status == status)
            .cloned()
            .collect())
    }

    async fn save(&self, campaign: &Campaign) -> anyhow::Result<()> {
        let mut store = self.store.lock().await;
        store.insert(campaign.id.inner(), campaign.clone());
        Ok(())
    }

    async fn save_if_status(&self, campaign: &Campaign, expected: &CampaignStatus) -> anyhow::Result<bool> {
        let mut store = self.store.lock().await;
        match store.get_mut(&campaign.id.inner()) {
            Some(stored) if &stored.status == expected => {
                *stored = campaign.clone();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn claim_trigger(&self, campaign: &Campaign, key: Uuid) -> anyhow::Result<bool> {
        Ok(self.trigger_keys.lock().await.insert((campaign.id.inner(), key)))
    }

    async fn release_trigger(&self, campaign: &Campaign, key: Uuid) -> anyhow::Result<()> {
        self.trigger_keys.lock().await.remove(&(campaign.id.inner(), key));
        Ok(())
    }

    async fn patch_recipients(
        &self,
        id:         &CampaignId,
        recipients: Vec<CampaignRecipient>,
    ) -> anyhow::Result<()> {
        let mut store = self.store.lock().await;
        if let Some(campaign) = store.get_mut(&id.inner()) {
            campaign.targeting.recipients = recipients;
        }
        Ok(())
    }

    async fn weekly_stats(&self, _tenant_id: &TenantId) -> anyhow::Result<Vec<logisticos_marketing::domain::entities::WeeklyStat>> {
        Ok(vec![])
    }

    async fn find_campaigns_due(&self, _limit: i64) -> anyhow::Result<Vec<Campaign>> {
        Ok(vec![])
    }
}

// ---------------------------------------------------------------------------
// Mock event publisher
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockPublisher {
    published: Mutex<Vec<(String, String)>>, // (topic, key)
    payloads:  Mutex<Vec<Value>>,
    /// Fail the next publish after recording it, like a broker that took the
    /// message but never acknowledged it.
    fail_next: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl EventPublisher for MockPublisher {
    async fn publish(&self, topic: &str, key: &str, payload: &[u8]) -> anyhow::Result<()> {
        self.published.lock().await.push((topic.to_string(), key.to_string()));
        self.payloads.lock().await.push(serde_json::from_slice(payload)?);
        if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("broker timed out");
        }
        Ok(())
    }
}

/// A/B-test lookup stub: `Ok(None)` by default, or a database error.
#[derive(Default)]
struct MockAbLookup {
    fail: bool,
}

#[async_trait]
impl AbTestLookup for MockAbLookup {
    async fn find_by_campaign(
        &self,
        _campaign_id: Uuid,
    ) -> anyhow::Result<Option<logisticos_marketing::domain::entities::AbTest>> {
        if self.fail {
            anyhow::bail!("connection refused");
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Test app factory
// ---------------------------------------------------------------------------

const INTERNAL_SECRET: &str = "test-internal-secret";

struct TestApp {
    router:     axum::Router,
    /// Bearer token carrying the test tenant_id and full campaign permissions.
    test_token: String,
    /// Shared publisher so individual tests can inspect published events.
    publisher:  Arc<MockPublisher>,
    jwt:        Arc<JwtService>,
}

impl TestApp {
    fn new() -> Self {
        Self::with_ab_lookup(MockAbLookup::default())
    }

    fn with_ab_lookup(ab_lookup: MockAbLookup) -> Self {
        let tenant_id = TenantId::new();
        let user_id   = Uuid::new_v4();

        let repo      = Arc::new(MockCampaignRepo::default());
        let publisher = Arc::new(MockPublisher::default());
        let svc       = Arc::new(CampaignService::new(repo, publisher.clone()));
        let jwt       = Arc::new(JwtService::new("test-secret-for-unit-tests", 3600, 86400));

        // `AppState` holds the A/B-test and journey repositories as concrete Pg
        // types. A lazy pool opens no connection until first use, and it is
        // pointed at a closed port with a short acquire timeout: every query
        // fails fast with a connection error. The campaign routes under test
        // need these two. `activate` reads the A/B test through `ab_test_lookup`,
        // stubbed below so both "no A/B test" and "lookup failed" are testable.
        // A/B fan-out and the journey routes need a real Postgres and are not
        // covered here.
        let pool = PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(500))
            .connect_lazy("postgres://nobody:nobody@127.0.0.1:1/none")
            .expect("lazy pool builds without connecting");
        let state = AppState {
            campaign_svc:  svc,
            ab_test_repo:  Arc::new(PgAbTestRepository::new(pool.clone())),
            ab_test_lookup: Arc::new(ab_lookup),
            journey_repo:  Arc::new(PgJourneyRepository::new(pool)),
            jwt:           Arc::clone(&jwt),
            cdp_client:    None,
        };

        // Mint a real JWT so the production `require_auth` middleware can validate it.
        // The token carries both campaign permissions so every handler under test
        // passes its permission guard without role-to-permission table lookups.
        let claims = Claims::new(
            user_id,
            tenant_id.inner(),
            "test-tenant".to_string(),
            "business".to_string(),
            "test@example.com".to_string(),
            vec!["tenant_admin".to_string()],
            vec![
                permissions::CAMPAIGNS_CREATE.to_string(),
                permissions::CAMPAIGNS_SEND.to_string(),
            ],
            3600,
        );
        let test_token = jwt
            .issue_access_token(claims)
            .expect("Failed to mint test JWT");

        // Wire the same auth middleware the production bootstrap applies so
        // `AuthClaims` extractor finds validated `Claims` in request extensions.
        // As bootstrap wires it: the internal routes take the shared secret,
        // not a user token.
        std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
        let router = http::router()
            .layer(axum::middleware::from_fn_with_state(
                Arc::clone(&jwt),
                logisticos_auth::middleware::require_auth,
            ))
            .merge(http::internal_router())
            .with_state(state);

        Self { router, test_token, publisher, jwt }
    }

    /// A token with the same campaign permissions, in a tenant of its own.
    fn another_tenants_token(&self) -> String {
        let claims = Claims::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "other-tenant".to_string(),
            "business".to_string(),
            "other@example.com".to_string(),
            vec!["tenant_admin".to_string()],
            vec![
                permissions::CAMPAIGNS_CREATE.to_string(),
                permissions::CAMPAIGNS_SEND.to_string(),
            ],
            3600,
        );
        self.jwt.issue_access_token(claims).expect("mint token")
    }

    /// Issue a one-shot HTTP request to the in-process router.
    async fn request(&self, req: Request<Body>) -> axum::response::Response {
        self.router.clone().oneshot(req).await.unwrap()
    }

    /// Build a JSON POST request authenticated with the test JWT.
    fn post_json(&self, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.test_token))
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    fn get(&self, uri: &str) -> Request<Body> {
        Request::builder()
            .method("GET")
            .uri(uri)
            .header("Authorization", format!("Bearer {}", self.test_token))
            .body(Body::empty())
            .unwrap()
    }
}

/// Read the full response body and parse it as JSON.
async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// Minimal campaign payload for POST /v1/campaigns.
fn campaign_payload(name: &str) -> Value {
    json!({
        "name": name,
        "description": null,
        "channel": "whatsapp",
        "template": {
            "template_id": "pickup_confirmation_v1",
            "subject": null,
            "variables": { "promo_code": "REBOOK10" }
        },
        "targeting": {
            "min_clv_score": null,
            "last_active_days": null,
            "customer_ids": [],
            "estimated_reach": 500
        }
    })
}

/// Like `campaign_payload`, but with an explicit audience. `activate` refuses a
/// campaign with no recipients, customer ids, CLV rule or segment, so anything
/// that needs to reach `Sending` must target someone.
fn activatable_payload(name: &str) -> Value {
    let mut p = campaign_payload(name);
    p["targeting"]["customer_ids"] = json!([Uuid::new_v4()]);
    p
}

// ---------------------------------------------------------------------------
// POST /v1/campaigns
// ---------------------------------------------------------------------------

mod create_campaign {
    use super::*;

    #[tokio::test]
    async fn returns_201_with_campaign_id() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", campaign_payload("Summer Promo"));
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::CREATED);

        let body = body_json(resp).await;
        assert!(body["id"].is_string(), "response must contain a campaign id");
    }

    #[tokio::test]
    async fn new_campaign_has_draft_status() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", campaign_payload("Draft Test"));
        let resp = app.request(req).await;
        let body = body_json(resp).await;
        assert_eq!(body["status"], "draft");
    }

    #[tokio::test]
    async fn created_campaign_stores_name() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", campaign_payload("Loyalty Push"));
        let resp = app.request(req).await;
        let body = body_json(resp).await;
        assert_eq!(body["name"], "Loyalty Push");
    }

    #[tokio::test]
    async fn created_campaign_stores_channel() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", campaign_payload("Channel Test"));
        let resp = app.request(req).await;
        let body = body_json(resp).await;
        assert_eq!(body["channel"], "whatsapp");
    }
}

// ---------------------------------------------------------------------------
// GET /v1/campaigns/:id
// ---------------------------------------------------------------------------

mod get_campaign {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_campaign_data_when_found() {
        let app = TestApp::new();

        // Create first.
        let create_req = app.post_json("/v1/campaigns", campaign_payload("Existing"));
        let create_resp = app.request(create_req).await;
        assert_eq!(create_resp.status(), StatusCode::CREATED);
        let created = body_json(create_resp).await;
        let id = created["id"].as_str().unwrap();

        // Fetch.
        let get_req = app.get(&format!("/v1/campaigns/{}", id));
        let get_resp = app.request(get_req).await;
        assert_eq!(get_resp.status(), StatusCode::OK);
        let fetched = body_json(get_resp).await;
        assert_eq!(fetched["id"], json!(id));
        assert_eq!(fetched["name"], "Existing");
    }

    #[tokio::test]
    async fn returns_404_for_unknown_campaign_id() {
        let app = TestApp::new();
        let random_id = Uuid::new_v4();
        let req = app.get(&format!("/v1/campaigns/{}", random_id));
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}

// ---------------------------------------------------------------------------
// POST /v1/campaigns/:id/schedule
// ---------------------------------------------------------------------------

mod schedule_campaign {
    use super::*;

    async fn create_and_get_id(app: &TestApp) -> String {
        let req = app.post_json("/v1/campaigns", campaign_payload("Sched Test"));
        let resp = app.request(req).await;
        body_json(resp).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn scheduling_draft_campaign_returns_200_and_scheduled_status() {
        let app = TestApp::new();
        let id = create_and_get_id(&app).await;

        let payload = json!({
            "scheduled_at": (Utc::now() + Duration::hours(3)).to_rfc3339()
        });
        let req = app.post_json(&format!("/v1/campaigns/{}/schedule", id), payload);
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["status"], "scheduled");
    }

    #[tokio::test]
    async fn scheduling_already_scheduled_campaign_returns_422() {
        let app = TestApp::new();
        let id = create_and_get_id(&app).await;

        // Schedule once.
        let payload = json!({ "scheduled_at": (Utc::now() + Duration::hours(1)).to_rfc3339() });
        let req1 = app.post_json(&format!("/v1/campaigns/{}/schedule", id), payload.clone());
        app.request(req1).await;

        // Try to schedule again — already Scheduled, not Draft.
        let req2 = app.post_json(&format!("/v1/campaigns/{}/schedule", id), payload);
        let resp = app.request(req2).await;
        // BusinessRule error maps to 422 UNPROCESSABLE_ENTITY.
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn scheduling_sending_campaign_returns_conflict() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", activatable_payload("Sched Sending"));
        let id = body_json(app.request(req).await).await["id"].as_str().unwrap().to_string();

        // Activate first (Draft → Sending).
        let activate_req = app.post_json(&format!("/v1/campaigns/{}/activate", id), json!({}));
        let r = app.request(activate_req).await;
        assert_eq!(r.status(), StatusCode::OK);

        // Now try to schedule — must fail.
        let payload = json!({ "scheduled_at": (Utc::now() + Duration::hours(1)).to_rfc3339() });
        let req = app.post_json(&format!("/v1/campaigns/{}/schedule", id), payload);
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

// ---------------------------------------------------------------------------
// GET /v1/campaigns?status=draft  (list filtering)
// ---------------------------------------------------------------------------

mod list_campaigns {
    use super::*;

    #[tokio::test]
    async fn list_returns_all_campaigns_for_tenant() {
        let app = TestApp::new();

        // Create two campaigns.
        app.request(app.post_json("/v1/campaigns", campaign_payload("Camp A"))).await;
        app.request(app.post_json("/v1/campaigns", campaign_payload("Camp B"))).await;

        let req = app.get("/v1/campaigns");
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        let count = body["count"].as_u64().unwrap();
        assert!(count >= 2, "should list at least 2 campaigns");
    }

    #[tokio::test]
    async fn empty_tenant_returns_empty_list() {
        let app = TestApp::new();
        let req = app.get("/v1/campaigns");
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["count"], 0);
    }

    #[tokio::test]
    async fn pagination_limit_is_respected() {
        let app = TestApp::new();
        for i in 0..5 {
            app.request(
                app.post_json("/v1/campaigns", campaign_payload(&format!("Camp {}", i)))
            ).await;
        }

        let req = app.get("/v1/campaigns?limit=2&offset=0");
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        let campaigns = body["campaigns"].as_array().unwrap();
        assert_eq!(campaigns.len(), 2);
    }
}

// ---------------------------------------------------------------------------
// POST /v1/campaigns/:id/cancel
// ---------------------------------------------------------------------------

mod cancel_campaign {
    use super::*;

    async fn create_id(app: &TestApp) -> String {
        let req = app.post_json("/v1/campaigns", campaign_payload("Cancel Test"));
        body_json(app.request(req).await).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn cancelling_draft_returns_200_and_cancelled_status() {
        let app = TestApp::new();
        let id = create_id(&app).await;

        let req = app.post_json(&format!("/v1/campaigns/{}/cancel", id), json!({}));
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["status"], "cancelled");
    }

    #[tokio::test]
    async fn cancelling_sending_campaign_returns_conflict() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", activatable_payload("Cancel Sending"));
        let id = body_json(app.request(req).await).await["id"].as_str().unwrap().to_string();

        // Draft -> Sending.
        let r = app.request(app.post_json(&format!("/v1/campaigns/{}/activate", id), json!({}))).await;
        assert_eq!(r.status(), StatusCode::OK);

        // Cancelling a Sending campaign is a BusinessRule violation -> 422.
        let req = app.post_json(&format!("/v1/campaigns/{}/cancel", id), json!({}));
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

// ---------------------------------------------------------------------------
// Activate → Kafka event is published
// ---------------------------------------------------------------------------

mod activate_publishes_event {
    use super::*;
    use logisticos_events::topics;

    #[tokio::test]
    async fn activating_campaign_publishes_campaign_triggered_event() {
        let app = TestApp::new();

        // Create.
        let req = app.post_json("/v1/campaigns", activatable_payload("Event Test"));
        let resp = app.request(req).await;
        let id = body_json(resp).await["id"]
            .as_str()
            .unwrap()
            .to_string();

        // Activate.
        let req = app.post_json(&format!("/v1/campaigns/{}/activate", id), json!({}));
        let resp = app.request(req).await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Inspect the mock publisher.
        let published = app.publisher.published.lock().await;
        assert!(
            published.iter().any(|(topic, _key)| topic == topics::CAMPAIGN_TRIGGERED),
            "CAMPAIGN_TRIGGERED event must be published on activation"
        );
    }

    #[tokio::test]
    async fn activating_campaign_with_no_audience_is_refused_and_publishes_nothing() {
        let app = TestApp::new();
        let req = app.post_json("/v1/campaigns", campaign_payload("No Audience"));
        let id = body_json(app.request(req).await).await["id"].as_str().unwrap().to_string();

        let req = app.post_json(&format!("/v1/campaigns/{}/activate", id), json!({}));
        let resp = app.request(req).await;

        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(app.publisher.published.lock().await.is_empty());
    }
}

// ---------------------------------------------------------------------------
// Activate must fail closed when the A/B-test lookup errors
// ---------------------------------------------------------------------------

mod activate_ab_lookup_failure {
    use super::*;

    #[tokio::test]
    async fn db_error_on_ab_lookup_aborts_activation_and_sends_nothing() {
        let app = TestApp::with_ab_lookup(MockAbLookup { fail: true });

        let req = app.post_json("/v1/campaigns", activatable_payload("Fail Closed"));
        let resp = app.request(req).await;
        let id = body_json(resp).await["id"].as_str().unwrap().to_string();

        let req = app.post_json(&format!("/v1/campaigns/{}/activate", id), json!({}));
        let resp = app.request(req).await;

        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            app.publisher.published.lock().await.is_empty(),
            "nothing may be published when the A/B lookup failed"
        );
    }
}

// ---------------------------------------------------------------------------
// The envelope id engagement ignores repeats by
// ---------------------------------------------------------------------------

mod campaign_events_carry_an_id {
    use super::*;
    use logisticos_marketing::application::services::CreateCampaignCommand;

    fn id_of(event: &Value) -> Uuid {
        let id: Uuid = event["id"]
            .as_str()
            .unwrap_or_else(|| panic!("event carries no id: {event}"))
            .parse()
            .expect("id is a uuid");
        assert!(!id.is_nil());
        id
    }

    fn keys(event: &Value) -> Vec<&str> {
        let mut keys: Vec<&str> = event.as_object().expect("object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    const ACTIVATION_KEYS: [&str; 10] = [
        "campaign_id", "channel", "created_by", "id", "name",
        "recipients", "subject", "template_id", "tenant_id", "variables",
    ];

    async fn create(app: &TestApp, name: &str) -> Value {
        body_json(app.request(app.post_json("/v1/campaigns", activatable_payload(name))).await).await
    }

    #[tokio::test]
    async fn each_activated_campaign_publishes_its_own_id() {
        let app = TestApp::new();
        for name in ["One", "Two"] {
            let id = create(&app, name).await["id"].as_str().unwrap().to_string();
            let resp = app.request(app.post_json(&format!("/v1/campaigns/{id}/activate"), json!({}))).await;
            assert_eq!(resp.status(), StatusCode::OK);
        }

        let events = app.publisher.payloads.lock().await;
        assert_eq!(events.len(), 2);
        assert_ne!(id_of(&events[0]), id_of(&events[1]));
        assert_eq!(keys(&events[0]), ACTIVATION_KEYS, "only the id is added");
    }

    /// An A/B activation is one event per variant, each to different people.
    /// One shared id would deliver the first slice and drop the rest, also
    /// when two variants happen to use the same template.
    #[tokio::test]
    async fn each_variant_slice_gets_its_own_id() {
        let publisher = Arc::new(MockPublisher::default());
        let svc = CampaignService::new(Arc::new(MockCampaignRepo::default()), publisher.clone());
        let cmd: CreateCampaignCommand =
            serde_json::from_value(activatable_payload("Variants")).expect("command");
        let campaign = svc.create(&TenantId::new(), Uuid::new_v4(), cmd).await.expect("create");
        let recipient = || vec![CampaignRecipient {
            customer_id: Some(Uuid::new_v4()),
            name: None,
            email: None,
            phone: None,
            platform_id: None,
        }];

        svc.activate(
            &campaign.tenant_id,
            campaign.id.inner(),
            Some(vec![("same".into(), recipient()), ("same".into(), recipient())]),
        )
        .await
        .expect("activate");

        let events = publisher.payloads.lock().await;
        assert_eq!(events.len(), 2);
        assert_ne!(id_of(&events[0]), id_of(&events[1]));
    }

    /// Without an idempotency key, every call is a send of its own.
    #[tokio::test]
    async fn triggering_a_campaign_again_publishes_a_new_id() {
        let app = TestApp::new();
        let campaign = create(&app, "Rule").await;
        let id = campaign["id"].as_str().unwrap();
        let body = json!({
            "customer_id": Uuid::new_v4(),
            "tenant_id":   campaign["tenant_id"],
            "rule_id":     Uuid::new_v4(),
            "rule_name":   "thank you",
            "shipment_id": null,
        });

        for _ in 0..2 {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/v1/internal/campaigns/{id}/trigger-for-recipient"))
                .header("Content-Type", "application/json")
                .header(logisticos_auth::internal::HEADER, INTERNAL_SECRET)
                .body(Body::from(body.to_string()))
                .unwrap();
            assert_eq!(app.request(req).await.status(), StatusCode::ACCEPTED);
        }

        let events = app.publisher.payloads.lock().await;
        assert_eq!(events.len(), 2);
        assert_ne!(id_of(&events[0]), id_of(&events[1]));
        let mut expected = ACTIVATION_KEYS.to_vec();
        expected.extend(["triggered_by_rule_id", "triggered_by_rule_name"]);
        expected.sort_unstable();
        assert_eq!(keys(&events[0]), expected, "only the id is added");
    }
}

// ---------------------------------------------------------------------------
// A campaign is not sent twice by accident
// ---------------------------------------------------------------------------

mod a_campaign_is_sent_once {
    use super::*;
    use logisticos_marketing::application::services::{CreateCampaignCommand, ScheduleCampaignCommand};

    async fn draft() -> (CampaignService, Arc<MockPublisher>, TenantId, Uuid) {
        let publisher = Arc::new(MockPublisher::default());
        let svc = CampaignService::new(Arc::new(MockCampaignRepo::default()), publisher.clone());
        let cmd: CreateCampaignCommand =
            serde_json::from_value(activatable_payload("Once")).expect("command");
        let campaign = svc.create(&TenantId::new(), Uuid::new_v4(), cmd).await.expect("create");
        (svc, publisher, campaign.tenant_id, campaign.id.inner())
    }

    /// A double click, or the scheduled poller meeting a manual activation.
    #[tokio::test]
    async fn two_activations_at_once_send_it_once() {
        let (svc, publisher, tenant, id) = draft().await;

        let (a, b) = tokio::join!(svc.activate(&tenant, id, None), svc.activate(&tenant, id, None));

        assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1, "exactly one activation wins");
        assert_eq!(publisher.payloads.lock().await.len(), 1);
    }

    /// Back in `scheduled`, the poller would send it a second time.
    #[tokio::test]
    async fn scheduling_that_read_the_draft_first_cannot_reopen_a_sent_campaign() {
        let repo = Arc::new(MockCampaignRepo::default());
        let svc = CampaignService::new(repo.clone(), Arc::new(MockPublisher::default()));
        let cmd: CreateCampaignCommand =
            serde_json::from_value(activatable_payload("Once")).expect("command");
        let draft = svc.create(&TenantId::new(), Uuid::new_v4(), cmd).await.expect("create");
        let (tenant, id) = (draft.tenant_id.clone(), draft.id.inner());
        svc.activate(&tenant, id, None).await.expect("activate");

        *repo.stale_read.lock().await = Some(draft);
        let later = ScheduleCampaignCommand { scheduled_at: Utc::now() + Duration::hours(1) };
        let scheduled = svc.schedule(&tenant, id, later).await;

        assert!(scheduled.is_err());
        assert_eq!(svc.get(id).await.expect("get").status, CampaignStatus::Sending);
    }

    struct Automation {
        app:       TestApp,
        campaigns: Vec<(String, Value)>, // (id, tenant_id)
        customer:  Uuid,
    }

    impl Automation {
        async fn with_campaigns(n: usize) -> Self {
            let app = TestApp::new();
            let mut campaigns = Vec::new();
            for _ in 0..n {
                let c = body_json(
                    app.request(app.post_json("/v1/campaigns", activatable_payload("Auto"))).await,
                )
                .await;
                campaigns.push((c["id"].as_str().unwrap().to_string(), c["tenant_id"].clone()));
            }
            Self { app, campaigns, customer: Uuid::new_v4() }
        }

        async fn trigger(&self, campaign: usize, key: Uuid) -> axum::response::Response {
            let (id, tenant_id) = &self.campaigns[campaign];
            let body = json!({
                "customer_id": self.customer,
                "tenant_id":   tenant_id,
                "rule_id":     Uuid::new_v4(),
                "rule_name":   "thank you",
                "shipment_id": null,
                "idempotency_key": key,
            });
            let req = Request::builder()
                .method("POST")
                .uri(format!("/v1/internal/campaigns/{id}/trigger-for-recipient"))
                .header("Content-Type", "application/json")
                .header(logisticos_auth::internal::HEADER, INTERNAL_SECRET)
                .body(Body::from(body.to_string()))
                .unwrap();
            self.app.request(req).await
        }

        async fn sent(&self) -> usize {
            self.app.publisher.payloads.lock().await.len()
        }
    }

    #[tokio::test]
    async fn a_repeated_trigger_key_sends_once_and_is_not_an_error() {
        let automation = Automation::with_campaigns(1).await;
        let key = Uuid::new_v4();

        assert_eq!(automation.trigger(0, key).await.status(), StatusCode::ACCEPTED);
        let repeat = automation.trigger(0, key).await;

        assert_eq!(repeat.status(), StatusCode::ACCEPTED, "the caller must not retry it");
        assert_eq!(body_json(repeat).await["status"], "duplicate");
        assert_eq!(automation.sent().await, 1);
    }

    #[tokio::test]
    async fn another_key_or_another_campaign_sends() {
        let automation = Automation::with_campaigns(2).await;
        let key = Uuid::new_v4();

        automation.trigger(0, key).await;
        automation.trigger(0, Uuid::new_v4()).await;
        automation.trigger(1, key).await;

        assert_eq!(automation.sent().await, 3);
    }

    /// A publish that failed must not use up the key, and the retry has to
    /// look like the same event in case the first one did arrive.
    #[tokio::test]
    async fn a_failed_publish_is_retried_as_the_same_event() {
        let automation = Automation::with_campaigns(1).await;
        let key = Uuid::new_v4();
        automation.app.publisher.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(automation.trigger(0, key).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(automation.trigger(0, key).await.status(), StatusCode::ACCEPTED);

        let events = automation.app.publisher.payloads.lock().await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["id"], events[1]["id"]);
    }
}

// ---------------------------------------------------------------------------
// Another tenant cannot touch a campaign, even knowing its id
// ---------------------------------------------------------------------------

mod another_tenants_campaign {
    use super::*;

    async fn created(app: &TestApp) -> String {
        let req = app.post_json("/v1/campaigns", activatable_payload("Theirs"));
        body_json(app.request(req).await).await["id"].as_str().unwrap().to_string()
    }

    fn as_other(app: &TestApp, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", app.another_tenants_token()))
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn untouched(app: &TestApp, id: &str) {
        assert!(app.publisher.published.lock().await.is_empty(), "nothing may be sent");
        let campaign = body_json(app.request(app.get(&format!("/v1/campaigns/{id}"))).await).await;
        assert_eq!(campaign["status"], "draft");
    }

    #[tokio::test]
    async fn cannot_be_activated_scheduled_or_cancelled() {
        let later = json!({ "scheduled_at": Utc::now() + Duration::hours(1) });
        for (action, body) in [("activate", json!({})), ("schedule", later), ("cancel", json!({}))] {
            let app = TestApp::new();
            let id = created(&app).await;

            let resp = app.request(as_other(&app, &format!("/v1/campaigns/{id}/{action}"), body)).await;

            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{action}");
            untouched(&app, &id).await;
        }
    }

    #[tokio::test]
    async fn cannot_be_activated_over_mcp() {
        let app = TestApp::new();
        let id = created(&app).await;
        let call = json!({
            "method": "tools/call",
            "params": { "name": "activate_campaign", "arguments": { "campaign_id": id } }
        });

        let resp = app.request(as_other(&app, "/mcp", call)).await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        untouched(&app, &id).await;
    }
}

// ---------------------------------------------------------------------------
// CAMPAIGN_COMPLETED
// ---------------------------------------------------------------------------

mod campaign_completed {
    use super::*;
    use logisticos_marketing::{
        bootstrap::handle_campaign_completed,
        domain::entities::{Channel, MessageTemplate, TargetingRule},
    };

    /// The campaign as stored after the engagement service reported `event`.
    async fn completed_by(mut event: Value) -> Campaign {
        let repo = Arc::new(MockCampaignRepo::default());
        let svc = CampaignService::new(repo.clone(), Arc::new(MockPublisher::default()));
        let campaign = Campaign::new(
            TenantId::new(),
            "Sale".into(),
            None,
            Channel::Sms,
            MessageTemplate { template_id: "t".into(), subject: None, variables: json!({}) },
            TargetingRule::default(),
            Uuid::new_v4(),
        );
        repo.save(&campaign).await.expect("save");
        event["campaign_id"] = campaign.id.inner().to_string().into();

        handle_campaign_completed(&event, &svc).await;

        repo.find_by_id(&campaign.id).await.expect("find").expect("campaign")
    }

    #[tokio::test]
    async fn stores_how_many_were_skipped() {
        let stored = completed_by(json!({ "total_sent": 1, "total_skipped": 2 })).await;
        assert_eq!(stored.status, CampaignStatus::Completed);
        assert_eq!((stored.total_sent, stored.total_skipped), (1, 2));
    }

    #[tokio::test]
    async fn an_event_without_the_number_stores_none_skipped() {
        let stored = completed_by(json!({ "total_sent": 3 })).await;
        assert_eq!((stored.total_sent, stored.total_skipped), (3, 0));
    }
}
