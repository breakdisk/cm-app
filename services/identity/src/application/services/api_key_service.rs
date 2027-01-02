use std::sync::Arc;
use logisticos_auth::{claims::Claims, rbac::API_KEY_SCOPES};
use rand::{rngs::OsRng, RngCore};
use sha2::{Sha256, Digest};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{ApiKeyId, TenantId, UserId};
use validator::Validate;
use crate::{
    application::commands::{CreateApiKeyCommand, CreateApiKeyResult},
    domain::{entities::ApiKey, repositories::ApiKeyRepository},
};

pub struct ApiKeyService {
    api_key_repo: Arc<dyn ApiKeyRepository>,
}

impl ApiKeyService {
    pub fn new(api_key_repo: Arc<dyn ApiKeyRepository>) -> Self {
        Self { api_key_repo }
    }

    /// Generate a new API key, store its hash, and return the raw key once (never again).
    /// Key format: `lsk_live_<32 random hex chars>` — 40 chars total, unambiguous prefix.
    /// `maker` can only give the key what they may do themselves.
    pub async fn create(&self, maker: &Claims, cmd: CreateApiKeyCommand) -> AppResult<CreateApiKeyResult> {
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
        if cmd.scopes.is_empty() || !cmd.scopes.iter().all(|s| API_KEY_SCOPES.contains(&s.as_str())) {
            return Err(AppError::Validation(format!(
                "An API key can be given one or more of: {}", API_KEY_SCOPES.join(", ")
            )));
        }
        if let Some(missing) = cmd.scopes.iter().find(|s| !maker.has_permission(s)) {
            return Err(AppError::Forbidden { resource: missing.clone() });
        }
        let tenant_id = TenantId::from_uuid(maker.tenant_id);
        // Generate 16 cryptographically random bytes → 32-char hex string
        let raw_suffix = generate_secure_hex(16);
        let raw_key = format!("lsk_live_{raw_suffix}");

        // Store only the SHA-256 hash — the raw key is never written to DB
        let key_hash = sha256_hex(&raw_key);

        // Prefix is the first 12 chars for display in the UI ("lsk_live_ab12")
        let key_prefix = raw_key[..12.min(raw_key.len())].to_string();

        let expires_at = cmd.expires_in_days.map(|days| {
            chrono::Utc::now() + chrono::Duration::days(days as i64)
        });

        let api_key = ApiKey {
            id:           ApiKeyId::new(),
            tenant_id:    tenant_id.clone(),
            name:         cmd.name,
            key_hash,
            key_prefix:   key_prefix.clone(),
            scopes:       cmd.scopes.clone(),
            is_active:    true,
            expires_at,
            last_used_at: None,
            created_at:   chrono::Utc::now(),
            created_by:   Some(UserId::from_uuid(maker.user_id)),
        };

        self.api_key_repo.save(&api_key).await.map_err(AppError::Internal)?;

        tracing::info!(
            key_id = %api_key.id,
            tenant_id = %tenant_id,
            name = %api_key.name,
            "API key created"
        );

        Ok(CreateApiKeyResult {
            key_id:     api_key.id.inner(),
            raw_key,    // Only time the raw key is exposed — client MUST store it
            key_prefix,
            scopes:     cmd.scopes,
            expires_at: expires_at.map(|e| e.to_rfc3339()),
        })
    }

    pub async fn list(&self, tenant_id: &TenantId) -> AppResult<Vec<ApiKey>> {
        self.api_key_repo.list_by_tenant(tenant_id).await.map_err(AppError::Internal)
    }

    pub async fn revoke(&self, tenant_id: &TenantId, key_id: &ApiKeyId) -> AppResult<()> {
        // Load and validate ownership before revoking — prevent cross-tenant revocation
        let keys = self.api_key_repo.list_by_tenant(tenant_id).await.map_err(AppError::Internal)?;
        let belongs_to_tenant = keys.iter().any(|k| &k.id == key_id);
        if !belongs_to_tenant {
            return Err(AppError::NotFound { resource: "ApiKey", id: key_id.inner().to_string() });
        }

        self.api_key_repo.revoke(key_id).await.map_err(AppError::Internal)?;
        tracing::info!(key_id = %key_id, tenant_id = %tenant_id, "API key revoked");
        Ok(())
    }

    /// The key and the person it works for. One answer for every key that does
    /// not work, so the caller learns nothing about the others.
    pub async fn authenticate(&self, raw_key: &str) -> AppResult<(ApiKey, UserId)> {
        let found = self.api_key_repo
            .find_by_hash(&sha256_hex(raw_key)).await
            .map_err(AppError::Internal)?
            .filter(ApiKey::is_valid);
        let refused = || AppError::Unauthorized("Invalid API key".into());
        let key = found.ok_or_else(refused)?;
        let maker = key.created_by.clone().ok_or_else(refused)?;

        if let Err(e) = self.api_key_repo.used_now(&key.id).await {
            tracing::warn!(error = %e, key_id = %key.id, "could not note when an API key was used");
        }
        Ok((key, maker))
    }
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// `n` bytes from the operating system's random source, in hex.
fn generate_secure_hex(n: usize) -> String {
    let mut bytes = vec![0_u8; n];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
