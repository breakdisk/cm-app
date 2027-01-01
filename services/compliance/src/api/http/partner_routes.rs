//! Routes a partner uses for its own documents. The partner is always the one
//! named by the token's `pid` claim, never a value from the request.

use std::sync::Arc;
use axum::{extract::State, Json};
use chrono::Utc;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::partner::{partner_access, PartnerAccess};
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use crate::api::http::AppState;
use crate::api::http::upload::{
    check_expiry, ensure_partner_type, parse_date, resolve_document_type, store_upload_of_type,
    UploadDocumentRequest,
};
use crate::application::services::DocumentActor;

/// POST /partner/documents/upload: upload and submit one document.
pub async fn upload(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Json(req): Json<UploadDocumentRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !claims.has_permission(permissions::CARRIERS_MANAGE_OWN) {
        return Err(AppError::Forbidden { resource: permissions::CARRIERS_MANAGE_OWN.to_owned() });
    }
    let PartnerAccess::Scoped(partner_id) = partner_access(&claims)? else {
        return Err(AppError::PartnerContextRequired);
    };

    // Both checks come before anything is written or stored.
    let doc_type = resolve_document_type(
        state.compliance.doc_types.as_ref(),
        req.document_type_id,
        req.document_type_code.as_deref(),
    ).await?;
    ensure_partner_type(&doc_type)?;
    check_expiry(&doc_type, parse_date(req.expiry_date.clone())?, Utc::now().date_naive())?;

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
