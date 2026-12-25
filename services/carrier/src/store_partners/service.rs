//! Store rules. Every change locks the profile row first, so a later version can
//! never carry older data.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{
    envelope::Event,
    payloads::{PartnerStoreRate, PartnerStoreUpdated},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::outbox::{self, StoreEvents};
use crate::infrastructure::{driver_ops_client::DriverOpsClient, identity_client::IdentityClient};

pub const MAX_DAILY_CAPACITY: i32 = 10_000;
pub const MAX_WEIGHT_G: i64 = 1_000_000;
pub const MAX_FEE_CENTS: i64 = 10_000_000;
const MAX_RATE_LEAD_DAYS: i64 = 366;
/// How far in the past a client clock may put `effective_from`.
const CLOCK_SKEW_MINUTES: i64 = 5;
/// Stores added by a tenant admin, rather than by another product.
const ORIGIN_ADMIN: &str = "admin";
pub const MEMBER_ROLES: [&str; 3] = ["store_manager", "store_clerk", "store_rider"];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewStore {
    pub idempotency_key: String,
    pub name:            String,
    pub contact_email:   String,
    #[serde(default)]
    pub contact_phone:   Option<String>,
    pub lat:             f64,
    pub lng:             f64,
    pub daily_capacity:  i32,
    pub max_weight_g:    i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorePatch {
    pub name:           Option<String>,
    pub contact_email:  Option<String>,
    pub contact_phone:  Option<String>,
    pub lat:            Option<f64>,
    pub lng:            Option<f64>,
    pub daily_capacity: Option<i32>,
    pub max_weight_g:   Option<i64>,
}

/// No currency field: it comes from the tenant's token.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRate {
    pub delivery_fee_cents:       i64,
    pub failed_attempt_fee_cents: i64,
    #[serde(default)]
    pub effective_from:           Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Rate {
    pub id:                       Uuid,
    pub delivery_fee_cents:       i64,
    pub failed_attempt_fee_cents: i64,
    pub currency:                 String,
    pub effective_from:           DateTime<Utc>,
    pub created_at:               DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct StoreRate {
    carrier_id: Uuid,
    #[sqlx(flatten)]
    rate:       Rate,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Store {
    pub carrier_id:     Uuid,
    pub name:           String,
    pub contact_email:  String,
    pub contact_phone:  Option<String>,
    pub status:         String,
    pub status_reason:  Option<String>,
    pub lat:            f64,
    pub lng:            f64,
    pub daily_capacity: i32,
    pub max_weight_g:   i64,
    pub version:        i64,
    pub created_at:     DateTime<Utc>,
    pub updated_at:     DateTime<Utc>,
    /// The rate in force now.
    #[sqlx(skip)]
    pub rate:           Option<Rate>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Member {
    pub user_id:   Uuid,
    pub role:      String,
    pub linked_at: DateTime<Utc>,
}

/// The statuses `to` may be entered from.
pub(super) fn entered_from(to: &str) -> Option<&'static [&'static str]> {
    match to {
        "active" => Some(&["applied", "paused", "suspended"]),
        "paused" => Some(&["active"]),
        "suspended" => Some(&["active", "paused"]),
        "offboarded" => Some(&["applied", "active", "paused", "suspended"]),
        _ => None,
    }
}

fn invalid(msg: impl Into<String>) -> AppError {
    AppError::Validation(msg.into())
}

fn not_found(id: Uuid) -> AppError {
    AppError::NotFound { resource: "MicroHub", id: id.to_string() }
}

fn text(field: &str, value: &str, max: usize) -> AppResult<String> {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > max {
        return Err(invalid(format!("{field} must be 1 to {max} characters")));
    }
    Ok(v.to_owned())
}

fn email(value: &str) -> AppResult<String> {
    let v = text("contact_email", value, 254)?.to_lowercase();
    match v.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() && !v.contains(char::is_whitespace) => Ok(v),
        _ => Err(invalid("contact_email is not an email address")),
    }
}

fn check_place(lat: f64, lng: f64, capacity: i32, weight: i64) -> AppResult<()> {
    // 0,0 is what an unset location looks like.
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lng) || (lat == 0.0 && lng == 0.0) {
        return Err(invalid("lat and lng must be the MicroHub's location"));
    }
    if !(1..=MAX_DAILY_CAPACITY).contains(&capacity) {
        return Err(invalid(format!("daily_capacity must be 1 to {MAX_DAILY_CAPACITY}")));
    }
    if !(1..=MAX_WEIGHT_G).contains(&weight) {
        return Err(invalid(format!("max_weight_g must be 1 to {MAX_WEIGHT_G}")));
    }
    Ok(())
}

const STORE_COLUMNS: &str = "p.carrier_id, c.name, c.contact_email, c.contact_phone, p.status, p.status_reason, \
     p.lat, p.lng, p.daily_capacity, p.max_weight_g, p.version, p.created_at, p.updated_at";
const STORE_FROM: &str = "carrier.store_partner_profiles p \
     JOIN carrier.carriers c ON c.id = p.carrier_id AND c.tenant_id = p.tenant_id";
const RATE_COLUMNS: &str =
    "id, delivery_fee_cents, failed_attempt_fee_cents, currency, effective_from, created_at";

async fn rate_at(conn: &mut PgConnection, tenant: Uuid, store: Uuid, at: DateTime<Utc>) -> AppResult<Option<Rate>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {RATE_COLUMNS} FROM carrier.store_partner_rates
          WHERE tenant_id = $1 AND carrier_id = $2 AND effective_from <= $3
          ORDER BY effective_from DESC, seq DESC LIMIT 1"
    ))
    .bind(tenant)
    .bind(store)
    .bind(at)
    .fetch_optional(conn)
    .await?)
}

/// The database clock. Read after the row lock, so it rises with the version.
async fn clock(conn: &mut PgConnection) -> AppResult<DateTime<Utc>> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()").fetch_one(conn).await?)
}

async fn read(conn: &mut PgConnection, tenant: Uuid, id: Uuid) -> AppResult<Store> {
    let mut store: Store = sqlx::query_as(&format!(
        "SELECT {STORE_COLUMNS} FROM {STORE_FROM} WHERE p.tenant_id = $1 AND p.carrier_id = $2"
    ))
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| not_found(id))?;
    let now = clock(conn).await?;
    store.rate = rate_at(conn, tenant, id, now).await?;
    Ok(store)
}

/// Lock the profile row and return its status.
async fn lock(conn: &mut PgConnection, tenant: Uuid, id: Uuid) -> AppResult<String> {
    sqlx::query_scalar(
        "SELECT status FROM carrier.store_partner_profiles
          WHERE tenant_id = $1 AND carrier_id = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| not_found(id))
}

async fn advisory_lock(conn: &mut PgConnection, key: String) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

/// A contact email is unique per tenant across carriers and stores.
async fn claim_email(conn: &mut PgConnection, tenant: Uuid, email: &str, except: Option<Uuid>) -> AppResult<()> {
    advisory_lock(conn, format!("carrier-email:{tenant}:{email}")).await?;
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM carrier.carriers
          WHERE tenant_id = $1 AND lower(btrim(contact_email)) = $2 AND ($3::uuid IS NULL OR id <> $3))",
    )
    .bind(tenant)
    .bind(email)
    .bind(except)
    .fetch_one(conn)
    .await?;
    if taken {
        return Err(AppError::Conflict("contact email is already used by another carrier".into()));
    }
    Ok(())
}

/// Raise the version and queue the full profile. The caller holds the row lock.
async fn announce(conn: &mut PgConnection, tenant: Uuid, id: Uuid) -> AppResult<()> {
    let at = clock(conn).await?;
    sqlx::query(
        "UPDATE carrier.store_partner_profiles p
            SET version = version + 1, updated_at = $3,
                next_rate_at = CASE WHEN status = 'offboarded' THEN NULL ELSE
                    (SELECT MIN(r.effective_from) FROM carrier.store_partner_rates r
                      WHERE r.tenant_id = $1 AND r.carrier_id = $2 AND r.effective_from > $3) END
          WHERE p.tenant_id = $1 AND p.carrier_id = $2",
    )
    .bind(tenant)
    .bind(id)
    .bind(at)
    .execute(&mut *conn)
    .await?;
    let mut store = read(conn, tenant, id).await?;
    store.rate = rate_at(conn, tenant, id, at).await?;
    let event_id = Uuid::new_v4();
    let version = store.version;
    let event = Event::with_id(
        event_id,
        "logisticos/carrier",
        "partner.store.updated",
        tenant,
        PartnerStoreUpdated {
            carrier_id: id,
            tenant_id: tenant,
            name: store.name,
            status: store.status,
            lat: store.lat,
            lng: store.lng,
            daily_capacity: store.daily_capacity,
            max_weight_g: store.max_weight_g,
            rate: store.rate.map(|r| PartnerStoreRate {
                rate_id: r.id,
                delivery_fee_cents: r.delivery_fee_cents,
                failed_attempt_fee_cents: r.failed_attempt_fee_cents,
                currency: r.currency,
            }),
            version,
            updated_at: at,
        },
    );
    let payload = serde_json::to_value(&event).map_err(|e| AppError::Internal(e.into()))?;
    sqlx::query(
        "INSERT INTO carrier.store_partner_outbox (event_id, tenant_id, carrier_id, version, payload)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event_id)
    .bind(tenant)
    .bind(id)
    .bind(version)
    .bind(payload)
    .execute(conn)
    .await?;
    Ok(())
}

/// What the hub and finance screens pick a store from.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct DirectoryEntry {
    pub carrier_id: Uuid,
    pub name:       String,
    pub status:     String,
}

pub struct StoreService {
    pool:       PgPool,
    events:     Arc<dyn StoreEvents>,
    identity:   Arc<IdentityClient>,
    driver_ops: Arc<DriverOpsClient>,
}

impl StoreService {
    pub fn new(
        pool: PgPool,
        events: Arc<dyn StoreEvents>,
        identity: Arc<IdentityClient>,
        driver_ops: Arc<DriverOpsClient>,
    ) -> Self {
        Self { pool, events, identity, driver_ops }
    }

    async fn committed(&self, tx: sqlx::Transaction<'_, sqlx::Postgres>, tenant: Uuid, id: Uuid) -> AppResult<()> {
        tx.commit().await?;
        outbox::flush_now(&self.pool, self.events.as_ref(), tenant, id).await;
        Ok(())
    }

    /// Writes the carrier row and the profile together. Returns `false` when the
    /// same key already made this store.
    pub async fn create(&self, tenant: Uuid, actor: Uuid, new: NewStore) -> AppResult<(Store, bool)> {
        let key = text("idempotency_key", &new.idempotency_key, 128)?;
        let new = NewStore {
            idempotency_key: key.clone(),
            name: text("name", &new.name, 200)?,
            contact_email: email(&new.contact_email)?,
            contact_phone: new.contact_phone.as_deref().map(|p| text("contact_phone", p, 32)).transpose()?,
            ..new
        };
        check_place(new.lat, new.lng, new.daily_capacity, new.max_weight_g)?;
        let hash = serde_json::to_vec(&new)
            .map(|b| format!("{:x}", Sha256::digest(b)))
            .map_err(|e| AppError::Internal(e.into()))?;

        let mut tx = self.pool.begin().await?;
        advisory_lock(&mut tx, format!("store-create:{tenant}:{key}")).await?;
        let existing: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT carrier_id, request_hash FROM carrier.store_partner_profiles
              WHERE tenant_id = $1 AND idempotency_key = $2",
        )
        .bind(tenant)
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((id, stored)) = existing {
            if stored != hash {
                return Err(AppError::Conflict("idempotency_key was already used for a different MicroHub".into()));
            }
            return Ok((read(&mut tx, tenant, id).await?, false));
        }
        claim_email(&mut tx, tenant, &new.contact_email, None).await?;

        let id = Uuid::new_v4();
        let sla = serde_json::to_value(crate::domain::entities::SlaCommitment::default())
            .map_err(|e| AppError::Internal(e.into()))?;
        sqlx::query(
            "INSERT INTO carrier.carriers (id, tenant_id, name, code, contact_email, contact_phone, sla)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(tenant)
        .bind(&new.name)
        .bind(format!("STORE-{}", id.simple()).to_uppercase())
        .bind(&new.contact_email)
        .bind(&new.contact_phone)
        .bind(sla)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO carrier.store_partner_profiles
                 (carrier_id, tenant_id, origin_product, origin_ref, status, lat, lng,
                  daily_capacity, max_weight_g, idempotency_key, request_hash, created_by)
             VALUES ($1, $2, $3, $1, 'applied', $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(tenant)
        .bind(ORIGIN_ADMIN)
        .bind(new.lat)
        .bind(new.lng)
        .bind(new.daily_capacity)
        .bind(new.max_weight_g)
        .bind(&key)
        .bind(&hash)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        announce(&mut tx, tenant, id).await?;
        let store = read(&mut tx, tenant, id).await?;
        self.committed(tx, tenant, id).await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, "store created");
        Ok((store, true))
    }

    pub async fn get(&self, tenant: Uuid, id: Uuid) -> AppResult<Store> {
        let mut conn = self.pool.acquire().await?;
        read(&mut conn, tenant, id).await
    }

    pub async fn list(&self, tenant: Uuid, status: Option<String>, limit: i64, offset: i64) -> AppResult<Vec<Store>> {
        let mut stores: Vec<Store> = sqlx::query_as(&format!(
            "SELECT {STORE_COLUMNS} FROM {STORE_FROM}
              WHERE p.tenant_id = $1 AND ($2::text IS NULL OR p.status = $2)
              ORDER BY p.created_at DESC, p.carrier_id LIMIT $3 OFFSET $4"
        ))
        .bind(tenant)
        .bind(status)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        let ids: Vec<Uuid> = stores.iter().map(|s| s.carrier_id).collect();
        let rates: Vec<StoreRate> = sqlx::query_as(
            "SELECT DISTINCT ON (carrier_id) carrier_id, id, delivery_fee_cents, failed_attempt_fee_cents,
                    currency, effective_from, created_at
               FROM carrier.store_partner_rates
              WHERE tenant_id = $1 AND carrier_id = ANY($2) AND effective_from <= clock_timestamp()
              ORDER BY carrier_id, effective_from DESC, seq DESC",
        )
        .bind(tenant)
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?;
        for found in rates {
            if let Some(s) = stores.iter_mut().find(|s| s.carrier_id == found.carrier_id) {
                s.rate = Some(found.rate);
            }
        }
        Ok(stores)
    }

    pub async fn update(&self, tenant: Uuid, actor: Uuid, id: Uuid, patch: StorePatch) -> AppResult<Store> {
        let mut tx = self.pool.begin().await?;
        let status = lock(&mut tx, tenant, id).await?;
        if status == "offboarded" {
            return Err(AppError::BusinessRule("an offboarded MicroHub cannot be changed".into()));
        }
        let old = read(&mut tx, tenant, id).await?;
        let name = patch.name.as_deref().map(|v| text("name", v, 200)).transpose()?.unwrap_or_else(|| old.name.clone());
        let mail = patch.contact_email.as_deref().map(email).transpose()?.unwrap_or_else(|| old.contact_email.clone());
        let phone = match patch.contact_phone.as_deref() {
            Some(p) => Some(text("contact_phone", p, 32)?),
            None => old.contact_phone.clone(),
        };
        let lat = patch.lat.unwrap_or(old.lat);
        let lng = patch.lng.unwrap_or(old.lng);
        let capacity = patch.daily_capacity.unwrap_or(old.daily_capacity);
        let weight = patch.max_weight_g.unwrap_or(old.max_weight_g);
        check_place(lat, lng, capacity, weight)?;

        let unchanged = name == old.name
            && mail == old.contact_email
            && phone == old.contact_phone
            && lat == old.lat
            && lng == old.lng
            && capacity == old.daily_capacity
            && weight == old.max_weight_g;
        if unchanged {
            return Ok(old);
        }
        if mail != old.contact_email {
            claim_email(&mut tx, tenant, &mail, Some(id)).await?;
        }
        sqlx::query(
            "UPDATE carrier.carriers SET name = $3, contact_email = $4, contact_phone = $5
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(&name)
        .bind(&mail)
        .bind(&phone)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE carrier.store_partner_profiles
                SET lat = $3, lng = $4, daily_capacity = $5, max_weight_g = $6
              WHERE tenant_id = $1 AND carrier_id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(lat)
        .bind(lng)
        .bind(capacity)
        .bind(weight)
        .execute(&mut *tx)
        .await?;
        announce(&mut tx, tenant, id).await?;
        let store = read(&mut tx, tenant, id).await?;
        self.committed(tx, tenant, id).await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, "store profile changed");
        Ok(store)
    }

    /// Stores by name, for staff who need to choose one.
    pub async fn directory(&self, tenant: Uuid, q: Option<&str>, status: Option<String>) -> AppResult<Vec<DirectoryEntry>> {
        let q = q.map(str::trim).filter(|q| !q.is_empty());
        if q.is_some_and(|q| q.chars().count() > 200) {
            return Err(invalid("q must be at most 200 characters"));
        }
        Ok(sqlx::query_as(&format!(
            "SELECT p.carrier_id, c.name, p.status FROM {STORE_FROM}
              WHERE p.tenant_id = $1 AND ($2::text IS NULL OR p.status = $2)
                AND ($3::text IS NULL OR strpos(lower(c.name), lower($3)) > 0)
              ORDER BY lower(c.name), p.carrier_id LIMIT 100"
        ))
        .bind(tenant)
        .bind(status)
        .bind(q)
        .fetch_all(&self.pool)
        .await?)
    }

    /// A recorded manager whom identity still shows as one. Read only: the
    /// linking call would give a removed manager their access back.
    async fn confirmed_manager(&self, tenant: Uuid, id: Uuid) -> AppResult<Uuid> {
        let managers: Vec<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM carrier.store_partner_members
              WHERE tenant_id = $1 AND carrier_id = $2 AND role = 'store_manager'
              ORDER BY linked_at DESC LIMIT 10",
        )
        .bind(tenant)
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        for user in managers {
            let found = self.identity.membership(tenant, user).await?;
            if found.is_some_and(|m| {
                m.carrier_id == id && m.role == "store_manager" && m.status == "active" && m.user_active
            }) {
                return Ok(user);
            }
        }
        Err(AppError::BusinessRule("an active MicroHub needs an active manager".into()))
    }

    /// Asking for the current status changes nothing.
    pub async fn set_status(&self, tenant: Uuid, actor: Uuid, id: Uuid, to: &str, reason: &str) -> AppResult<Store> {
        let Some(from) = entered_from(to) else {
            return Err(invalid("status must be active, paused, suspended or offboarded"));
        };
        let reason = text("reason", reason, 500)?;
        let refused = |current: &str| AppError::BusinessRule(format!("a {current} MicroHub cannot become {to}"));

        // Checked before identity is asked, which must not happen under a row lock.
        let current = self.get(tenant, id).await?;
        if current.status == to {
            return Ok(current);
        }
        if !from.contains(&current.status.as_str()) {
            return Err(refused(&current.status));
        }
        let manager = if to == "active" {
            if current.rate.is_none() {
                return Err(AppError::BusinessRule("an active MicroHub needs a rate in force".into()));
            }
            Some(self.confirmed_manager(tenant, id).await?)
        } else {
            None
        };

        let mut tx = self.pool.begin().await?;
        let locked = lock(&mut tx, tenant, id).await?;
        if locked == to {
            return read(&mut tx, tenant, id).await;
        }
        // Location and capacity are NOT NULL, so only the rate and manager remain.
        let moved = sqlx::query(
            "UPDATE carrier.store_partner_profiles p
                SET status = $3, status_reason = $4, status_changed_by = $5
              WHERE p.tenant_id = $1 AND p.carrier_id = $2 AND p.status = ANY($6)
                AND ($3 <> 'active' OR (
                    EXISTS (SELECT 1 FROM carrier.store_partner_rates r
                             WHERE r.tenant_id = $1 AND r.carrier_id = $2
                               AND r.effective_from <= clock_timestamp())
                    AND EXISTS (SELECT 1 FROM carrier.store_partner_members m
                                 WHERE m.tenant_id = $1 AND m.carrier_id = $2
                                   AND m.role = 'store_manager' AND m.user_id = $7)))",
        )
        .bind(tenant)
        .bind(id)
        .bind(to)
        .bind(&reason)
        .bind(actor)
        .bind(from.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
        .bind(manager)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if moved == 0 {
            return Err(refused(&locked));
        }
        announce(&mut tx, tenant, id).await?;
        let store = read(&mut tx, tenant, id).await?;
        self.committed(tx, tenant, id).await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, status = to, "store status changed");
        Ok(store)
    }

    pub async fn rates(&self, tenant: Uuid, id: Uuid, limit: i64, offset: i64) -> AppResult<Vec<Rate>> {
        self.get(tenant, id).await?;
        Ok(sqlx::query_as(&format!(
            "SELECT {RATE_COLUMNS} FROM carrier.store_partner_rates
              WHERE tenant_id = $1 AND carrier_id = $2
              ORDER BY effective_from DESC, seq DESC LIMIT $3 OFFSET $4"
        ))
        .bind(tenant)
        .bind(id)
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?)
    }

    /// A rate that starts now is published now; a later one by the sweeper.
    pub async fn add_rate(
        &self,
        tenant: Uuid,
        actor: Uuid,
        id: Uuid,
        currency: Option<&str>,
        new: NewRate,
    ) -> AppResult<Rate> {
        let currency = currency
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))
            .ok_or_else(|| invalid("your session has no tenant currency; set one for the tenant and sign in again"))?;
        if !(1..=MAX_FEE_CENTS).contains(&new.delivery_fee_cents) {
            return Err(invalid(format!("delivery_fee_cents must be 1 to {MAX_FEE_CENTS}")));
        }
        if !(0..=MAX_FEE_CENTS).contains(&new.failed_attempt_fee_cents) {
            return Err(invalid(format!("failed_attempt_fee_cents must be 0 to {MAX_FEE_CENTS}")));
        }
        let mut tx = self.pool.begin().await?;
        if lock(&mut tx, tenant, id).await? == "offboarded" {
            return Err(AppError::BusinessRule("an offboarded MicroHub takes no new rate".into()));
        }
        let now = clock(&mut tx).await?;
        let from = new.effective_from.unwrap_or(now);
        if from < now - chrono::Duration::minutes(CLOCK_SKEW_MINUTES) {
            return Err(invalid("effective_from must not be in the past"));
        }
        if from > now + chrono::Duration::days(MAX_RATE_LEAD_DAYS) {
            return Err(invalid(format!("effective_from must be within {MAX_RATE_LEAD_DAYS} days")));
        }
        let later = from > now;
        let rate: Rate = sqlx::query_as(&format!(
            "INSERT INTO carrier.store_partner_rates
                 (id, tenant_id, carrier_id, delivery_fee_cents, failed_attempt_fee_cents, currency,
                  effective_from, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {RATE_COLUMNS}"
        ))
        .bind(Uuid::new_v4())
        .bind(tenant)
        .bind(id)
        .bind(new.delivery_fee_cents)
        .bind(new.failed_attempt_fee_cents)
        .bind(currency)
        .bind(if later { from } else { now })
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if later {
            sqlx::query(
                "UPDATE carrier.store_partner_profiles SET next_rate_at = LEAST(next_rate_at, $3)
                  WHERE tenant_id = $1 AND carrier_id = $2",
            )
            .bind(tenant)
            .bind(id)
            .bind(rate.effective_from)
            .execute(&mut *tx)
            .await?;
        } else {
            announce(&mut tx, tenant, id).await?;
        }
        self.committed(tx, tenant, id).await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, rate_id = %rate.id, "store rate added");
        Ok(rate)
    }

    pub async fn members(&self, tenant: Uuid, id: Uuid) -> AppResult<Vec<Member>> {
        self.get(tenant, id).await?;
        Ok(sqlx::query_as(
            "SELECT user_id, role, linked_at FROM carrier.store_partner_members
              WHERE tenant_id = $1 AND carrier_id = $2 ORDER BY linked_at, user_id LIMIT 200",
        )
        .bind(tenant)
        .bind(id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Each step is safe to repeat, so asking again finishes a half-made link:
    /// driver-ops (riders only), then identity, then this service's record.
    pub async fn link_member(&self, tenant: Uuid, actor: Uuid, id: Uuid, user: Uuid, role: &str) -> AppResult<Value> {
        if !MEMBER_ROLES.contains(&role) {
            return Err(invalid(format!("role must be one of {}", MEMBER_ROLES.join(", "))));
        }
        if self.get(tenant, id).await?.status == "offboarded" {
            return Err(AppError::BusinessRule("an offboarded MicroHub takes no new members".into()));
        }
        if role == "store_rider" {
            self.driver_ops.set_partner(tenant, user, id).await?;
        }
        self.identity.link(tenant, user, id, role).await?;
        sqlx::query(
            "INSERT INTO carrier.store_partner_members (tenant_id, carrier_id, user_id, role, linked_by)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(id)
        .bind(user)
        .bind(role)
        .bind(actor)
        .execute(&self.pool)
        .await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, user_id = %user, role, "store member linked");
        Ok(json!({ "carrier_id": id, "user_id": user, "role": role }))
    }

    /// `link_member` in reverse, each step safe to repeat. The record goes last,
    /// so asking again finishes a removal that stopped half way. Allowed for an
    /// offboarded store too.
    pub async fn remove_member(&self, tenant: Uuid, actor: Uuid, id: Uuid, user: Uuid) -> AppResult<()> {
        self.get(tenant, id).await?;
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT role FROM carrier.store_partner_members
              WHERE tenant_id = $1 AND carrier_id = $2 AND user_id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(user)
        .fetch_all(&self.pool)
        .await?;
        if roles.is_empty() {
            return Err(AppError::NotFound { resource: "StoreMember", id: user.to_string() });
        }
        if roles.iter().any(|r| r == "store_rider") {
            self.driver_ops.clear_partner(tenant, user, id).await?;
        }
        self.identity.remove_member(tenant, user, id).await?;
        sqlx::query(
            "DELETE FROM carrier.store_partner_members
              WHERE tenant_id = $1 AND carrier_id = $2 AND user_id = $3",
        )
        .bind(tenant)
        .bind(id)
        .bind(user)
        .execute(&self.pool)
        .await?;
        tracing::info!(tenant_id = %tenant, carrier_id = %id, actor = %actor, user_id = %user, "store member removed");
        Ok(())
    }

    /// Publish rates that have taken effect. The row lock and the second look at
    /// `next_rate_at` make it once, across replicas and restarts.
    pub async fn announce_due_rates(&self, tenant: Option<Uuid>) -> AppResult<u32> {
        let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tenant_id, carrier_id FROM carrier.store_partner_profiles
              WHERE next_rate_at <= clock_timestamp() AND ($1::uuid IS NULL OR tenant_id = $1)
              ORDER BY next_rate_at LIMIT 100",
        )
        .bind(tenant)
        .fetch_all(&self.pool)
        .await?;
        // One store that cannot be published must not hold back the others.
        let (mut announced, mut failed) = (0, None);
        for (tenant, id) in due {
            match self.announce_due(tenant, id).await {
                Ok(done) => announced += u32::from(done),
                Err(e) => {
                    tracing::warn!(carrier_id = %id, error = %e, "due store rate not announced");
                    failed = Some(e);
                }
            }
        }
        failed.map_or(Ok(announced), Err)
    }

    async fn announce_due(&self, tenant: Uuid, id: Uuid) -> AppResult<bool> {
        let mut tx = self.pool.begin().await?;
        let still_due: Option<Uuid> = sqlx::query_scalar(
            "SELECT carrier_id FROM carrier.store_partner_profiles
              WHERE tenant_id = $1 AND carrier_id = $2 AND next_rate_at <= clock_timestamp()
                FOR UPDATE SKIP LOCKED",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if still_due.is_none() {
            return Ok(false);
        }
        announce(&mut tx, tenant, id).await?;
        self.committed(tx, tenant, id).await?;
        Ok(true)
    }

    /// One pass of the background work.
    pub async fn sweep(&self, older_than: Duration, tenant: Option<Uuid>) -> anyhow::Result<()> {
        let due = self.announce_due_rates(tenant).await;
        outbox::sweep(&self.pool, self.events.as_ref(), older_than, tenant).await?;
        due?;
        Ok(())
    }

    pub async fn run_sweeper(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow_and_update() { break; }
                }
                _ = tick.tick() => {
                    if let Err(e) = self.sweep(Duration::from_secs(5), None).await {
                        tracing::warn!(error = %e, "store sweep failed");
                    }
                }
            }
        }
    }
}
