use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::entities::{
    Basket, BasketConflict, BasketLine, BasketStatus, LineState, SelectedModifier, SubIntent,
    SubIntentSource, SubIntentStatus,
};
use crate::domain::repositories::BasketRepository;
use crate::infrastructure::db::vendor_repo::parse_vertical;

pub struct PgBasketRepository { pool: PgPool }

impl PgBasketRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

fn basket_status(s: &str) -> anyhow::Result<BasketStatus> {
    Ok(match s {
        "draft"           => BasketStatus::Draft,
        "proposed"        => BasketStatus::Proposed,
        "awaiting_review" => BasketStatus::AwaitingReview,
        "confirmed"       => BasketStatus::Confirmed,
        "abandoned"       => BasketStatus::Abandoned,
        other => anyhow::bail!("unknown basket status in database: {other}"),
    })
}

fn line_state(s: &str) -> anyhow::Result<LineState> {
    Ok(match s {
        "proposed"    => LineState::Proposed,
        "accepted"    => LineState::Accepted,
        "substituted" => LineState::Substituted,
        "rejected"    => LineState::Rejected,
        other => anyhow::bail!("unknown line state in database: {other}"),
    })
}

fn line_state_str(s: LineState) -> &'static str {
    match s {
        LineState::Proposed    => "proposed",
        LineState::Accepted    => "accepted",
        LineState::Substituted => "substituted",
        LineState::Rejected    => "rejected",
    }
}

fn sub_intent_status(s: &str) -> anyhow::Result<SubIntentStatus> {
    Ok(match s {
        "pending"   => SubIntentStatus::Pending,
        "satisfied" => SubIntentStatus::Satisfied,
        "degraded"  => SubIntentStatus::Degraded,
        "failed"    => SubIntentStatus::Failed,
        other => anyhow::bail!("unknown sub-intent status in database: {other}"),
    })
}

fn sub_intent_source(s: &str) -> anyhow::Result<SubIntentSource> {
    Ok(match s {
        "mesh"   => SubIntentSource::Mesh,
        "browse" => SubIntentSource::Browse,
        other => anyhow::bail!("unknown sub-intent source in database: {other}"),
    })
}

fn sub_intent_status_str(s: SubIntentStatus) -> &'static str {
    match s {
        SubIntentStatus::Pending   => "pending",
        SubIntentStatus::Satisfied => "satisfied",
        SubIntentStatus::Degraded  => "degraded",
        SubIntentStatus::Failed    => "failed",
    }
}

#[async_trait]
impl BasketRepository for PgBasketRepository {
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Basket>> {
        let Some(b) = sqlx::query("SELECT * FROM omnideliv.baskets WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id).bind(id)
            .fetch_optional(&self.pool).await?
        else {
            return Ok(None);
        };

        let status_str: String = b.get("status");

        let si_rows = sqlx::query("SELECT * FROM omnideliv.sub_intents WHERE basket_id = $1 ORDER BY created_at")
            .bind(id).fetch_all(&self.pool).await?;
        let mut sub_intents = Vec::with_capacity(si_rows.len());
        for r in &si_rows {
            let vertical_str: String = r.get("vertical");
            let st: String = r.get("status");
            let src: String = r.get("source");
            sub_intents.push(SubIntent {
                id:          r.get("id"),
                basket_id:   r.get("basket_id"),
                tenant_id:   r.get("tenant_id"),
                vertical:    parse_vertical(&vertical_str)?,
                vendor_hint: r.get("vendor_hint"),
                raw_text:    r.get("raw_text"),
                constraints: r.get("constraints"),
                status:      sub_intent_status(&st)?,
                source:      sub_intent_source(&src)?,
                created_at:  r.get("created_at"),
            });
        }

        let line_rows = sqlx::query("SELECT * FROM omnideliv.basket_lines WHERE basket_id = $1 ORDER BY created_at")
            .bind(id).fetch_all(&self.pool).await?;
        let mut lines = Vec::with_capacity(line_rows.len());
        for r in &line_rows {
            let st: String = r.get("state");
            lines.push(BasketLine {
                id:                r.get("id"),
                basket_id:         r.get("basket_id"),
                sub_intent_id:     r.get("sub_intent_id"),
                tenant_id:         r.get("tenant_id"),
                vendor_id:         r.get("vendor_id"),
                item_id:           r.get("item_id"),
                qty:               r.get("qty"),
                unit_price_cents:  r.get("unit_price_cents"),
                modifiers:         r.get::<sqlx::types::Json<Vec<SelectedModifier>>, _>("modifiers").0,
                state:             line_state(&st)?,
                substitution_for:  r.get("substitution_for"),
                proposed_by_agent: r.get("proposed_by_agent"),
                created_at:        r.get("created_at"),
            });
        }

        Ok(Some(Basket {
            id:              b.get("id"),
            tenant_id:       b.get("tenant_id"),
            customer_id:     b.get("customer_id"),
            status:          basket_status(&status_str)?,
            mesh_session_id: b.get("mesh_session_id"),
            sub_intents,
            lines,
            conflicts:       serde_json::from_value(b.get("conflicts")).unwrap_or_default(),
            version:         b.get("version"),
            created_at:      b.get("created_at"),
            updated_at:      b.get("updated_at"),
        }))
    }

    async fn set_conflicts(
        &self,
        tenant_id: Uuid,
        basket_id: Uuid,
        conflicts: &[BasketConflict],
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE omnideliv.baskets SET conflicts = $3 WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(basket_id)
        .bind(serde_json::to_value(conflicts)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn claim_for_checkout(
        &self,
        tenant_id: Uuid,
        basket_id: Uuid,
        expected_version: i64,
    ) -> anyhow::Result<bool> {
        // One conditional UPDATE is the whole lock: of two concurrent
        // checkouts exactly one sees a row. The version bump makes any edit
        // that loaded the basket before this lose its optimistic lock in
        // `save`, rather than landing on a basket whose order already exists.
        //
        // Conditional on the version checkout priced, too: an edit that landed
        // between that read and this claim would otherwise reach the kitchen
        // ticket (which reads the live lines) without being on the bill.
        let r = sqlx::query(
            r#"
            UPDATE omnideliv.baskets
               SET status = 'confirmed', version = version + 1, updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2
               AND status NOT IN ('confirmed', 'abandoned')
               AND version = $3
            "#,
        )
        .bind(basket_id)
        .bind(tenant_id)
        .bind(expected_version)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    async fn release_checkout(&self, tenant_id: Uuid, basket_id: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            UPDATE omnideliv.baskets
               SET status = 'draft', version = version + 1, updated_at = NOW()
             WHERE id = $1 AND tenant_id = $2 AND status = 'confirmed'
            "#,
        )
        .bind(basket_id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn save(&self, basket: &Basket) -> anyhow::Result<()> {
        // One transaction for the whole aggregate. `apply` replaces a
        // sub-intent's lines in memory, so persistence must mirror that: delete
        // then re-insert, or a removed line survives in the database.
        let mut tx = self.pool.begin().await?;

        let result = sqlx::query(
            r#"
            INSERT INTO omnideliv.baskets (id, tenant_id, customer_id, status, mesh_session_id, version, created_at, updated_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
            ON CONFLICT (id) DO UPDATE SET
                status          = EXCLUDED.status,
                mesh_session_id = EXCLUDED.mesh_session_id,
                version         = EXCLUDED.version,
                updated_at      = EXCLUDED.updated_at
            WHERE omnideliv.baskets.version < EXCLUDED.version
            "#,
        )
        .bind(basket.id).bind(basket.tenant_id).bind(basket.customer_id)
        .bind(basket.status.as_str()).bind(basket.mesh_session_id)
        .bind(basket.version).bind(basket.created_at).bind(basket.updated_at)
        .execute(&mut *tx)
        .await?;

        // Zero rows means another writer got there first with an equal or
        // higher version. Roll back rather than writing lines against a basket
        // row we did not update — that would leave the two disagreeing.
        if result.rows_affected() == 0 {
            tx.rollback().await?;
            anyhow::bail!("basket {} was modified concurrently", basket.id);
        }

        for si in &basket.sub_intents {
            sqlx::query(
                r#"
                INSERT INTO omnideliv.sub_intents (
                    id, basket_id, tenant_id, vertical, vendor_hint, raw_text,
                    constraints, status, source, created_at
                )
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                -- `source` is immutable: a browse partition never becomes a
                -- mesh one, and rewriting it would move lines between owners.
                ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status
                "#,
            )
            .bind(si.id).bind(si.basket_id).bind(si.tenant_id)
            .bind(si.vertical.as_str()).bind(&si.vendor_hint).bind(&si.raw_text)
            .bind(&si.constraints).bind(sub_intent_status_str(si.status))
            .bind(si.source.as_str()).bind(si.created_at)
            .execute(&mut *tx).await?;
        }

        // Lines are replaced wholesale to mirror `Basket::apply`.
        sqlx::query("DELETE FROM omnideliv.basket_lines WHERE basket_id = $1")
            .bind(basket.id)
            .execute(&mut *tx).await?;

        for l in &basket.lines {
            let modifiers = sqlx::types::Json(&l.modifiers);
            sqlx::query(
                r#"
                INSERT INTO omnideliv.basket_lines (
                    id, basket_id, sub_intent_id, tenant_id, vendor_id, item_id,
                    qty, unit_price_cents, state, substitution_for,
                    proposed_by_agent, created_at, modifiers
                )
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
                "#,
            )
            .bind(l.id).bind(l.basket_id).bind(l.sub_intent_id).bind(l.tenant_id)
            .bind(l.vendor_id).bind(l.item_id).bind(l.qty).bind(l.unit_price_cents)
            .bind(line_state_str(l.state)).bind(l.substitution_for)
            .bind(&l.proposed_by_agent).bind(l.created_at)
            // Appended to the end of the column list above, so it binds last.
            // Bound through a local named for its column rather than inline as
            // `sqlx::types::Json(&l.modifiers)`, because check-sql-bind-arity.py
            // reads the bind's *name* to verify position — an inline wrapper
            // parses as `types` and makes it skip this whole statement.
            .bind(modifiers)
            .execute(&mut *tx).await?;
        }

        tx.commit().await?;
        Ok(())
    }
}
