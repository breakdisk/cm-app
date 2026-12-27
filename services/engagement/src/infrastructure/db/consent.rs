//! Each customer's yes or no to marketing messages
//! (`engagement.marketing_consents`).
//!
//! Rows are only ever added; the newest one for a phone or email is the answer.
//! Addresses are normalised here, on the way in and on the way to a lookup.

use chrono::{DateTime, Utc};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::api::http::inbox::normalise_address;

/// The `processed_events` topic under which a handled STOP reply is recorded.
const STOP_TOPIC: &str = "whatsapp.stop";

#[derive(Debug, sqlx::FromRow)]
pub struct Consent {
    pub granted: bool,
    pub at: DateTime<Utc>,
    pub wording: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Copy)]
pub enum Source {
    App,
    Reply,
    Staff,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::App => "app",
            Source::Reply => "reply",
            Source::Staff => "staff",
        }
    }
}

pub struct NewConsent {
    pub tenant_id: Uuid,
    pub account_id: Option<Uuid>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub granted: bool,
    pub source: Source,
    pub wording: Option<String>,
    pub actor_id: Option<Uuid>,
    pub ip_address: Option<String>,
    /// The phone on the profile, for a later STOP. Never read as a yes.
    pub profile_phone: Option<String>,
}

#[derive(Clone)]
pub struct ConsentDb {
    pool: PgPool,
}

impl ConsentDb {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The newest answer this company holds for any of the addresses.
    pub async fn latest(&self, tenant: Uuid, addresses: &[String]) -> anyhow::Result<Option<Consent>> {
        let addresses: Vec<String> = addresses.iter().filter_map(|a| normalise_address(a)).collect();
        if addresses.is_empty() {
            return Ok(None);
        }
        let found = sqlx::query_as(
            "SELECT granted, at, wording, source
               FROM engagement.marketing_consents
              WHERE tenant_id = $1 AND (phone = ANY($2) OR email = ANY($2))
              ORDER BY seq DESC
              LIMIT 1",
        )
        .bind(tenant)
        .bind(&addresses)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found)
    }

    /// Whether marketing may be sent: only on a yes.
    pub async fn allowed(&self, tenant: Uuid, addresses: &[String]) -> anyhow::Result<bool> {
        Ok(self.latest(tenant, addresses).await?.is_some_and(|c| c.granted))
    }

    /// Those of one person's addresses that have a yes of their own. None while
    /// the person's newest answer, under any of them, is a no.
    pub async fn yes_among(&self, tenant: Uuid, person: &[String]) -> anyhow::Result<Vec<String>> {
        let mut yes = Vec::new();
        if self.allowed(tenant, person).await? {
            for address in person {
                if self.allowed(tenant, std::slice::from_ref(address)).await? {
                    yes.push(address.clone());
                }
            }
        }
        Ok(yes)
    }

    pub async fn record(&self, new: NewConsent) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO engagement.marketing_consents
                (tenant_id, account_id, phone, email, granted, source, wording, actor_id, ip_address,
                 profile_phone)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(new.tenant_id)
        .bind(new.account_id)
        .bind(new.phone.as_deref().and_then(normalise_address))
        .bind(new.email.as_deref().and_then(normalise_address))
        .bind(new.granted)
        .bind(new.source.as_str())
        .bind(new.wording)
        .bind(new.actor_id)
        .bind(new.ip_address)
        .bind(new.profile_phone.as_deref().and_then(normalise_address))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A "no" in every company that has a row for this phone, for each account,
    /// phone and email that ever stood beside it, also on a profile. Says how many were written.
    pub async fn stop_everywhere(&self, phone: &str) -> anyhow::Result<u64> {
        stop_rows(&self.pool, phone).await
    }

    /// `stop_everywhere`, once per `event`: None if it was already handled.
    /// The claim and the rows commit together, so a STOP that could not be
    /// stored is not counted as handled.
    pub async fn stop_once(&self, event: Uuid, phone: &str) -> anyhow::Result<Option<u64>> {
        let mut tx = self.pool.begin().await?;
        let claimed = sqlx::query(
            "INSERT INTO engagement.processed_events (topic, event_id)
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(STOP_TOPIC)
        .bind(event)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if claimed == 0 {
            return Ok(None);
        }
        let written = stop_rows(&mut *tx, phone).await?;
        tx.commit().await?;
        Ok(Some(written))
    }
}

async fn stop_rows<'e>(db: impl PgExecutor<'e>, phone: &str) -> anyhow::Result<u64> {
    let Some(phone) = normalise_address(phone) else { return Ok(0) };
    let done = sqlx::query(
        "INSERT INTO engagement.marketing_consents
            (tenant_id, account_id, phone, email, granted, source)
         SELECT DISTINCT tenant_id, account_id, phone, email, FALSE, $2
           FROM engagement.marketing_consents
          WHERE phone = $1 OR profile_phone = $1",
    )
    .bind(phone)
    .bind(Source::Reply.as_str())
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}
