//! Partner documents: the partner's own upload, where the partner is always the
//! one named by the token's `pid` claim, and the internal list the carrier
//! service reads.

use std::sync::Arc;
use axum::{extract::{Path, Query, State}, Json};
use chrono::Utc;
use logisticos_auth::claims::Claims;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::{partner_access, PartnerAccess};
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::http::AppState;
use crate::api::http::upload::{
    check_expiry, ensure_partner_type, parse_upload, resolve_document_type, store_upload_of_type,
    UploadDocumentRequest,
};
use crate::application::services::DocumentActor;

/// The partner this caller may upload for: the token's `pid`, for a login that
/// may manage its own partner.
fn uploading_partner(claims: &Claims) -> Result<Uuid, AppError> {
    if !claims.has_permission(permissions::CARRIERS_MANAGE_OWN) {
        return Err(AppError::Forbidden { resource: permissions::CARRIERS_MANAGE_OWN.to_owned() });
    }
    let PartnerAccess::Scoped(partner_id) = partner_access(claims)? else {
        return Err(AppError::PartnerContextRequired);
    };
    Ok(partner_id)
}

/// POST /partner/documents/upload: upload and submit one document.
pub async fn upload(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UploadDocumentRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let partner_id = uploading_partner(&claims)?;

    // Every check comes before anything is written or stored.
    let doc_type = resolve_document_type(
        state.compliance.doc_types.as_ref(),
        req.document_type_id,
        req.document_type_code.as_deref(),
    ).await?;
    ensure_partner_type(&doc_type)?;
    let expiry = parse_upload(&req)?.expiry_date;
    check_expiry(&doc_type, expiry, Utc::now().date_naive())?;

    // A partner may work in more than one country. The profile keeps the
    // country of its first document.
    let profile = state.compliance
        .ensure_profile(claims.tenant_id, "partner", partner_id, &doc_type.jurisdiction)
        .await?;
    let stored = store_upload_of_type(&state, claims.tenant_id, doc_type.id, req).await?;

    let doc = state.compliance.submit_document(
        profile.id,
        stored.document_type_id,
        stored.document_number,
        stored.issue_date,
        stored.expiry_date,
        stored.file_url,
        DocumentActor::Partner(claims.user_id),
    ).await?;

    Ok(Json(serde_json::json!({ "data": { "id": doc.id, "status": doc.status } })))
}

#[derive(Deserialize)]
pub struct CompanyQuery { pub tenant_id: Uuid }

/// GET /v1/internal/compliance/partners/:carrier_id/documents?tenant_id=: every
/// document of one partner in one company, replaced ones too, newest first.
/// The caller is a service; the internal secret guards the route.
pub async fn internal_documents(
    Path(carrier_id): Path<Uuid>,
    Query(query): Query<CompanyQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let Some(profile) = state.compliance.profiles
        .find_by_entity(query.tenant_id, "partner", carrier_id)
        .await?
    else {
        return Ok(Json(serde_json::json!({ "data": [] })));
    };
    let mut documents = state.compliance.documents.list_by_profile(profile.id).await?;
    documents.sort_by_key(|d| std::cmp::Reverse(d.submitted_at));
    let types = state.compliance.doc_types.list_all().await?;

    let rows = documents
        .iter()
        .map(|d| {
            let doc_type = types
                .iter()
                .find(|t| t.id == d.document_type_id)
                .ok_or_else(|| anyhow::anyhow!("document {} has an unknown type", d.id))?;
            Ok(serde_json::json!({
                "id": d.id,
                "code": doc_type.code,
                "name": doc_type.name,
                "status": d.status,
                "expiry_date": d.expiry_date,
                "rejection_reason": d.rejection_reason,
                "submitted_at": d.submitted_at,
            }))
        })
        .collect::<Result<Vec<_>, AppError>>()?;

    Ok(Json(serde_json::json!({ "data": rows })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, Once};

    use async_trait::async_trait;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use chrono::{Duration, NaiveDate};
    use logisticos_auth::internal;
    use logisticos_auth::jwt::JwtService;
    use tower::ServiceExt;

    use crate::api::http::router;
    use crate::application::services::ComplianceService;
    use crate::config::StorageConfig;
    use crate::domain::entities::{
        ComplianceAuditLog, ComplianceProfile, ComplianceStatus, DocumentStatus, DocumentType,
        DriverDocument,
    };
    use crate::domain::repositories::{
        AuditLogRepository, ComplianceProfileRepository, DocumentTypeRepository,
        DriverDocumentRepository, PendingReviewItem,
    };
    use crate::infrastructure::messaging::ComplianceProducer;
    use crate::infrastructure::storage::DocumentStorage;

    const SECRET: &str = "test-internal-secret";

    struct Profiles(Vec<ComplianceProfile>);

    #[async_trait]
    impl ComplianceProfileRepository for Profiles {
        async fn find_by_entity(&self, tenant_id: Uuid, entity_type: &str, entity_id: Uuid)
            -> anyhow::Result<Option<ComplianceProfile>>
        {
            Ok(self.0.iter()
                .find(|p| p.tenant_id == tenant_id && p.entity_type == entity_type && p.entity_id == entity_id)
                .cloned())
        }
        async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<ComplianceProfile>> {
            Ok(self.0.iter().find(|p| p.id == id).cloned())
        }
        async fn list_by_tenant(&self, _: Uuid, _: Option<&str>, _: i64, _: i64)
            -> anyhow::Result<Vec<ComplianceProfile>> { Ok(self.0.clone()) }
        async fn save(&self, _: &ComplianceProfile) -> anyhow::Result<()> { Ok(()) }
    }

    struct Docs(Mutex<Vec<DriverDocument>>);

    #[async_trait]
    impl DriverDocumentRepository for Docs {
        async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<DriverDocument>> {
            Ok(self.0.lock().unwrap().iter().find(|d| d.id == id).cloned())
        }
        async fn list_by_profile(&self, profile_id: Uuid) -> anyhow::Result<Vec<DriverDocument>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|d| d.compliance_profile_id == profile_id)
                .cloned()
                .collect())
        }
        async fn find_expiring(&self, _: i32) -> anyhow::Result<Vec<DriverDocument>> { Ok(vec![]) }
        async fn find_expired(&self) -> anyhow::Result<Vec<DriverDocument>> { Ok(vec![]) }
        async fn list_pending_review(&self, _: Option<Uuid>, _: i64, _: i64)
            -> anyhow::Result<Vec<PendingReviewItem>> { Ok(vec![]) }
        async fn save(&self, _: &DriverDocument) -> anyhow::Result<()> {
            anyhow::bail!("a refused caller must not write a document")
        }
    }

    struct Types(Vec<DocumentType>);

    #[async_trait]
    impl DocumentTypeRepository for Types {
        async fn find_by_code(&self, code: &str) -> anyhow::Result<Option<DocumentType>> {
            Ok(self.0.iter().find(|t| t.code == code).cloned())
        }
        async fn list_required_for(&self, _: &str, _: &str) -> anyhow::Result<Vec<DocumentType>> { Ok(vec![]) }
        async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<DocumentType>> {
            Ok(self.0.iter().find(|t| t.id == id).cloned())
        }
        async fn list_all(&self) -> anyhow::Result<Vec<DocumentType>> { Ok(self.0.clone()) }
    }

    struct Audit;

    #[async_trait]
    impl AuditLogRepository for Audit {
        async fn append(&self, _: &ComplianceAuditLog) -> anyhow::Result<()> { Ok(()) }
        async fn list_by_profile(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<ComplianceAuditLog>> { Ok(vec![]) }
    }

    /// One company with one partner profile holding a replaced document and its
    /// replacement, and one driver profile holding a document.
    struct World {
        app:     Router,
        jwt:     Arc<JwtService>,
        tenant:  Uuid,
        partner: Uuid,
        driver:  Uuid,
        profile: Uuid,
        old_doc: Uuid,
        new_doc: Uuid,
    }

    fn profile(tenant_id: Uuid, entity_type: &str, entity_id: Uuid) -> ComplianceProfile {
        ComplianceProfile {
            id: Uuid::new_v4(), tenant_id, entity_type: entity_type.into(), entity_id,
            overall_status: ComplianceStatus::UnderReview, jurisdiction: "PH".into(),
            last_reviewed_at: None, reviewed_by: None, suspended_at: None,
            created_at: Utc::now(), updated_at: Utc::now(),
        }
    }

    fn document(profile_id: Uuid, type_id: Uuid, status: DocumentStatus, age_days: i64) -> DriverDocument {
        let at = Utc::now() - Duration::days(age_days);
        DriverDocument {
            id: Uuid::new_v4(), compliance_profile_id: profile_id, document_type_id: type_id,
            document_number: "DOC-1".into(), issue_date: None,
            expiry_date: NaiveDate::from_ymd_opt(2030, 1, 31),
            file_url: "s3://bucket/key".into(), status,
            rejection_reason: None, reviewed_by: None, reviewed_at: None,
            submitted_at: at, updated_at: at,
        }
    }

    async fn world() -> World {
        // Report mode is what production runs. Every test sets the same values.
        static ENV: Once = Once::new();
        ENV.call_once(|| {
            std::env::set_var(internal::SECRET_ENV, SECRET);
            std::env::set_var(internal::MODE_ENV, "report");
        });

        let (tenant, partner, driver) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let doc_type = DocumentType {
            id: Uuid::new_v4(), code: "PH_TEST".into(), jurisdiction: "PH".into(),
            applicable_to: vec!["partner".into()], name: "Test Permit".into(), description: None,
            is_required: false, has_expiry: true, warn_days_before: 30, grace_period_days: 0,
            vehicle_classes: None,
        };
        let partner_profile = profile(tenant, "partner", partner);
        let driver_profile = profile(tenant, "driver", driver);
        let mut old = document(partner_profile.id, doc_type.id, DocumentStatus::Superseded, 10);
        old.rejection_reason = Some("blurred".into());
        let new = document(partner_profile.id, doc_type.id, DocumentStatus::Submitted, 1);
        let other = document(driver_profile.id, doc_type.id, DocumentStatus::Submitted, 1);
        let (profile_id, old_doc, new_doc) = (partner_profile.id, old.id, new.id);

        let kafka = logisticos_events::producer::KafkaProducer::new("127.0.0.1:1")
            .expect("a producer is created without connecting");
        let compliance = Arc::new(ComplianceService::new(
            Arc::new(Profiles(vec![partner_profile, driver_profile])),
            // Oldest first, so the order in the answer is the route's doing.
            Arc::new(Docs(Mutex::new(vec![old, new, other]))),
            Arc::new(Types(vec![doc_type])),
            Arc::new(Audit),
            Arc::new(ComplianceProducer::new(Arc::new(kafka))),
        ));
        // An R2-looking endpoint skips the bucket check, so nothing is called.
        let storage = DocumentStorage::new(&StorageConfig {
            endpoint: "http://r2.cloudflarestorage.com.invalid".into(),
            bucket: "test".into(),
            access_key: "0".repeat(32),
            secret_key: "0".repeat(64),
            region: Some("auto".into()),
            force_path_style: None,
        }).await.expect("storage");
        let jwt = Arc::new(JwtService::new("test-jwt-secret-of-at-least-32-characters", 3600, 3600));
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("a lazy pool does not connect");
        let app = router(Arc::new(AppState {
            compliance, jwt: Arc::clone(&jwt), storage: Arc::new(storage), pool,
        }));
        World { app, jwt, tenant, partner, driver, profile: profile_id, old_doc, new_doc }
    }

    async fn send(app: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
        let response = app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    fn list_request(tenant: Uuid, id: Uuid, secret: Option<&str>) -> Request<Body> {
        let mut req = Request::builder()
            .uri(format!("/v1/internal/compliance/partners/{id}/documents?tenant_id={tenant}"));
        if let Some(s) = secret {
            req = req.header(internal::HEADER, s);
        }
        req.body(Body::empty()).expect("request")
    }

    #[tokio::test]
    async fn the_document_list_needs_the_internal_secret_even_in_report_mode() {
        let w = world().await;
        for secret in [None, Some(""), Some("wrong")] {
            let (status, body) = send(&w.app, list_request(w.tenant, w.partner, secret)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{secret:?}");
            // The guard's own refusal, not the sign-in layer's.
            assert_eq!(body["error"]["code"], "internal_secret_required", "{secret:?}");
        }
    }

    #[tokio::test]
    async fn the_document_list_includes_replaced_documents() {
        let w = world().await;
        let (status, body) = send(&w.app, list_request(w.tenant, w.partner, Some(SECRET))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["data"].as_array().expect("rows");
        assert_eq!(rows.len(), 2, "{body}");
        assert_eq!(rows[0]["id"], serde_json::json!(w.new_doc));
        assert_eq!(rows[0]["status"], "submitted");
        assert_eq!(rows[1]["id"], serde_json::json!(w.old_doc));
        assert_eq!(rows[1]["status"], "superseded");
        assert_eq!(rows[1]["code"], "PH_TEST");
        assert_eq!(rows[1]["name"], "Test Permit");
        assert_eq!(rows[1]["expiry_date"], "2030-01-31");
        assert_eq!(rows[1]["rejection_reason"], "blurred");
        assert!(rows[1]["submitted_at"].is_string());
        // The stored file's address and number stay here.
        assert_eq!(rows[1].as_object().expect("object").len(), 7, "{body}");
    }

    #[tokio::test]
    async fn the_document_list_is_empty_for_anyone_but_that_partner_in_that_company() {
        let w = world().await;
        for (tenant, id) in [
            (Uuid::new_v4(), w.partner), // another company
            (w.tenant, Uuid::new_v4()),  // a partner with no profile
            (w.tenant, w.driver),        // a driver's id
        ] {
            let (status, body) = send(&w.app, list_request(tenant, id, Some(SECRET))).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["data"], serde_json::json!([]));
        }
    }

    /// Every admin route, so one added without the lock is easy to spot here.
    fn admin_requests(w: &World) -> Vec<(&'static str, String, serde_json::Value)> {
        let (p, d, partner) = (w.profile, w.new_doc, w.partner);
        let base = "/api/v1/compliance/admin";
        let none = serde_json::Value::Null;
        vec![
            ("GET", format!("{base}/queue"), none.clone()),
            ("GET", format!("{base}/document-types"), none.clone()),
            ("GET", format!("{base}/documents/{d}/content"), none.clone()),
            ("GET", format!("{base}/profiles"), none.clone()),
            ("GET", format!("{base}/profiles/by-entity/partner/{partner}"), none.clone()),
            ("GET", format!("{base}/profiles/{p}"), none.clone()),
            ("POST", format!("{base}/documents/{d}/approve"), none),
            ("POST", format!("{base}/documents/{d}/reject"), serde_json::json!({ "reason": "no" })),
            ("POST", format!("{base}/profiles/{p}/documents"), serde_json::json!({
                "document_type_code": "PH_TEST", "document_number": "X", "file_base64": "JVBERi0=",
                "content_type": "application/pdf", "expiry_date": "2030-01-31",
            })),
            ("POST", format!("{base}/profiles/{p}/suspend"), serde_json::json!({})),
            ("POST", format!("{base}/profiles/{p}/reinstate"), serde_json::Value::Null),
        ]
    }

    fn admin_token(w: &World, roles: &[&str], pid: Option<Uuid>) -> String {
        let c = Claims::new(
            Uuid::new_v4(), w.tenant, "demo".into(), "growth".into(), "x@example.com".into(),
            roles.iter().map(|r| (*r).to_owned()).collect(),
            vec![permissions::COMPLIANCE_REVIEW.into(), permissions::COMPLIANCE_ADMIN.into()],
            3600,
        )
        .with_partner(pid);
        w.jwt.issue_access_token(c).expect("token")
    }

    fn with_token(method: &str, uri: &str, body: &serde_json::Value, token: &str) -> Request<Body> {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        match body {
            serde_json::Value::Null => req.body(Body::empty()),
            json => req.header("content-type", "application/json").body(Body::from(json.to_string())),
        }
        .expect("request")
    }

    #[tokio::test]
    async fn a_partner_login_with_an_admin_role_cannot_review() {
        let w = world().await;
        // With a partner id, and a partner role that has lost its partner id.
        for (roles, pid) in [(&["admin"][..], Some(w.partner)), (&["admin", "partner"][..], None)] {
            let token = admin_token(&w, roles, pid);
            for (method, uri, body) in admin_requests(&w) {
                let (status, answer) = send(&w.app, with_token(method, &uri, &body, &token)).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} {roles:?}: {answer}");
            }
        }
    }

    #[tokio::test]
    async fn company_staff_still_review() {
        let w = world().await;
        let token = admin_token(&w, &["admin"], None);
        let uri = "/api/v1/compliance/admin/queue";
        let (status, answer) = send(&w.app, with_token("GET", uri, &serde_json::Value::Null, &token)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    fn claims(permissions: &[&str], pid: Option<Uuid>) -> Claims {
        Claims::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "demo".into(),
            "growth".into(),
            "x@example.com".into(),
            vec!["partner".into()],
            permissions.iter().map(|p| (*p).to_owned()).collect(),
            3600,
        )
        .with_partner(pid)
    }

    #[test]
    fn a_login_without_the_permission_may_not_upload() {
        let c = claims(&[], Some(Uuid::new_v4()));
        assert!(matches!(uploading_partner(&c), Err(AppError::Forbidden { .. })));
    }

    #[test]
    fn a_login_without_a_partner_may_not_upload() {
        let c = claims(&[permissions::CARRIERS_MANAGE_OWN], None);
        assert!(matches!(uploading_partner(&c), Err(AppError::PartnerContextRequired)));
    }

    #[test]
    fn the_partner_is_the_one_in_the_token() {
        let pid = Uuid::new_v4();
        let c = claims(&[permissions::CARRIERS_MANAGE_OWN], Some(pid));
        assert_eq!(uploading_partner(&c).expect("allowed"), pid);
    }
}
