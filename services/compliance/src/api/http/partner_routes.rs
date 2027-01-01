//! Routes a partner uses for its own documents. The partner is always the one
//! named by the token's `pid` claim, never a value from the request.

use std::sync::Arc;
use axum::{extract::State, Json};
use chrono::Utc;
use logisticos_auth::claims::Claims;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::{partner_access, PartnerAccess};
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;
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

#[cfg(test)]
mod tests {
    use super::*;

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
