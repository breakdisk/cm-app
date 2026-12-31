use chrono::{DateTime, Utc};
use logisticos_errors::AppError;
use logisticos_types::awb::{Awb, ChildAwb};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{
    gates::Gates,
    held::{store_held_awbs, Load},
    label::{self, Label},
    LoadError,
};

/// A box now in the container.
#[derive(Debug, Serialize)]
pub struct Loaded {
    pub piece_awb: String,
    pub master_awb: String,
    pub loaded_pieces: i64,
    pub expected_pieces: i16,
    #[serde(skip)]
    pub plan: Option<PlanProgress>,
}

/// Where the container's packing plan stands after a scan of one of its parcels.
#[derive(Debug)]
pub struct PlanProgress {
    pub plan_id: Uuid,
    pub hub_id: Uuid,
    /// The parcel as the plan names it.
    pub awb: String,
    pub loaded_count: i64,
    pub total_count: i64,
    /// This scan was the one that finished the plan.
    pub just_completed: bool,
    /// Every parcel of the plan.
    pub awbs: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct LoadingView {
    #[serde(flatten)]
    pub container: ContainerHead,
    pub pallet_count: i64,
    pub shipments: Vec<LoadedShipment>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ContainerHead {
    pub id: Uuid,
    pub status: String,
    pub transport_mode: String,
    pub origin_hub_id: Uuid,
    pub origin_hub_name: Option<String>,
    pub destination_hub_id: Uuid,
    pub destination_hub_name: Option<String>,
    pub carrier_ref: Option<String>,
    pub estimated_arrival: Option<DateTime<Utc>>,
}

/// `pieces` are the boxes scanned in one by one, newest first. `loaded_pieces`
/// also counts boxes that came in on a pallet.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct LoadedShipment {
    pub master_awb: String,
    pub expected_pieces: Option<i16>,
    pub loaded_pieces: i64,
    pub pieces: Vec<String>,
}

pub struct ContainerLoading {
    pool: PgPool,
    gates: Gates,
}

impl ContainerLoading {
    pub fn new(pool: PgPool, gates: Gates) -> Self {
        Self { pool, gates }
    }

    /// Puts the scanned box in the container.
    pub async fn load(&self, tenant: Uuid, user: Uuid, container: Uuid, raw: &str) -> Result<Loaded, LoadError> {
        let label = label::read(raw).ok_or(LoadError::NotALabel)?;
        let hub = self.open_container(tenant, container).await?;
        let master = label.master();

        let held = store_held_awbs(&self.pool, tenant, Load { awbs: &[master.as_str()], ..Load::default() }).await?;
        if !held.is_empty() {
            return Err(LoadError::WithStore(held));
        }
        let shipment = self
            .shipment_in_hub(tenant, hub, &master)
            .await?
            .ok_or_else(|| LoadError::NotInHub(master.to_string()))?;

        let boxes = match self.gates.box_count(shipment).await {
            Ok(Some(boxes)) => boxes,
            Ok(None) => return Err(LoadError::PieceCountUnavailable),
            Err(e) => {
                tracing::warn!(err = %e, %shipment, "box count unavailable");
                return Err(LoadError::PieceCountUnavailable);
            }
        };
        let piece = which_box(&label, boxes)?;

        if !self.gates.unpaid(&[shipment]).await?.is_empty() {
            return Err(LoadError::Unpaid(master.to_string()));
        }
        if !self.gates.missing_pickup(tenant, &[shipment]).await?.is_empty() {
            return Err(LoadError::NoPickup(master.to_string()));
        }

        let mut tx = self.pool.begin().await?;
        lock_open(&mut tx, tenant, container).await?;
        // Two containers cannot take one box at the same moment.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(piece.as_str())
            .execute(&mut *tx)
            .await?;
        match unfinished_container_with(&mut tx, tenant, container, &piece).await? {
            Some(id) if id == container => return Err(LoadError::AlreadyLoaded(piece.to_string())),
            Some(id) => return Err(LoadError::LoadedElsewhere { piece: piece.to_string(), container: id }),
            None => {}
        }
        sqlx::query(
            "INSERT INTO hub_ops.container_loose_pieces
                 (container_id, tenant_id, piece_awb, master_awb, expected_pieces, loaded_by)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(container)
        .bind(tenant)
        .bind(piece.as_str())
        .bind(master.as_str())
        .bind(boxes)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE hub_ops.containers SET master_awbs = array_append(master_awbs, $3), updated_at = NOW()
              WHERE id = $1 AND tenant_id = $2 AND NOT ($3 = ANY(master_awbs))",
        )
        .bind(container)
        .bind(tenant)
        .bind(master.as_str())
        .execute(&mut *tx)
        .await?;
        let loaded_pieces = boxes_in(&mut tx, tenant, container, &master).await?;
        let complete = loaded_pieces >= i64::from(boxes);
        let plan = advance_plan(&mut tx, tenant, user, container, &master, complete).await?;
        tx.commit().await?;

        Ok(Loaded {
            piece_awb: piece.to_string(),
            master_awb: master.to_string(),
            loaded_pieces,
            expected_pieces: boxes,
            plan,
        })
    }

    /// The container of a packing plan, when the scanned parcel is in that plan.
    pub async fn plan_container(&self, tenant: Uuid, plan: Uuid, raw: &str) -> Result<Uuid, LoadError> {
        let master = label::read(raw).ok_or(LoadError::NotALabel)?.master();
        let row: Option<(String, Option<Uuid>, serde_json::Value)> = sqlx::query_as(
            "SELECT status, container_id, placements FROM hub_ops.consolidation_plans WHERE id = $1 AND tenant_id = $2",
        )
        .bind(plan)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        let Some((status, container, placements)) = row else {
            return Err(AppError::NotFound { resource: "consolidation_plan", id: plan.to_string() }.into());
        };
        // A finished plan still answers, so repeating the last scan is told that
        // the box is in.
        let container = container
            .filter(|_| matches!(status.as_str(), "confirmed" | "loaded"))
            .ok_or(LoadError::PlanNotConfirmed)?;
        if place_of(&placed(placements)?, &master).is_none() {
            return Err(LoadError::NotInPlan(master.to_string()));
        }
        Ok(container)
    }

    /// Takes a box off again.
    pub async fn unload(&self, tenant: Uuid, container: Uuid, raw: &str) -> Result<(), LoadError> {
        let label = label::read(raw).ok_or(LoadError::NotALabel)?;
        let mut tx = self.pool.begin().await?;
        lock_open(&mut tx, tenant, container).await?;
        let Label::Piece(piece) = label else {
            return Err(LoadError::NotLoaded(label.master().to_string()));
        };
        let master = piece.master();
        let removed = sqlx::query(
            "DELETE FROM hub_ops.container_loose_pieces WHERE container_id = $1 AND tenant_id = $2 AND piece_awb = $3",
        )
        .bind(container)
        .bind(tenant)
        .bind(piece.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if removed == 0 {
            return Err(LoadError::NotLoaded(piece.to_string()));
        }
        if boxes_in(&mut tx, tenant, container, &master).await? == 0 {
            sqlx::query(
                "UPDATE hub_ops.containers SET master_awbs = array_remove(master_awbs, $3), updated_at = NOW()
                  WHERE id = $1 AND tenant_id = $2",
            )
            .bind(container)
            .bind(tenant)
            .bind(master.as_str())
            .execute(&mut *tx)
            .await?;
        }
        set_back_plan(&mut tx, tenant, container, &master).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn view(&self, tenant: Uuid, container: Uuid) -> Result<LoadingView, LoadError> {
        let head: ContainerHead = sqlx::query_as(
            "SELECT c.id, c.status, c.transport_mode, c.origin_hub_id, o.name AS origin_hub_name,
                    c.destination_hub_id, d.name AS destination_hub_name, c.carrier_ref, c.estimated_arrival
               FROM hub_ops.containers c
               LEFT JOIN hub_ops.hubs o ON o.id = c.origin_hub_id AND o.tenant_id = c.tenant_id
               LEFT JOIN hub_ops.hubs d ON d.id = c.destination_hub_id AND d.tenant_id = c.tenant_id
              WHERE c.id = $1 AND c.tenant_id = $2",
        )
        .bind(container)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| no_container(container))?;
        let pallet_count = sqlx::query_scalar(
            "SELECT count(*) FROM hub_ops.container_pallets WHERE container_id = $1 AND tenant_id = $2",
        )
        .bind(container)
        .bind(tenant)
        .fetch_one(&self.pool)
        .await?;
        let shipments = sqlx::query_as(
            "SELECT l.master_awb, max(l.expected_pieces) AS expected_pieces,
                    count(*) + (SELECT count(*) FROM hub_ops.pallet_pieces p
                                  JOIN hub_ops.container_pallets c ON c.pallet_id = p.pallet_id
                                 WHERE c.container_id = $1 AND c.tenant_id = $2 AND p.tenant_id = $2
                                   AND left(p.piece_awb, 16) = l.master_awb) AS loaded_pieces,
                    array_agg(l.piece_awb ORDER BY l.loaded_at DESC, l.piece_awb) AS pieces
               FROM (SELECT COALESCE(master_awb, left(piece_awb, 16)) AS master_awb,
                            expected_pieces, piece_awb, loaded_at
                       FROM hub_ops.container_loose_pieces
                      WHERE container_id = $1 AND tenant_id = $2) l
              GROUP BY l.master_awb
              ORDER BY max(l.loaded_at) DESC",
        )
        .bind(container)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await?;
        Ok(LoadingView { container: head, pallet_count, shipments })
    }

    /// The origin hub of a container that can still be loaded.
    async fn open_container(&self, tenant: Uuid, container: Uuid) -> Result<Uuid, LoadError> {
        let (status, hub): (String, Uuid) = sqlx::query_as(
            "SELECT status, origin_hub_id FROM hub_ops.containers WHERE id = $1 AND tenant_id = $2",
        )
        .bind(container)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| no_container(container))?;
        if status == "planning" { Ok(hub) } else { Err(LoadError::ContainerClosed) }
    }

    async fn shipment_in_hub(&self, tenant: Uuid, hub: Uuid, master: &Awb) -> Result<Option<Uuid>, sqlx::Error> {
        // Compared as letters and digits: a parcel may have been received with
        // its compact barcode, or with one box's label.
        sqlx::query_scalar(
            "SELECT shipment_id FROM hub_ops.parcel_inductions
              WHERE tenant_id = $1 AND hub_id = $2 AND status IN ('inducted', 'sorted')
                AND left(regexp_replace(upper(tracking_number), '[^A-Z0-9]', '', 'g'), 14) = $3
              LIMIT 1",
        )
        .bind(tenant)
        .bind(hub)
        .bind(master.barcode_str())
        .fetch_optional(&self.pool)
        .await
    }
}

fn no_container(id: Uuid) -> AppError {
    AppError::NotFound { resource: "container", id: id.to_string() }
}

/// The shipment's own label only says which box it is when there is one box.
fn which_box(label: &Label, boxes: i16) -> Result<ChildAwb, LoadError> {
    match label {
        Label::Piece(piece) if i32::from(piece.piece_number()) > i32::from(boxes) => Err(LoadError::NoSuchBox(boxes)),
        Label::Piece(piece) => Ok(piece.clone()),
        Label::Shipment(master) if boxes == 1 => {
            ChildAwb::new(master, 1).map_err(|e| AppError::Validation(e.to_string()).into())
        }
        Label::Shipment(_) => Err(LoadError::ScanEachBox(boxes)),
    }
}

/// Locks the container row until the transaction ends, so nothing is loaded
/// while it is being closed.
async fn lock_open(conn: &mut PgConnection, tenant: Uuid, container: Uuid) -> Result<(), LoadError> {
    let status: String =
        sqlx::query_scalar("SELECT status FROM hub_ops.containers WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(container)
            .bind(tenant)
            .fetch_optional(conn)
            .await?
            .ok_or_else(|| no_container(container))?;
    if status == "planning" { Ok(()) } else { Err(LoadError::ContainerClosed) }
}

/// The container still on its way that has this box, loose or on a pallet. This
/// one first.
async fn unfinished_container_with(
    conn: &mut PgConnection,
    tenant: Uuid,
    container: Uuid,
    piece: &ChildAwb,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.id FROM hub_ops.containers c
          WHERE c.tenant_id = $1 AND c.status NOT IN ('delivered', 'deconsolidated')
            AND c.id IN (
                SELECT l.container_id FROM hub_ops.container_loose_pieces l
                 WHERE l.tenant_id = $1 AND l.piece_awb = $2
                UNION
                SELECT cp.container_id FROM hub_ops.container_pallets cp
                  JOIN hub_ops.pallet_pieces p ON p.pallet_id = cp.pallet_id AND p.tenant_id = $1
                 WHERE cp.tenant_id = $1 AND p.piece_awb = $2)
          ORDER BY (c.id = $3) DESC
          LIMIT 1",
    )
    .bind(tenant)
    .bind(piece.as_str())
    .bind(container)
    .fetch_optional(conn)
    .await
}

/// How many of a shipment's boxes are in the container, loose or on a pallet.
async fn boxes_in(conn: &mut PgConnection, tenant: Uuid, container: Uuid, master: &Awb) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM hub_ops.container_loose_pieces l
                  WHERE l.container_id = $1 AND l.tenant_id = $2 AND left(l.piece_awb, 16) = $3)
              + (SELECT count(*) FROM hub_ops.container_pallets c
                   JOIN hub_ops.pallet_pieces p ON p.pallet_id = c.pallet_id AND p.tenant_id = $2
                  WHERE c.container_id = $1 AND c.tenant_id = $2 AND left(p.piece_awb, 16) = $3)",
    )
    .bind(container)
    .bind(tenant)
    .bind(master.as_str())
    .fetch_one(conn)
    .await
}

// ── the container's packing plan ─────────────────────────────────────────────

fn placed(placements: serde_json::Value) -> anyhow::Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Placed {
        awb: String,
    }
    let placed: Vec<Placed> = serde_json::from_value(placements)?;
    Ok(placed.into_iter().map(|p| p.awb).collect())
}

/// How the plan writes this parcel's number, if it is in the plan.
fn place_of<'a>(awbs: &'a [String], master: &Awb) -> Option<&'a String> {
    awbs.iter().find(|awb| label::read(awb).is_some_and(|l| l.master() == *master))
}

struct Plan {
    id: Uuid,
    hub: Uuid,
    /// The scanned parcel as the plan writes it.
    awb: String,
    awbs: Vec<String>,
}

async fn plan_with(
    conn: &mut PgConnection,
    tenant: Uuid,
    container: Uuid,
    master: &Awb,
) -> Result<Option<Plan>, LoadError> {
    let rows: Vec<(Uuid, Uuid, serde_json::Value)> = sqlx::query_as(
        "SELECT id, hub_id, placements FROM hub_ops.consolidation_plans
          WHERE container_id = $1 AND tenant_id = $2 AND status IN ('confirmed', 'loaded')",
    )
    .bind(container)
    .bind(tenant)
    .fetch_all(conn)
    .await?;
    for (id, hub, placements) in rows {
        let awbs = placed(placements)?;
        if let Some(awb) = place_of(&awbs, master).cloned() {
            return Ok(Some(Plan { id, hub, awb, awbs }));
        }
    }
    Ok(None)
}

/// Ticks the parcel off its plan once all its boxes are in.
async fn advance_plan(
    conn: &mut PgConnection,
    tenant: Uuid,
    user: Uuid,
    container: Uuid,
    master: &Awb,
    complete: bool,
) -> Result<Option<PlanProgress>, LoadError> {
    let Some(plan) = plan_with(conn, tenant, container, master).await? else {
        return Ok(None);
    };
    if complete {
        sqlx::query(
            "INSERT INTO hub_ops.consolidation_plan_loadings (plan_id, tenant_id, awb, scanned_by)
             VALUES ($1, $2, $3, $4) ON CONFLICT (plan_id, awb) DO NOTHING",
        )
        .bind(plan.id)
        .bind(tenant)
        .bind(&plan.awb)
        .bind(user)
        .execute(&mut *conn)
        .await?;
    }
    let loaded_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM hub_ops.consolidation_plan_loadings WHERE plan_id = $1 AND tenant_id = $2",
    )
    .bind(plan.id)
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await?;
    let total_count = i64::try_from(plan.awbs.len()).unwrap_or(i64::MAX);
    let just_completed = loaded_count >= total_count
        && sqlx::query(
            "UPDATE hub_ops.consolidation_plans SET status = 'loaded', updated_at = NOW()
              WHERE id = $1 AND tenant_id = $2 AND status = 'confirmed'",
        )
        .bind(plan.id)
        .bind(tenant)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            > 0;
    Ok(Some(PlanProgress {
        plan_id: plan.id,
        hub_id: plan.hub,
        awb: plan.awb,
        loaded_count,
        total_count,
        just_completed,
        awbs: plan.awbs,
    }))
}

/// A box came off: its parcel is no longer ticked, and a finished plan is open
/// again.
async fn set_back_plan(conn: &mut PgConnection, tenant: Uuid, container: Uuid, master: &Awb) -> Result<(), LoadError> {
    let Some(plan) = plan_with(conn, tenant, container, master).await? else {
        return Ok(());
    };
    sqlx::query("DELETE FROM hub_ops.consolidation_plan_loadings WHERE plan_id = $1 AND tenant_id = $2 AND awb = $3")
        .bind(plan.id)
        .bind(tenant)
        .bind(&plan.awb)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE hub_ops.consolidation_plans SET status = 'confirmed', updated_at = NOW()
          WHERE id = $1 AND tenant_id = $2 AND status = 'loaded'",
    )
    .bind(plan.id)
    .bind(tenant)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
