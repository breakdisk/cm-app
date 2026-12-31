//! Which parcels of a load a MicroHub is holding. Those leave on the MicroHub's
//! own scan, never on a pallet or in a container.

use sqlx::PgExecutor;
use uuid::Uuid;

/// What is being loaded or shipped: AWBs the caller names (master or piece),
/// what a pallet really carries, or everything in a container.
#[derive(Default)]
pub struct Load<'a> {
    pub awbs: &'a [&'a str],
    pub pallet: Option<Uuid>,
    pub container: Option<Uuid>,
}

pub async fn store_held_awbs(
    db: impl PgExecutor<'_>,
    tenant_id: Uuid,
    load: Load<'_>,
) -> anyhow::Result<Vec<String>> {
    // Compared as letters and digits only: a scanner may send the compact
    // barcode. A piece AWB is its master's plus three digits.
    Ok(sqlx::query_scalar(
        r#"WITH pallets AS (
               SELECT $3::uuid AS id
               UNION
               SELECT pallet_id FROM hub_ops.container_pallets
                WHERE container_id = $4 AND tenant_id = $1
           ), loaded AS (
               SELECT unnest($2::text[]) AS awb
               UNION
               SELECT piece_awb FROM hub_ops.pallet_pieces
                WHERE tenant_id = $1 AND pallet_id IN (SELECT id FROM pallets)
               UNION
               SELECT piece_awb FROM hub_ops.container_loose_pieces
                WHERE tenant_id = $1 AND container_id = $4
               UNION
               SELECT unnest(master_awbs) FROM hub_ops.containers
                WHERE id = $4 AND tenant_id = $1
               UNION
               SELECT s.awb FROM hub_ops.consolidation_plan_loadings s
                 JOIN hub_ops.consolidation_plans c ON c.id = s.plan_id AND c.tenant_id = $1
                WHERE s.tenant_id = $1 AND c.container_id = $4
           ), plain AS (
               SELECT regexp_replace(upper(awb), '[^A-Z0-9]', '', 'g') AS awb FROM loaded
           )
           SELECT DISTINCT p.awb
             FROM hub_ops.store_parcels p
             JOIN plain l ON regexp_replace(upper(p.awb), '[^A-Z0-9]', '', 'g')
                             IN (l.awb, regexp_replace(l.awb, '[0-9]{3}$', ''))
            WHERE p.tenant_id = $1 AND p.status NOT IN ('delivered', 'returned')
            ORDER BY p.awb"#,
    )
    .bind(tenant_id)
    .bind(load.awbs)
    .bind(load.pallet)
    .bind(load.container)
    .fetch_all(db)
    .await?)
}
