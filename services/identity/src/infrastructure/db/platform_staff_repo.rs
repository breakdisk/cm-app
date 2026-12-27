use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::{
    entities::{PlatformStaff, StaffLevel},
    repositories::PlatformStaffRepository,
};

pub struct PgPlatformStaffRepository {
    pool: PgPool,
}

impl PgPlatformStaffRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    email: String,
    level: String,
    active: bool,
}

impl TryFrom<Row> for PlatformStaff {
    type Error = anyhow::Error;

    fn try_from(r: Row) -> anyhow::Result<Self> {
        let level = StaffLevel::parse(&r.level)
            .ok_or_else(|| anyhow::anyhow!("unknown staff level {}", r.level))?;
        Ok(Self { id: r.id, email: r.email, level, active: r.active })
    }
}

#[async_trait]
impl PlatformStaffRepository for PgPlatformStaffRepository {
    async fn find_active_by_email(&self, email: &str) -> anyhow::Result<Option<PlatformStaff>> {
        let row = sqlx::query_as::<_, Row>(
            "SELECT id, email, level, active FROM identity.platform_staff WHERE email = $1 AND active",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        row.map(PlatformStaff::try_from).transpose()
    }

    async fn find_active(&self, id: Uuid) -> anyhow::Result<Option<PlatformStaff>> {
        let row = sqlx::query_as::<_, Row>(
            "SELECT id, email, level, active FROM identity.platform_staff WHERE id = $1 AND active",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(PlatformStaff::try_from).transpose()
    }

    async fn bind_sign_in(&self, id: Uuid, firebase_uid: &str) -> anyhow::Result<bool> {
        // One statement: of two first sign-ins, the second waits for the row and
        // then finds it linked.
        let updated = sqlx::query(
            "UPDATE identity.platform_staff SET firebase_uid = $2, last_login_at = now()
             WHERE id = $1 AND active AND (firebase_uid IS NULL OR firebase_uid = $2)",
        )
        .bind(id)
        .bind(firebase_uid)
        .execute(&self.pool)
        .await;
        match updated {
            Ok(done) => Ok(done.rows_affected() == 1),
            // The identity is linked to another person.
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}
