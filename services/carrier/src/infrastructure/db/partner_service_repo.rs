//! Partners' services and their history. A MicroHub is not a partner, and every
//! read is within one tenant.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{de::DeserializeOwned, Serialize};
use sqlx::{types::Json, PgPool};
use uuid::Uuid;

use super::NOT_A_STORE;
use crate::domain::partner_services::{
    Country, Details, Facts, PartnerService, Proof, ProofRule, Service, ServiceEvent,
};

#[async_trait]
pub trait PartnerServiceRepository: Send + Sync {
    /// Every partner of the tenant, or one of them, each with its services.
    async fn facts(&self, tenant: Uuid, carrier: Option<Uuid>) -> anyhow::Result<Vec<Facts>>;

    /// The row and its history entry, in one transaction. `false` when
    /// `expected` is old (0 means there is no row yet); nothing is written.
    async fn save(&self, next: &PartnerService, expected: i32, action: &str, by: Uuid) -> anyhow::Result<bool>;

    /// The history of one service, oldest first.
    async fn events(&self, tenant: Uuid, carrier: Uuid, service: Service) -> anyhow::Result<Vec<ServiceEvent>>;

    async fn proof_rules(&self, service: Service, country: Country) -> anyhow::Result<Vec<ProofRule>>;
}

/// The reason a history entry records: only what this move brought. The row
/// keeps the company's last reason through later moves, which are not its own.
/// A move that gives a reason is a decision, so it changes `decided_at`, which
/// the database keeps to the microsecond.
pub(crate) fn reason_of_move<'a>(before: Option<&PartnerService>, next: &'a PartnerService) -> Option<&'a str> {
    let micros = |s: &PartnerService| s.decided_at.map(|at| at.timestamp_micros());
    next.reason.as_deref().filter(|_| before.and_then(micros) != micros(next))
}

/// The word stored for one of the enums: the same as in JSON.
fn word(value: impl Serialize) -> anyhow::Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => anyhow::bail!("not a word: {other}"),
    }
}

fn from_word<T: DeserializeOwned>(text: String) -> anyhow::Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(text))?)
}

const COLUMNS: &str = "tenant_id, carrier_id, service, status, paused, details, pending_details, proof, \
    valid_until, carried_over, reason, version, submitted_at, decided_by, decided_at";

#[derive(sqlx::FromRow)]
struct Row {
    tenant_id:       Uuid,
    carrier_id:      Uuid,
    service:         String,
    status:          String,
    paused:          bool,
    details:         Json<Details>,
    pending_details: Option<Json<Details>>,
    proof:           Json<Vec<Proof>>,
    valid_until:     Option<NaiveDate>,
    carried_over:    bool,
    reason:          Option<String>,
    version:         i32,
    submitted_at:    Option<DateTime<Utc>>,
    decided_by:      Option<Uuid>,
    decided_at:      Option<DateTime<Utc>>,
}

impl TryFrom<Row> for PartnerService {
    type Error = anyhow::Error;

    fn try_from(r: Row) -> anyhow::Result<Self> {
        Ok(Self {
            tenant_id:       r.tenant_id,
            carrier_id:      r.carrier_id,
            service:         from_word(r.service)?,
            status:          from_word(r.status)?,
            paused:          r.paused,
            details:         r.details.0,
            pending_details: r.pending_details.map(|d| d.0),
            proof:           r.proof.0,
            valid_until:     r.valid_until,
            carried_over:    r.carried_over,
            reason:          r.reason,
            version:         r.version,
            submitted_at:    r.submitted_at,
            decided_by:      r.decided_by,
            decided_at:      r.decided_at,
        })
    }
}

pub struct PgPartnerServiceRepository {
    pool: PgPool,
}

impl PgPartnerServiceRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl PartnerServiceRepository for PgPartnerServiceRepository {
    async fn facts(&self, tenant: Uuid, carrier: Option<Uuid>) -> anyhow::Result<Vec<Facts>> {
        let partners: Vec<(Uuid, String, bool, bool)> = sqlx::query_as(&format!(
            "SELECT carriers.id, carriers.name, carriers.status = 'active',
                    EXISTS (SELECT 1 FROM carrier.box_rate_cards card
                             WHERE card.carrier_id = carriers.id AND card.tenant_id = carriers.tenant_id)
             FROM carrier.carriers
             WHERE carriers.tenant_id = $1 AND ($2::uuid IS NULL OR carriers.id = $2) AND {NOT_A_STORE}
             ORDER BY carriers.name, carriers.id"
        ))
        .bind(tenant)
        .bind(carrier)
        .fetch_all(&self.pool)
        .await?;

        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM carrier.partner_services
             WHERE tenant_id = $1 AND ($2::uuid IS NULL OR carrier_id = $2)
             ORDER BY carrier_id, service"
        ))
        .bind(tenant)
        .bind(carrier)
        .fetch_all(&self.pool)
        .await?;

        let mut services: HashMap<Uuid, Vec<PartnerService>> = HashMap::new();
        for row in rows {
            services.entry(row.carrier_id).or_default().push(row.try_into()?);
        }
        Ok(partners
            .into_iter()
            .map(|(carrier_id, name, active, has_price_card)| Facts {
                carrier_id,
                name,
                active,
                has_price_card,
                services: services.remove(&carrier_id).unwrap_or_default(),
            })
            .collect())
    }

    async fn save(&self, next: &PartnerService, expected: i32, action: &str, by: Uuid) -> anyhow::Result<bool> {
        let service = word(next.service)?;
        let mut tx = self.pool.begin().await?;

        // Locked, so that the history's "before" is what the update replaces.
        let before: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM carrier.partner_services
             WHERE tenant_id = $1 AND carrier_id = $2 AND service = $3 FOR UPDATE"
        ))
        .bind(next.tenant_id)
        .bind(next.carrier_id)
        .bind(&service)
        .fetch_optional(&mut *tx)
        .await?;
        let before = before.map(PartnerService::try_from).transpose()?;

        // A first save needs a partner of the tenant, not a MicroHub: a wrong
        // row would stand in the real partner's way. Of two first saves, the
        // primary key lets one in.
        let statement = if expected == 0 {
            format!(
                "INSERT INTO carrier.partner_services (tenant_id, carrier_id, service, status, paused, details,
                    pending_details, proof, valid_until, carried_over, reason, version, submitted_at,
                    decided_by, decided_at)
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15
                 FROM carrier.carriers
                 WHERE carriers.id = $2 AND carriers.tenant_id = $1 AND {NOT_A_STORE} AND $16 = 0
                 ON CONFLICT (carrier_id, service) DO NOTHING"
            )
        } else {
            "UPDATE carrier.partner_services SET status = $4, paused = $5, details = $6,
                pending_details = $7, proof = $8, valid_until = $9, carried_over = $10, reason = $11,
                version = $12, submitted_at = $13, decided_by = $14, decided_at = $15, updated_at = now()
             WHERE tenant_id = $1 AND carrier_id = $2 AND service = $3 AND version = $16"
                .to_owned()
        };
        let written = sqlx::query(&statement)
            .bind(next.tenant_id)
            .bind(next.carrier_id)
            .bind(&service)
            .bind(word(next.status)?)
            .bind(next.paused)
            .bind(Json(&next.details))
            .bind(next.pending_details.as_ref().map(Json))
            .bind(Json(&next.proof))
            .bind(next.valid_until)
            .bind(next.carried_over)
            .bind(&next.reason)
            .bind(next.version)
            .bind(next.submitted_at)
            .bind(next.decided_by)
            .bind(next.decided_at)
            .bind(expected)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if written == 0 {
            return Ok(false);
        }

        sqlx::query(
            "INSERT INTO carrier.partner_service_events
                (tenant_id, carrier_id, service, version, action, before, after, reason, actor_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(next.tenant_id)
        .bind(next.carrier_id)
        .bind(&service)
        .bind(next.version)
        .bind(action)
        .bind(before.as_ref().map(Json))
        .bind(Json(next))
        .bind(reason_of_move(before.as_ref(), next))
        .bind(by)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn events(&self, tenant: Uuid, carrier: Uuid, service: Service) -> anyhow::Result<Vec<ServiceEvent>> {
        type EventRow = (i32, String, Option<String>, Uuid, Option<serde_json::Value>, serde_json::Value, DateTime<Utc>);
        let rows: Vec<EventRow> = sqlx::query_as(&format!(
            "SELECT e.version, e.action, e.reason, e.actor_id, e.before, e.after, e.created_at
             FROM carrier.partner_service_events e
             JOIN carrier.carriers ON carriers.id = e.carrier_id AND carriers.tenant_id = e.tenant_id
             WHERE e.tenant_id = $1 AND e.carrier_id = $2 AND e.service = $3 AND {NOT_A_STORE}
             ORDER BY e.version, e.created_at"
        ))
        .bind(tenant)
        .bind(carrier)
        .bind(word(service)?)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(version, action, reason, actor_id, before, after, created_at)| ServiceEvent {
                version, action, reason, actor_id, before, after, created_at,
            })
            .collect())
    }

    async fn proof_rules(&self, service: Service, country: Country) -> anyhow::Result<Vec<ProofRule>> {
        let rows: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT document_code, document_name, needs_end_date FROM carrier.service_proof_rules
             WHERE service = $1 AND country = $2
             ORDER BY document_code",
        )
        .bind(word(service)?)
        .bind(word(country)?)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(code, name, needs_end_date)| ProofRule { code, name, needs_end_date })
            .collect())
    }
}
