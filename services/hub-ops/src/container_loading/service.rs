use chrono::{DateTime, Utc};
use logisticos_errors::AppError;
use logisticos_types::awb::{Awb, ChildAwb};
use serde::Serialize;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;

use super::{
    gates::Gates,
    held::{store_held_awbs, Load},
    label::{self, Label},
    LoadError,
};
use crate::store_parcels::{adjust_load, lock_shipment};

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

/// A container on its way.
#[derive(Debug)]
pub struct Departed {
    pub master_awbs: Vec<String>,
    pub departed_at: DateTime<Utc>,
}

/// A shipment by its label, and its id when the hub has received it.
type Named = (String, Option<Uuid>);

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
        let (status, hub) = self.container(tenant, container).await?;
        if status != "planning" {
            return Err(LoadError::ContainerClosed);
        }
        let master = label.master();

        let held = store_held_awbs(&self.pool, tenant, Load { awbs: &[master.as_str()], ..Load::default() }).await?;
        if !held.is_empty() {
            return Err(LoadError::WithStore(held));
        }
        let shipment = received(&self.pool, tenant, hub, &[master.to_string()], true)
            .await?
            .into_iter()
            .find_map(|(_, id)| id)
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
        claim_boxes(&mut tx, tenant, container, &[piece.to_string()]).await?;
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

    /// Puts a sealed pallet in the container. What it carries is read here, never
    /// taken from the caller.
    pub async fn load_pallet(&self, tenant: Uuid, container: Uuid, pallet: Uuid) -> Result<Vec<String>, LoadError> {
        let (status, hub) = self.container(tenant, container).await?;
        let sealed: String = sqlx::query_scalar("SELECT status FROM hub_ops.pallets WHERE id = $1 AND tenant_id = $2")
            .bind(pallet)
            .bind(tenant)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::NotFound { resource: "pallet", id: pallet.to_string() })?;
        if status != "planning" {
            return Err(LoadError::ContainerClosed);
        }
        if sealed != "sealed" {
            return Err(LoadError::PalletNotSealed);
        }
        let held = store_held_awbs(&self.pool, tenant, Load { pallet: Some(pallet), ..Load::default() }).await?;
        if !held.is_empty() {
            return Err(LoadError::WithStore(held));
        }
        let pieces: Vec<String> = sqlx::query_scalar(
            "SELECT piece_awb FROM hub_ops.pallet_pieces WHERE pallet_id = $1 AND tenant_id = $2 ORDER BY piece_awb",
        )
        .bind(pallet)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await?;
        let mut masters: Vec<String> = pieces.iter().map(|p| p.chars().take(16).collect()).collect();
        masters.dedup();
        let shipments = received(&self.pool, tenant, hub, &masters, true).await?;
        self.require_cleared(tenant, &shipments).await?;

        let mut tx = self.pool.begin().await?;
        lock_open(&mut tx, tenant, container).await?;
        claim_boxes(&mut tx, tenant, container, &pieces).await?;
        sqlx::query(
            "INSERT INTO hub_ops.container_pallets (container_id, pallet_id, tenant_id) VALUES ($1, $2, $3)
             ON CONFLICT (container_id, pallet_id) DO NOTHING",
        )
        .bind(container)
        .bind(pallet)
        .bind(tenant)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE hub_ops.containers
                SET master_awbs = ARRAY(SELECT DISTINCT unnest(master_awbs || $3::text[])), updated_at = NOW()
              WHERE id = $1 AND tenant_id = $2",
        )
        .bind(container)
        .bind(tenant)
        .bind(&masters)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(masters)
    }

    /// Nothing more goes in or comes off.
    pub async fn close(&self, tenant: Uuid, container: Uuid) -> Result<(), LoadError> {
        let (status, hub) = self.container(tenant, container).await?;
        if status != "planning" {
            return Err(LoadError::NotOpen);
        }
        self.require_ready(tenant, container, hub).await?;

        let mut tx = self.pool.begin().await?;
        if lock_status(&mut tx, tenant, container).await? != "planning" {
            return Err(LoadError::NotOpen);
        }
        if on_board(&mut *tx, tenant, container).await?.is_empty() {
            return Err(LoadError::Empty);
        }
        let short: Vec<String> = sqlx::query_scalar(
            "SELECT l.awb
               FROM (SELECT left(piece_awb, 16) AS awb, max(expected_pieces) AS expected, count(*) AS boxes
                       FROM hub_ops.container_loose_pieces
                      WHERE container_id = $1 AND tenant_id = $2
                      GROUP BY left(piece_awb, 16)) l
              WHERE l.expected <> l.boxes + (
                    SELECT count(*) FROM hub_ops.container_pallets c
                      JOIN hub_ops.pallet_pieces p ON p.pallet_id = c.pallet_id AND p.tenant_id = $2
                     WHERE c.container_id = $1 AND c.tenant_id = $2 AND left(p.piece_awb, 16) = l.awb)
              ORDER BY l.awb",
        )
        .bind(container)
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;
        if !short.is_empty() {
            return Err(LoadError::PartLoaded(short));
        }
        set_status(&mut tx, tenant, container, "manifested").await?;
        tx.commit().await?;
        tracing::info!(%container, "container closed");
        Ok(())
    }

    /// Open again, until it leaves.
    pub async fn reopen(&self, tenant: Uuid, container: Uuid) -> Result<(), LoadError> {
        let mut tx = self.pool.begin().await?;
        if lock_status(&mut tx, tenant, container).await? != "manifested" {
            return Err(LoadError::NotClosed);
        }
        set_status(&mut tx, tenant, container, "planning").await?;
        tx.commit().await?;
        tracing::info!(%container, "container reopened");
        Ok(())
    }

    /// The container leaves its origin hub, and its shipments with it.
    pub async fn depart(
        &self,
        tenant: Uuid,
        container: Uuid,
        eta: Option<DateTime<Utc>>,
        carrier_ref: Option<String>,
    ) -> Result<Departed, LoadError> {
        let (status, hub) = self.container(tenant, container).await?;
        if !is_closed(&status) {
            return Err(LoadError::NotClosed);
        }
        self.require_ready(tenant, container, hub).await?;

        let mut tx = self.pool.begin().await?;
        if !is_closed(&lock_status(&mut tx, tenant, container).await?) {
            return Err(LoadError::NotClosed);
        }
        let master_awbs = on_board(&mut *tx, tenant, container).await?;
        let shipments = received(&mut *tx, tenant, hub, &master_awbs, false).await?;
        let mut ids: Vec<Uuid> = shipments.iter().filter_map(|(_, id)| *id).collect();
        ids.sort_unstable();
        // With the shipments locked, none can be given to a MicroHub meanwhile.
        for id in &ids {
            lock_shipment(&mut tx, *id).await?;
        }
        let held = store_held_awbs(&mut *tx, tenant, Load { container: Some(container), ..Load::default() }).await?;
        if !held.is_empty() {
            return Err(LoadError::SomeWithStore(held));
        }
        let departed_at: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE hub_ops.containers
                SET status = 'in_transit', departed_at = NOW(), updated_at = NOW(), master_awbs = $3,
                    estimated_arrival = COALESCE($4, estimated_arrival), carrier_ref = COALESCE($5, carrier_ref)
              WHERE id = $1 AND tenant_id = $2
          RETURNING departed_at",
        )
        .bind(container)
        .bind(tenant)
        .bind(&master_awbs)
        .bind(eta)
        .bind(carrier_ref.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()))
        .fetch_one(&mut *tx)
        .await?;
        let left = sqlx::query(
            "UPDATE hub_ops.parcel_inductions SET status = 'dispatched', dispatched_at = NOW()
              WHERE tenant_id = $1 AND hub_id = $2 AND shipment_id = ANY($3) AND status IN ('inducted', 'sorted')",
        )
        .bind(tenant)
        .bind(hub)
        .bind(&ids)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        adjust_load(&mut tx, tenant, hub, -i64::try_from(left).unwrap_or(0)).await?;
        tx.commit().await?;
        tracing::info!(%container, shipments = master_awbs.len(), "container departed");
        Ok(Departed { master_awbs, departed_at })
    }

    /// Every shipment on board may leave: checked at closing and again at
    /// departure, because either can change in between.
    async fn require_ready(&self, tenant: Uuid, container: Uuid, hub: Uuid) -> Result<(), LoadError> {
        let held =
            store_held_awbs(&self.pool, tenant, Load { container: Some(container), ..Load::default() }).await?;
        if !held.is_empty() {
            return Err(LoadError::SomeWithStore(held));
        }
        let awbs = on_board(&self.pool, tenant, container).await?;
        if awbs.is_empty() {
            return Err(LoadError::Empty);
        }
        let shipments = received(&self.pool, tenant, hub, &awbs, false).await?;
        self.require_cleared(tenant, &shipments).await
    }

    /// Received here, paid and picked up. A shipment the hub does not know cannot
    /// be checked, so it is refused.
    async fn require_cleared(&self, tenant: Uuid, shipments: &[Named]) -> Result<(), LoadError> {
        let unknown: Vec<String> = shipments.iter().filter(|(_, id)| id.is_none()).map(|(a, _)| a.clone()).collect();
        if !unknown.is_empty() {
            return Err(LoadError::NeverReceived(unknown));
        }
        let ids: Vec<Uuid> = shipments.iter().filter_map(|(_, id)| *id).collect();
        let named = |blocked: Vec<Uuid>| -> Vec<String> {
            shipments.iter().filter(|(_, id)| id.is_some_and(|id| blocked.contains(&id))).map(|(a, _)| a.clone()).collect()
        };
        let unpaid = self.gates.unpaid(&ids).await?;
        if !unpaid.is_empty() {
            return Err(LoadError::SomeUnpaid(named(unpaid)));
        }
        let missing = self.gates.missing_pickup(tenant, &ids).await?;
        if !missing.is_empty() {
            return Err(LoadError::SomeWithoutPickup(named(missing)));
        }
        Ok(())
    }

    /// Status and origin hub.
    async fn container(&self, tenant: Uuid, container: Uuid) -> Result<(String, Uuid), LoadError> {
        Ok(sqlx::query_as("SELECT status, origin_hub_id FROM hub_ops.containers WHERE id = $1 AND tenant_id = $2")
            .bind(container)
            .bind(tenant)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| no_container(container))?)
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

/// `sealed` is not set by anything today, but the table allows it.
fn is_closed(status: &str) -> bool {
    matches!(status, "manifested" | "sealed")
}

/// Locks the container row until the transaction ends, so nothing is loaded
/// while it is being closed.
async fn lock_status(conn: &mut PgConnection, tenant: Uuid, container: Uuid) -> Result<String, LoadError> {
    Ok(sqlx::query_scalar("SELECT status FROM hub_ops.containers WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
        .bind(container)
        .bind(tenant)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| no_container(container))?)
}

async fn lock_open(conn: &mut PgConnection, tenant: Uuid, container: Uuid) -> Result<(), LoadError> {
    if lock_status(conn, tenant, container).await? == "planning" { Ok(()) } else { Err(LoadError::ContainerClosed) }
}

async fn set_status(conn: &mut PgConnection, tenant: Uuid, container: Uuid, to: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE hub_ops.containers SET status = $3, updated_at = NOW() WHERE id = $1 AND tenant_id = $2")
        .bind(container)
        .bind(tenant)
        .bind(to)
        .execute(conn)
        .await?;
    Ok(())
}

/// Refuses boxes that are in a container still on its way, loose or on a pallet.
/// They stay locked, so two containers cannot take one box at the same moment.
async fn claim_boxes(
    conn: &mut PgConnection,
    tenant: Uuid,
    container: Uuid,
    pieces: &[String],
) -> Result<(), LoadError> {
    // One order for everyone, so two pallets cannot wait for each other.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(b.piece, 0))
           FROM (SELECT DISTINCT unnest($1::text[]) AS piece ORDER BY 1) b",
    )
    .bind(pieces)
    .execute(&mut *conn)
    .await?;
    let taken: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT c.id, b.piece_awb
           FROM (SELECT container_id, piece_awb FROM hub_ops.container_loose_pieces
                  WHERE tenant_id = $1 AND piece_awb = ANY($2)
                 UNION ALL
                 SELECT cp.container_id, p.piece_awb FROM hub_ops.container_pallets cp
                   JOIN hub_ops.pallet_pieces p ON p.pallet_id = cp.pallet_id AND p.tenant_id = $1
                  WHERE cp.tenant_id = $1 AND p.piece_awb = ANY($2)) b
           JOIN hub_ops.containers c ON c.id = b.container_id AND c.tenant_id = $1
          WHERE c.status NOT IN ('delivered', 'deconsolidated')
          ORDER BY (c.id = $3) DESC, b.piece_awb
          LIMIT 1",
    )
    .bind(tenant)
    .bind(pieces)
    .bind(container)
    .fetch_optional(conn)
    .await?;
    match taken {
        None => Ok(()),
        Some((id, piece)) if id == container => Err(LoadError::AlreadyLoaded(piece)),
        Some((id, piece)) => Err(LoadError::LoadedElsewhere { piece, container: id }),
    }
}

/// The shipments with a box in the container, loose or on a pallet.
async fn on_board(db: impl PgExecutor<'_>, tenant: Uuid, container: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT left(piece_awb, 16) AS awb FROM hub_ops.container_loose_pieces
          WHERE container_id = $1 AND tenant_id = $2
         UNION
         SELECT left(p.piece_awb, 16) FROM hub_ops.container_pallets c
           JOIN hub_ops.pallet_pieces p ON p.pallet_id = c.pallet_id AND p.tenant_id = $2
          WHERE c.container_id = $1 AND c.tenant_id = $2
          ORDER BY awb",
    )
    .bind(container)
    .bind(tenant)
    .fetch_all(db)
    .await
}

/// The shipment ids the hub received these labels under; `still_here` leaves out
/// those that already left. Compared as letters and digits: a parcel may have
/// been received with its compact barcode, or with one box's label.
async fn received(
    db: impl PgExecutor<'_>,
    tenant: Uuid,
    hub: Uuid,
    awbs: &[String],
    still_here: bool,
) -> Result<Vec<Named>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT a.awb, i.shipment_id
           FROM unnest($3::text[]) AS a(awb)
           LEFT JOIN hub_ops.parcel_inductions i
             ON i.tenant_id = $1 AND i.hub_id = $2 AND (NOT $4 OR i.status IN ('inducted', 'sorted'))
            AND left(regexp_replace(upper(i.tracking_number), '[^A-Z0-9]', '', 'g'), 14)
              = regexp_replace(a.awb, '-', '', 'g')
          ORDER BY a.awb",
    )
    .bind(tenant)
    .bind(hub)
    .bind(awbs)
    .bind(still_here)
    .fetch_all(db)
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
