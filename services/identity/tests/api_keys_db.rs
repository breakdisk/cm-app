//! API keys against a real database. Skipped locally when DATABASE_URL is
//! unset; fatal in CI.

use chrono::Utc;
use logisticos_identity::domain::{entities::ApiKey, repositories::ApiKeyRepository};
use logisticos_identity::infrastructure::db::PgApiKeyRepository;
use logisticos_types::{ApiKeyId, TenantId, UserId};
use sqlx::PgPool;
use uuid::Uuid;

#[tokio::test]
async fn a_key_is_stored_with_its_maker_and_its_last_use() {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; this test must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return;
    };
    let pool = PgPool::connect(&db).await.expect("connect");
    let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'Acme', $2, 'o@test.invalid')")
        .bind(tenant).bind(format!("t-{}", tenant.simple())).execute(&pool).await.expect("tenant");
    sqlx::query(
        "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
         VALUES ($1, $2, $3, 'x', 'F', 'L', '{admin}', TRUE)")
        .bind(user).bind(tenant).bind(format!("u-{}@test.invalid", user.simple())).execute(&pool).await.expect("user");

    let repo = PgApiKeyRepository::new(pool.clone());
    let hash = format!("{:x}{:x}", Uuid::new_v4().as_u128(), Uuid::new_v4().as_u128());
    let key = ApiKey {
        id: ApiKeyId::new(),
        tenant_id: TenantId::from_uuid(tenant),
        name: "Shop".into(),
        key_hash: hash.clone(),
        key_prefix: "lsk_live_ab1".into(),
        scopes: vec!["shipments:read".into()],
        is_active: true,
        expires_at: None,
        last_used_at: None,
        created_at: Utc::now(),
        created_by: Some(UserId::from_uuid(user)),
    };
    repo.save(&key).await.expect("save");
    repo.used_now(&key.id).await.expect("used");

    let found = repo.find_by_hash(&hash).await.expect("find").expect("there");
    assert_eq!(found.created_by.expect("maker").inner(), user);
    assert!(found.last_used_at.is_some());
    assert_eq!(repo.list_by_tenant(&key.tenant_id).await.expect("list").len(), 1);

    repo.revoke(&key.id).await.expect("revoke");
    assert!(repo.find_by_hash(&hash).await.expect("find").is_none());
}
