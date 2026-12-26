use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::entities::{Vendor, VendorStatus, Vertical};
use crate::domain::repositories::VendorRepository;

pub struct PgVendorRepository { pool: PgPool }

impl PgVendorRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

pub(crate) fn parse_vertical(s: &str) -> anyhow::Result<Vertical> {
    Ok(match s {
        "restaurant" => Vertical::Restaurant,
        "grocery"    => Vertical::Grocery,
        "pharmacy"   => Vertical::Pharmacy,
        "florist"    => Vertical::Florist,
        "retail"     => Vertical::Retail,
        other => anyhow::bail!("unknown vertical in database: {other}"),
    })
}

pub(super) fn parse_status(s: &str) -> anyhow::Result<VendorStatus> {
    Ok(match s {
        "onboarding" => VendorStatus::Onboarding,
        "active"     => VendorStatus::Active,
        "paused"     => VendorStatus::Paused,
        "offboarded" => VendorStatus::Offboarded,
        other => anyhow::bail!("unknown vendor status in database: {other}"),
    })
}

fn map_row(r: &sqlx::postgres::PgRow) -> anyhow::Result<Vendor> {
    let status_str: String = r.get("status");
    let status = parse_status(&status_str)?;
    let vertical_str: String = r.get("vertical");

    Ok(Vendor {
        id:                r.get("id"),
        tenant_id:         r.get("tenant_id"),
        user_id:           r.get("user_id"),
        vertical:          parse_vertical(&vertical_str)?,
        name:              r.get("name"),
        address:           r.get("address"),
        lat:               r.get("lat"),
        lng:               r.get("lng"),
        prep_time_minutes: r.get("prep_time_minutes"),
        commission_bps:    r.get("commission_bps"),
        payout_account:    r.get("payout_account"),
        hours:             r.get("hours"),
        status,
        rejected_reason:   r.get("rejected_reason"),
        slug:              r.get("slug"),
        custom_domain:     r.get("custom_domain"),
        custom_domain_verified_at: r.get("custom_domain_verified_at"),
        custom_domain_token:       r.get("custom_domain_token"),
        tagline:           r.get("tagline"),
        public_enabled:    r.get("public_enabled"),
        // Absent before migration 0039: off.
        web_ordering_enabled:     r.try_get("web_ordering_enabled").unwrap_or(false),
        web_ordering_tenant_slug: r.try_get("web_ordering_tenant_slug").unwrap_or(None),
        contact_phone:             r.get("contact_phone"),
        contact_phone_verified_at: r.get("contact_phone_verified_at"),
        contact_phone_verification_method: r.get("contact_phone_verification_method"),
        created_at:        r.get("created_at"),
        updated_at:        r.get("updated_at"),
    })
}

#[async_trait]
impl VendorRepository for PgVendorRepository {
    async fn find_public_storefront(&self, handle: &str) -> anyhow::Result<Option<Vendor>> {
        // No tenant predicate -- see the note on the trait. `public_enabled` is
        // in the WHERE rather than checked afterwards, so an unpublished
        // storefront reads as absent instead of as "exists but hidden", which
        // is the difference between a 404 and a confirmation that a vendor is
        // on this platform.
        //
        // One query for both keys: a Host header and a slug are the same kind
        // of public handle, and splitting them would mean the caller has to
        // know which it holds.
        let h = handle.trim().to_ascii_lowercase();
        let row = sqlx::query(
            r#"
            SELECT * FROM omnideliv.vendors
             WHERE public_enabled = TRUE
               AND (slug = $1
                    OR (lower(custom_domain) = $1 AND custom_domain_verified_at IS NOT NULL))
             LIMIT 1
            "#,
        )
        .bind(&h)
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(map_row).transpose()
    }

    async fn reject(&self, tenant_id: Uuid, vendor_id: Uuid, reason: &str) -> anyhow::Result<bool> {
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET status = 'offboarded', rejected_reason = $3, rejected_at = NOW(),
                   updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2 AND status = 'onboarding'
            "#,
        )
        .bind(vendor_id)
        .bind(tenant_id)
        .bind(reason)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn set_public_handle(&self, tenant_id: Uuid, v: &Vendor) -> anyhow::Result<bool> {
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET slug = $3, custom_domain = $4, tagline = $5,
                   public_enabled = $6,
                   custom_domain_verified_at = $7, custom_domain_token = $8,
                   updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(v.id)
        .bind(tenant_id)
        .bind(&v.slug)
        .bind(&v.custom_domain)
        .bind(&v.tagline)
        .bind(v.public_enabled)
        .bind(v.custom_domain_verified_at)
        .bind(&v.custom_domain_token)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn set_web_ordering(
        &self,
        tenant_id:   Uuid,
        vendor_id:   Uuid,
        tenant_slug: Option<&str>,
    ) -> anyhow::Result<bool> {
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET web_ordering_enabled = $3::text IS NOT NULL,
                   web_ordering_tenant_slug = $3,
                   updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(vendor_id)
        .bind(tenant_id)
        .bind(tenant_slug)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn mark_domain_verified(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        domain:    &str,
        token:     &str,
    ) -> anyhow::Result<bool> {
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET custom_domain_verified_at = NOW(), updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2
               AND lower(custom_domain) = $3 AND custom_domain_token = $4
            "#,
        )
        .bind(vendor_id)
        .bind(tenant_id)
        .bind(domain.to_ascii_lowercase())
        .bind(token)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn set_contact_phone(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        phone:     Option<&str>,
    ) -> anyhow::Result<bool> {
        // `IS NOT DISTINCT FROM` sees the row's old value, so "is this the same
        // number" is decided by the row being written and not by a copy of it
        // read earlier.
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET contact_phone_verified_at = CASE
                       WHEN contact_phone IS NOT DISTINCT FROM $3
                       THEN contact_phone_verified_at END,
                   contact_phone_verification_method = CASE
                       WHEN contact_phone IS NOT DISTINCT FROM $3
                       THEN contact_phone_verification_method END,
                   contact_phone_verified_by = CASE
                       WHEN contact_phone IS NOT DISTINCT FROM $3
                       THEN contact_phone_verified_by END,
                   contact_phone = $3,
                   updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2
            "#,
        )
        .bind(vendor_id)
        .bind(tenant_id)
        .bind(phone)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn mark_contact_phone_verified(
        &self,
        tenant_id:   Uuid,
        vendor_id:   Uuid,
        phone:       &str,
        method:      &str,
        verified_by: Uuid,
    ) -> anyhow::Result<bool> {
        let n = sqlx::query(
            r#"
            UPDATE omnideliv.vendors
               SET contact_phone_verified_at = NOW(),
                   contact_phone_verification_method = $4,
                   contact_phone_verified_by = $5,
                   updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2 AND contact_phone = $3
            "#,
        )
        .bind(vendor_id)
        .bind(tenant_id)
        .bind(phone)
        .bind(method)
        .bind(verified_by)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    async fn list_verified_domains(&self) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query(
            r#"
            SELECT lower(custom_domain) AS d FROM omnideliv.vendors
             WHERE custom_domain IS NOT NULL
               AND custom_domain_verified_at IS NOT NULL
               AND public_enabled = TRUE
             ORDER BY 1
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(|r| r.get::<String, _>("d")).collect())
    }

    async fn is_verified_domain(&self, domain: &str) -> anyhow::Result<bool> {
        let row = sqlx::query(
            r#"
            SELECT 1 AS one FROM omnideliv.vendors
             WHERE lower(custom_domain) = $1
               AND custom_domain_verified_at IS NOT NULL
               AND public_enabled = TRUE
             LIMIT 1
            "#,
        )
        .bind(domain.trim().to_ascii_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Vendor>> {
        let row = sqlx::query("SELECT * FROM omnideliv.vendors WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id).bind(id)
            .fetch_optional(&self.pool).await?;
        row.as_ref().map(map_row).transpose()
    }

    async fn find_by_user(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<Vendor>> {
        let row = sqlx::query(
            "SELECT * FROM omnideliv.vendors WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(tenant_id).bind(user_id)
        .fetch_optional(&self.pool).await?;
        row.as_ref().map(map_row).transpose()
    }

    async fn list_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Vec<Vendor>> {
        let rows = sqlx::query(
            "SELECT * FROM omnideliv.vendors WHERE tenant_id = $1 ORDER BY created_at DESC"
        )
        .bind(tenant_id)
        .fetch_all(&self.pool).await?;
        rows.iter().map(map_row).collect()
    }

    async fn save(&self, v: &Vendor) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO omnideliv.vendors (
                id, tenant_id, user_id, vertical, name, address, lat, lng,
                prep_time_minutes, commission_bps, payout_account, hours, status,
                created_at, updated_at
            )
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
            ON CONFLICT (id) DO UPDATE SET
                name              = EXCLUDED.name,
                address           = EXCLUDED.address,
                lat               = EXCLUDED.lat,
                lng               = EXCLUDED.lng,
                prep_time_minutes = EXCLUDED.prep_time_minutes,
                commission_bps    = EXCLUDED.commission_bps,
                payout_account    = EXCLUDED.payout_account,
                hours             = EXCLUDED.hours,
                status            = EXCLUDED.status,
                user_id           = EXCLUDED.user_id,
                updated_at        = EXCLUDED.updated_at
            "#,
        )
        .bind(v.id).bind(v.tenant_id).bind(v.user_id).bind(v.vertical.as_str())
        .bind(&v.name).bind(&v.address).bind(v.lat).bind(v.lng)
        .bind(v.prep_time_minutes).bind(v.commission_bps)
        .bind(&v.payout_account).bind(&v.hours).bind(v.status.as_str())
        .bind(v.created_at).bind(v.updated_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn find_by_ids(&self, tenant_id: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<Vendor>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        // `= ANY($2)` rather than a built IN-list: one prepared statement
        // regardless of how many stops an order has, and no string building
        // anywhere near a query.
        let rows = sqlx::query(
            "SELECT * FROM omnideliv.vendors WHERE tenant_id = $1 AND id = ANY($2)",
        )
        .bind(tenant_id)
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;

        rows.iter().map(map_row).collect()
    }

    async fn find_near(
        &self,
        tenant_id: Uuid,
        vertical: Vertical,
        lat: f64,
        lng: f64,
        radius_km: f64,
        limit: i64,
    ) -> anyhow::Result<Vec<Vendor>> {
        // Haversine in a subquery so the computed distance is filterable — a
        // WHERE clause cannot reference a SELECT-list alias.
        let rows = sqlx::query(
            r#"
            SELECT * FROM (
                SELECT *,
                       6371 * 2 * ASIN(SQRT(
                           POWER(SIN(RADIANS($4 - lat) / 2), 2) +
                           COS(RADIANS(lat)) * COS(RADIANS($4)) *
                           POWER(SIN(RADIANS($5 - lng) / 2), 2)
                       )) AS distance_km
                FROM omnideliv.vendors
                WHERE tenant_id = $1 AND vertical = $2 AND status = 'active'
            ) AS scored
            WHERE distance_km <= $3
            ORDER BY distance_km ASC
            LIMIT $6
            "#,
        )
        .bind(tenant_id).bind(vertical.as_str()).bind(radius_km)
        .bind(lat).bind(lng).bind(limit)
        .fetch_all(&self.pool).await?;

        rows.iter().map(map_row).collect()
    }
}
