use async_trait::async_trait;
use sqlx::{PgPool, Row};
use logisticos_types::{TenantId, UserId};
use crate::domain::{
    entities::{User, STORE_ROLES},
    repositories::{apply_role_change, invite_conflict, InviteOutcome, RoleChange, UserRepository},
};

pub struct PgUserRepository {
    pool: PgPool,
}

impl PgUserRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct UserRow {
    id:             uuid::Uuid,
    tenant_id:      uuid::Uuid,
    email:          String,
    password_hash:  String,
    first_name:     String,
    last_name:      String,
    roles:          Vec<String>,
    is_active:      bool,
    email_verified: bool,
    phone_number:   Option<String>,
    last_login_at:  Option<chrono::DateTime<chrono::Utc>>,
    created_at:     chrono::DateTime<chrono::Utc>,
    updated_at:     chrono::DateTime<chrono::Utc>,
}

impl From<UserRow> for User {
    fn from(r: UserRow) -> Self {
        User {
            id:             UserId::from_uuid(r.id),
            tenant_id:      TenantId::from_uuid(r.tenant_id),
            email:          r.email,
            password_hash:  r.password_hash,
            first_name:     r.first_name,
            last_name:      r.last_name,
            roles:          r.roles,
            is_active:      r.is_active,
            email_verified: r.email_verified,
            phone_number:   r.phone_number,
            last_login_at:  r.last_login_at,
            created_at:     r.created_at,
            updated_at:     r.updated_at,
        }
    }
}

/// Serialises everything that decides who may hold an address.
pub(super) async fn lock_email(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, email: &str) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('identity.users.email:' || lower($1), 0))")
        .bind(email)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn holders_of(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, email: &str) -> anyhow::Result<Vec<User>> {
    let rows = sqlx::query_as::<_, UserRow>(
        r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                  roles, is_active, email_verified, phone_number,
                  last_login_at, created_at, updated_at
           FROM identity.users WHERE lower(email) = lower($1)"#
    )
    .bind(email)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(User::from).collect())
}

async fn upsert<'e>(db: impl sqlx::PgExecutor<'e>, user: &User) -> anyhow::Result<()> {
    sqlx::query(
        r#"INSERT INTO identity.users
               (id, tenant_id, email, password_hash, first_name, last_name,
                roles, is_active, email_verified, phone_number,
                last_login_at, created_at, updated_at)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
           ON CONFLICT (id) DO UPDATE SET
               email          = EXCLUDED.email,
               first_name     = EXCLUDED.first_name,
               last_name      = EXCLUDED.last_name,
               roles          = EXCLUDED.roles,
               is_active      = EXCLUDED.is_active,
               email_verified = EXCLUDED.email_verified,
               phone_number   = EXCLUDED.phone_number,
               last_login_at  = EXCLUDED.last_login_at,
               updated_at     = EXCLUDED.updated_at"#
    )
    .bind(user.id.inner())
    .bind(user.tenant_id.inner())
    .bind(&user.email)
    .bind(&user.password_hash)
    .bind(&user.first_name)
    .bind(&user.last_name)
    .bind(&user.roles)
    .bind(user.is_active)
    .bind(user.email_verified)
    .bind(&user.phone_number)
    .bind(user.last_login_at)
    .bind(user.created_at)
    .bind(user.updated_at)
    .execute(db)
    .await?;
    Ok(())
}

#[async_trait]
impl UserRepository for PgUserRepository {
    async fn find_by_id(&self, id: &UserId) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE id = $1"#
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn find_by_email(&self, tenant_id: &TenantId, email: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE tenant_id = $1 AND email = $2"#
        )
        .bind(tenant_id.inner())
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn find_by_email_global(&self, email: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE email = $1
               ORDER BY created_at DESC LIMIT 1"#
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn find_by_phone(&self, tenant_id: &TenantId, phone: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE tenant_id = $1 AND phone_number = $2"#
        )
        .bind(tenant_id.inner())
        .bind(phone)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn save(&self, user: &User) -> anyhow::Result<()> {
        upsert(&self.pool, user).await
    }

    async fn find_store_user_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users
               WHERE lower(email) = lower($1) AND roles && $2
               ORDER BY created_at DESC LIMIT 1"#
        )
        .bind(email.trim())
        .bind(STORE_ROLES)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn find_non_store_user_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users
               WHERE email = $1 AND NOT (roles && $2)
               ORDER BY created_at DESC LIMIT 1"#
        )
        .bind(email)
        .bind(STORE_ROLES)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(User::from))
    }

    async fn insert_invited(&self, user: &User) -> anyhow::Result<InviteOutcome> {
        let mut tx = self.pool.begin().await?;
        lock_email(&mut tx, &user.email).await?;
        let holders = holders_of(&mut tx, &user.email).await?;
        let claimed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM identity.users u
                              JOIN identity.auth_identities a ON a.user_id = u.id
                             WHERE lower(u.email) = lower($1) AND u.roles && $2)",
        )
        .bind(&user.email)
        .bind(STORE_ROLES)
        .fetch_one(&mut *tx)
        .await?;
        if let Some(refused) = invite_conflict(user, &holders, claimed) {
            return Ok(refused);
        }
        upsert(&mut *tx, user).await?;
        tx.commit().await?;
        Ok(InviteOutcome::Created)
    }

    async fn change_role(&self, tenant_id: &TenantId, id: &UserId, role: &str, assign: bool) -> anyhow::Result<RoleChange> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE id = $1 AND tenant_id = $2 FOR UPDATE"#
        )
        .bind(id.inner())
        .bind(tenant_id.inner())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(user) = row.map(User::from) else { return Ok(RoleChange::NotFound) };
        lock_email(&mut tx, &user.email).await?;
        let shared = holders_of(&mut tx, &user.email).await?.iter().any(|h| h.id != user.id);
        let change = apply_role_change(user, role, assign, shared);
        if let RoleChange::Changed(u) = &change {
            upsert(&mut *tx, u).await?;
            tx.commit().await?;
        }
        Ok(change)
    }

    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<User>> {
        let rows = sqlx::query_as::<_, UserRow>(
            r#"SELECT id, tenant_id, email, password_hash, first_name, last_name,
                      roles, is_active, email_verified, phone_number,
                      last_login_at, created_at, updated_at
               FROM identity.users WHERE tenant_id = $1 ORDER BY created_at ASC"#
        )
        .bind(tenant_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(User::from).collect())
    }

    async fn set_password(&self, id: &UserId, password_hash: &str) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let locked = sqlx::query("SELECT 1 FROM identity.users WHERE id = $1 FOR UPDATE")
            .bind(id.inner())
            .fetch_optional(&mut *tx)
            .await?;
        anyhow::ensure!(locked.is_some(), "no user {id} to set a password for");
        // Taken only now that the row is held: see `sessions_valid_from`.
        let now = chrono::Utc::now();
        sqlx::query(
            r#"UPDATE identity.users
               SET password_hash = $2, updated_at = $3, sessions_valid_from = $3
               WHERE id = $1"#
        )
        .bind(id.inner())
        .bind(password_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn record_login(
        &self,
        id: &UserId,
        verified_hash: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<bool> {
        let done = sqlx::query(
            r#"UPDATE identity.users
               SET last_login_at = $3, updated_at = $3
               WHERE id = $1 AND password_hash = $2 AND is_active"#
        )
        .bind(id.inner())
        .bind(verified_hash)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    async fn sessions_valid_from(&self, id: &UserId) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
        let value = sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            // FOR SHARE waits for a password change that is being committed.
            "SELECT sessions_valid_from FROM identity.users WHERE id = $1 FOR SHARE"
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(value.flatten())
    }
}

// ── Password reset token repository ──────────────────────────────────────────

pub struct PgPasswordResetTokenRepository {
    pool: PgPool,
}

impl PgPasswordResetTokenRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }

    pub async fn create_reset_token(&self, user_id: uuid::Uuid, tenant_id: uuid::Uuid, token_hash: &str) -> anyhow::Result<()> {
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(1);
        sqlx::query(
            r#"INSERT INTO identity.password_reset_tokens (user_id, tenant_id, token_hash, expires_at)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT (token_hash) DO NOTHING"#
        )
        .bind(user_id).bind(tenant_id).bind(token_hash).bind(expires_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn find_valid_by_token(&self, token_hash: &str) -> anyhow::Result<Option<(uuid::Uuid, uuid::Uuid)>> {
        let row = sqlx::query(
            r#"SELECT user_id, tenant_id FROM identity.password_reset_tokens
               WHERE token_hash = $1 AND used = false AND expires_at > NOW()"#
        )
        .bind(token_hash).fetch_optional(&self.pool).await?;
        Ok(row.map(|r| (r.get::<uuid::Uuid, _>("user_id"), r.get::<uuid::Uuid, _>("tenant_id"))))
    }

    pub async fn mark_used(&self, token_hash: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE identity.password_reset_tokens SET used = true WHERE token_hash = $1")
            .bind(token_hash).execute(&self.pool).await?;
        Ok(())
    }

    /// Atomically claims the token: marks it used in a single UPDATE RETURNING.
    /// Returns (user_id, tenant_id) if the token was valid and not yet used.
    /// Returns None if token was already used, expired, or not found.
    pub async fn claim_token(&self, token_hash: &str) -> anyhow::Result<Option<(uuid::Uuid, uuid::Uuid)>> {
        let row = sqlx::query(
            r#"UPDATE identity.password_reset_tokens
               SET used = true
               WHERE token_hash = $1
                 AND used = false
                 AND expires_at > NOW()
               RETURNING user_id, tenant_id"#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.get::<uuid::Uuid, _>("user_id"), r.get::<uuid::Uuid, _>("tenant_id"))))
    }
}

// ── Email verification token repository ──────────────────────────────────────

pub struct PgEmailVerificationTokenRepository {
    pool: PgPool,
}

impl PgEmailVerificationTokenRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }

    pub async fn create(&self, user_id: uuid::Uuid, tenant_id: uuid::Uuid, token_hash: &str) -> anyhow::Result<()> {
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(24);
        sqlx::query(
            r#"INSERT INTO identity.email_verification_tokens (user_id, tenant_id, token_hash, expires_at)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT (token_hash) DO NOTHING"#,
        )
        .bind(user_id).bind(tenant_id).bind(token_hash).bind(expires_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn find_valid(&self, token_hash: &str) -> anyhow::Result<Option<(uuid::Uuid, uuid::Uuid)>> {
        let row = sqlx::query(
            r#"SELECT user_id, tenant_id FROM identity.email_verification_tokens
               WHERE token_hash = $1 AND used = false AND expires_at > NOW()"#,
        )
        .bind(token_hash).fetch_optional(&self.pool).await?;
        Ok(row.map(|r| (r.get::<uuid::Uuid, _>("user_id"), r.get::<uuid::Uuid, _>("tenant_id"))))
    }

    pub async fn mark_used(&self, token_hash: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE identity.email_verification_tokens SET used = true WHERE token_hash = $1")
            .bind(token_hash).execute(&self.pool).await?;
        Ok(())
    }

    /// Atomically claims the token: marks it used in a single UPDATE RETURNING.
    /// Returns (user_id, tenant_id) if the token was valid and not yet used.
    /// Returns None if token was already used, expired, or not found.
    pub async fn claim_token(&self, token_hash: &str) -> anyhow::Result<Option<(uuid::Uuid, uuid::Uuid)>> {
        let row = sqlx::query(
            r#"UPDATE identity.email_verification_tokens
               SET used = true
               WHERE token_hash = $1
                 AND used = false
                 AND expires_at > NOW()
               RETURNING user_id, tenant_id"#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| (r.get::<uuid::Uuid, _>("user_id"), r.get::<uuid::Uuid, _>("tenant_id"))))
    }
}

// ── Driver invite token repository ───────────────────────────────────────────

pub struct PgDriverInviteTokenRepository {
    pool: PgPool,
}

impl PgDriverInviteTokenRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }

    /// Insert a new invite token row. `token_hash` is the SHA-256 hex of the raw HMAC sig.
    /// TTL is fixed at 72 hours. Conflict on `token_hash` is silently ignored (idempotent
    /// re-generation within the same signing window).
    pub async fn create(
        &self,
        id: uuid::Uuid,
        tenant_id: uuid::Uuid,
        user_id: uuid::Uuid,
        token_hash: &str,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO identity.driver_invite_tokens (id, tenant_id, user_id, token_hash, expires_at)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (token_hash) DO NOTHING"#,
        )
        .bind(id).bind(tenant_id).bind(user_id).bind(token_hash).bind(expires_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    /// Mark an invite token as used (called when the driver opens the deep link and lands
    /// on the OTP screen). Atomically checks expiry so expired tokens cannot be consumed.
    pub async fn claim(&self, token_hash: &str) -> anyhow::Result<Option<uuid::Uuid>> {
        let row = sqlx::query(
            r#"UPDATE identity.driver_invite_tokens
               SET used_at = NOW()
               WHERE token_hash = $1
                 AND used_at IS NULL
                 AND expires_at > NOW()
               RETURNING user_id"#,
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get::<uuid::Uuid, _>("user_id")))
    }
}
