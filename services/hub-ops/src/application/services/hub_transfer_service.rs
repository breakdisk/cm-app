//! HubTransferService — orchestrates the cross-border hub transfer lifecycle.
//!
//! Event-first: every container/customs/scan transition persists state then emits
//! a Kafka event. Hub-ops never calls dispatch or carrier directly — it emits
//! `hub.shipment.dispatch_requested` / `hub.shipment.carrier_booking_requested`
//! and the downstream consumers react.
//!
//! ```text
//! scan (InboundReceive)        → emit hub.piece.scanned_inbound  → order-intake: AtHub
//! container.arrive_at_port()   → emit hub.container.arrived_at_port → engagement
//! container.enter_customs()    → manifest.hold()  → emit hub.container.customs_hold
//! container.clear_customs()    → manifest.clear() → emit hub.container.customs_cleared
//! container.release_domestic() → emit hub.container.released_domestic
//! container.deconsolidate()    → emit hub.container.deconsolidated + routing fan-out
//! ```

use std::sync::Arc;

use chrono::Utc;
use crate::partner_check::{Answer, PartnerCheck};
use crate::store_parcels::StoreHold;
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{
    envelope::Event,
    payloads::{
        ContainerArrivedAtPort, ContainerCustomsCleared, ContainerCustomsHold,
        ContainerDeconsolidated, ContainerReleasedDomestic, HubCarrierBookingRequested,
        HubDispatchRequested, PieceScannedInbound, ShipmentMilestoneDetail,
    },
    producer::KafkaProducer,
    topics,
};
use logisticos_types::{ContainerId, TenantId};
use uuid::Uuid;

use crate::application::services::hub_transfer_repositories::{
    HubInventoryRepository, HubLocationRepository, HubRoutingConfigRepository, HubScanRepository,
    HubTransferManifestRepository,
};
use crate::application::services::pallet_service::{ContainerRepository, PalletRepository};
use crate::application::services::HubRepository;
use crate::domain::entities::{
    HubId,
    container::Container, HubInventory, HubLocation, HubRoutingConfig, HubScan, HubTransferManifest,
    RoutingType, ScanType,
};

// ── Commands ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct ClearCustomsCommand {
    /// From the validated JWT, never the request body.
    pub tenant_id:          TenantId,
    pub container_id:       ContainerId,
    /// Hub agent who approved clearance — mandatory human gate.
    pub cleared_by:         Uuid,
    pub duties_total_cents: Option<i64>,
    pub customs_filing_ref: Option<String>,
    /// 3-char tenant code for duties invoice numbering (forwarded to payments).
    pub tenant_code:        String,
    /// Per-shipment recipients + duty payers (the "enrich from request" data).
    pub details:            Vec<ShipmentMilestoneDetail>,
}

#[derive(Debug)]
pub struct DeconsolidateCommand {
    /// From the validated JWT, never the request body.
    pub tenant_id:        TenantId,
    pub container_id:     ContainerId,
    /// Last-mile zone for routing-rule lookup at the destination hub.
    pub destination_zone: String,
    /// Shipments to fan out for last-mile (resolved from master AWBs by the caller).
    pub shipment_ids:     Vec<Uuid>,
    /// Enrichment supplied by the deconsolidate request — forwarded to the
    /// dispatch/carrier events so downstream SLA records are accurate.
    pub service_level:    String,
    pub sla_hours:        i64,
}

/// An opened container, and why its parcels were not handed to the rule's
/// partner, in words for the hub screen.
#[derive(Debug)]
pub struct Deconsolidated {
    pub container:           Container,
    pub not_sent_to_partner: Option<String>,
}

/// Where transfer events go. `KafkaProducer` outside tests.
#[async_trait::async_trait]
pub trait TransferEvents: Send + Sync {
    async fn publish_raw(&self, topic: &str, key: &str, payload: &str) -> anyhow::Result<()>;
}

#[async_trait::async_trait]
impl TransferEvents for KafkaProducer {
    async fn publish_raw(&self, topic: &str, key: &str, payload: &str) -> anyhow::Result<()> {
        KafkaProducer::publish_raw(self, topic, key, payload).await
    }
}

/// A zone's last-mile rule as it applies to one container.
struct Route {
    routing_type: RoutingType,
    carrier_id:   Option<Uuid>,
    window_mins:  i32,
    /// Why the rule's partner was left out.
    not_sent_to_partner: Option<String>,
}

// ── Service ─────────────────────────────────────────────────────────────────────

pub struct HubTransferService {
    hub_repo:       Arc<dyn HubRepository>,
    pallet_repo:    Arc<dyn PalletRepository>,
    container_repo: Arc<dyn ContainerRepository>,
    scan_repo:      Arc<dyn HubScanRepository>,
    location_repo:  Arc<dyn HubLocationRepository>,
    inventory_repo: Arc<dyn HubInventoryRepository>,
    manifest_repo:  Arc<dyn HubTransferManifestRepository>,
    routing_repo:   Arc<dyn HubRoutingConfigRepository>,
    kafka:          Arc<dyn TransferEvents>,
    /// Keeps a shipment from getting both a carrier and a store.
    store_hold:     Arc<dyn StoreHold>,
    /// Whether a rule's partner does last mile.
    partners:         Arc<dyn PartnerCheck>,
    /// Off is report mode: a closed partner is logged, nothing else changes.
    enforce_partners: bool,
}

impl HubTransferService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        hub_repo:       Arc<dyn HubRepository>,
        pallet_repo:    Arc<dyn PalletRepository>,
        container_repo: Arc<dyn ContainerRepository>,
        scan_repo:      Arc<dyn HubScanRepository>,
        location_repo:  Arc<dyn HubLocationRepository>,
        inventory_repo: Arc<dyn HubInventoryRepository>,
        manifest_repo:  Arc<dyn HubTransferManifestRepository>,
        routing_repo:   Arc<dyn HubRoutingConfigRepository>,
        kafka:          Arc<dyn TransferEvents>,
        store_hold:     Arc<dyn StoreHold>,
        partners:         Arc<dyn PartnerCheck>,
        enforce_partners: bool,
    ) -> Self {
        Self {
            hub_repo,
            pallet_repo,
            container_repo,
            scan_repo,
            location_repo,
            inventory_repo,
            manifest_repo,
            routing_repo,
            kafka,
            store_hold,
            partners,
            enforce_partners,
        }
    }

    async fn publish<T: serde::Serialize>(&self, topic: &str, event: &Event<T>) -> anyhow::Result<()> {
        let body = serde_json::to_string(event)?;
        self.kafka.publish_raw(topic, &event.tenant_id.to_string(), &body).await
    }

    // ── Scans ───────────────────────────────────────────────────────────────────

    /// Append an immutable scan. On `InboundReceive` emits `hub.piece.scanned_inbound`
    /// so order-intake marks the shipment `AtHub`.
    pub async fn record_scan(&self, scan: HubScan) -> AppResult<HubScan> {
        let tenant = scan.tenant_id.clone();
        self.require_hub(&tenant, scan.hub_id.inner()).await?;
        if let Some(p) = &scan.pallet_id {
            self.pallet_repo
                .find_by_id(p, &tenant)
                .await
                .map_err(AppError::Internal)?
                .ok_or_else(|| AppError::NotFound { resource: "Pallet", id: p.inner().to_string() })?;
        }
        if let Some(c) = &scan.container_id {
            self.load_container(&tenant, c).await?;
        }
        self.scan_repo.append(&scan).await.map_err(AppError::Internal)?;

        if scan.scan_type == ScanType::InboundReceive {
            let event = Event::new(
                "hub-ops",
                "hub.piece.scanned_inbound",
                scan.tenant_id.inner(),
                PieceScannedInbound {
                    piece_awb:        scan.piece_awb.as_str().to_string(),
                    master_awb:       scan.master_awb.as_str().to_string(),
                    shipment_id:      scan.shipment_id.inner(),
                    tenant_id:        scan.tenant_id.inner(),
                    hub_id:           scan.hub_id.inner(),
                    scanned_by:       scan.scanned_by,
                    device_timestamp: Some(scan.device_timestamp.to_rfc3339()),
                    server_timestamp: scan.server_timestamp.to_rfc3339(),
                },
            );
            self.publish(topics::HUB_PIECE_SCANNED_INBOUND, &event)
                .await
                .map_err(AppError::Internal)?;
        }

        tracing::info!(scan_id = %scan.id, scan_type = ?scan.scan_type, "Hub scan recorded");
        Ok(scan)
    }

    pub async fn list_scans(
        &self,
        shipment_id: Uuid,
        tenant_id:   Uuid,
    ) -> AppResult<Vec<HubScan>> {
        self.scan_repo
            .list_for_shipment(shipment_id, tenant_id)
            .await
            .map_err(AppError::Internal)
    }

    // ── Container transitions ─────────────────────────────────────────────────────

    /// InTransit → ArrivedAtPort (sea/air). Ensures a manifest exists and emits
    /// `hub.container.arrived_at_port`.
    pub async fn arrive_at_port(
        &self,
        tenant_id:    &TenantId,
        container_id: ContainerId,
        details:      Vec<ShipmentMilestoneDetail>,
    ) -> AppResult<Container> {
        let mut container = self.load_container(tenant_id, &container_id).await?;
        container.arrive_at_port().map_err(business_rule)?;
        self.container_repo.save(&container).await.map_err(AppError::Internal)?;
        self.load_or_create_manifest(&container).await?;

        let event = Event::new(
            "hub-ops",
            "hub.container.arrived_at_port",
            container.tenant_id.inner(),
            ContainerArrivedAtPort {
                container_id: container.id.inner(),
                tenant_id:    container.tenant_id.inner(),
                port_hub_id:  Some(container.destination_hub.inner()),
                master_awbs:  master_awb_strings(&container),
                details,
                arrived_at:   container.arrived_at.unwrap_or_else(Utc::now).to_rfc3339(),
            },
        );
        self.publish(topics::CONTAINER_ARRIVED_AT_PORT, &event)
            .await
            .map_err(AppError::Internal)?;
        Ok(container)
    }

    /// ArrivedAtPort → Customs. Holds the manifest and emits `hub.container.customs_hold`.
    pub async fn enter_customs(
        &self,
        tenant_id:    &TenantId,
        container_id: ContainerId,
        details:      Vec<ShipmentMilestoneDetail>,
    ) -> AppResult<Container> {
        let mut container = self.load_container(tenant_id, &container_id).await?;
        container.enter_customs().map_err(business_rule)?;
        self.container_repo.save(&container).await.map_err(AppError::Internal)?;

        let mut manifest = self.load_or_create_manifest(&container).await?;
        manifest.hold().map_err(business_rule)?;
        self.manifest_repo.save(&manifest).await.map_err(AppError::Internal)?;

        let event = Event::new(
            "hub-ops",
            "hub.container.customs_hold",
            container.tenant_id.inner(),
            ContainerCustomsHold {
                container_id: container.id.inner(),
                tenant_id:    container.tenant_id.inner(),
                master_awbs:  master_awb_strings(&container),
                details,
                held_at:      Utc::now().to_rfc3339(),
            },
        );
        self.publish(topics::CONTAINER_CUSTOMS_HOLD, &event)
            .await
            .map_err(AppError::Internal)?;
        Ok(container)
    }

    /// Customs → Released (human gate). Records duties/filing + `cleared_by` on the
    /// manifest and emits `hub.container.customs_cleared`.
    pub async fn clear_customs(&self, cmd: ClearCustomsCommand) -> AppResult<Container> {
        let mut container = self.load_container(&cmd.tenant_id, &cmd.container_id).await?;
        container.clear_customs().map_err(business_rule)?;
        self.container_repo.save(&container).await.map_err(AppError::Internal)?;

        let mut manifest = self.load_or_create_manifest(&container).await?;
        if cmd.duties_total_cents.is_some() {
            manifest.duties_total_cents = cmd.duties_total_cents;
        }
        if cmd.customs_filing_ref.is_some() {
            manifest.customs_filing_ref = cmd.customs_filing_ref.clone();
        }
        manifest.clear(cmd.cleared_by).map_err(business_rule)?;
        self.manifest_repo.save(&manifest).await.map_err(AppError::Internal)?;

        let event = Event::new(
            "hub-ops",
            "hub.container.customs_cleared",
            container.tenant_id.inner(),
            ContainerCustomsCleared {
                container_id:       container.id.inner(),
                tenant_id:          container.tenant_id.inner(),
                master_awbs:        master_awb_strings(&container),
                cleared_by:         cmd.cleared_by,
                duties_total_cents: manifest.duties_total_cents,
                customs_filing_ref: manifest.customs_filing_ref.clone(),
                tenant_code:        cmd.tenant_code.clone(),
                details:            cmd.details.clone(),
                cleared_at:         manifest.cleared_at.unwrap_or_else(Utc::now).to_rfc3339(),
            },
        );
        self.publish(topics::CONTAINER_CUSTOMS_CLEARED, &event)
            .await
            .map_err(AppError::Internal)?;
        Ok(container)
    }

    /// InTransit → Released (road, skips port/customs). Emits `hub.container.released_domestic`.
    pub async fn release_domestic(
        &self,
        tenant_id:    &TenantId,
        container_id: ContainerId,
    ) -> AppResult<Container> {
        let mut container = self.load_container(tenant_id, &container_id).await?;
        container.release_domestic().map_err(business_rule)?;
        self.container_repo.save(&container).await.map_err(AppError::Internal)?;

        let event = Event::new(
            "hub-ops",
            "hub.container.released_domestic",
            container.tenant_id.inner(),
            ContainerReleasedDomestic {
                container_id: container.id.inner(),
                tenant_id:    container.tenant_id.inner(),
                master_awbs:  master_awb_strings(&container),
                released_at:  Utc::now().to_rfc3339(),
            },
        );
        self.publish(topics::CONTAINER_RELEASED_DOMESTIC, &event)
            .await
            .map_err(AppError::Internal)?;
        Ok(container)
    }

    /// Released → Deconsolidated. Emits `hub.container.deconsolidated` then fans out a
    /// last-mile routing request per shipment based on the destination-zone routing rule.
    ///
    /// The rule and its partner are decided before the container is saved, so a
    /// refusal changes nothing and staff can try again.
    pub async fn deconsolidate(&self, cmd: DeconsolidateCommand) -> AppResult<Deconsolidated> {
        let mut container = self.load_container(&cmd.tenant_id, &cmd.container_id).await?;
        let children = container.deconsolidate().map_err(business_rule)?;
        let route = self.route_for(&container, &cmd.destination_zone).await?;
        // Someone else may have opened it while carrier was being asked.
        if !self.container_repo.claim_deconsolidation(&container).await.map_err(AppError::Internal)? {
            return Err(AppError::Conflict("This container has already been opened".into()));
        }

        // Auto-resolve shipment IDs from the container's master AWBs when the
        // caller (e.g. the MCP tool) did not supply them explicitly. This ensures
        // fan_out_routing emits dispatch/carrier events for every parcel.
        let resolved_ids: Vec<Uuid>;
        let cmd = if cmd.shipment_ids.is_empty() {
            let awbs = master_awb_strings(&container);
            resolved_ids = self
                .container_repo
                .resolve_awbs_to_shipment_ids(&awbs, &cmd.tenant_id)
                .await
                .map_err(AppError::Internal)?;
            tracing::info!(
                container_id = %container.id.inner(),
                resolved     = resolved_ids.len(),
                "deconsolidate: auto-resolved shipment IDs from master AWBs"
            );
            DeconsolidateCommand { shipment_ids: resolved_ids, ..cmd }
        } else {
            cmd
        };

        let child_awbs: Vec<String> = children.iter().map(|c| c.as_str().to_string()).collect();
        let event = Event::new(
            "hub-ops",
            "hub.container.deconsolidated",
            container.tenant_id.inner(),
            ContainerDeconsolidated {
                container_id:       container.id.inner(),
                tenant_id:          container.tenant_id.inner(),
                destination_hub_id: container.destination_hub.inner(),
                master_awbs:        master_awb_strings(&container),
                child_awbs,
                deconsolidated_at:  Utc::now().to_rfc3339(),
            },
        );
        self.publish(topics::CONTAINER_DECONSOLIDATED, &event)
            .await
            .map_err(AppError::Internal)?;

        let routed = self.fan_out_routing(&container, &cmd, &route).await?;
        let not_sent_to_partner = route
            .not_sent_to_partner
            .filter(|_| routed > 0)
            .map(|why| format!("{why} The parcels went to your own drivers."));
        Ok(Deconsolidated { container, not_sent_to_partner })
    }

    /// The destination-zone rule as it applies now: own drivers when there is no
    /// rule, and no partner that may not be handed parcels.
    async fn route_for(&self, container: &Container, destination_zone: &str) -> AppResult<Route> {
        let tenant_id = container.tenant_id.inner();
        let config = self
            .routing_repo
            .find(tenant_id, container.destination_hub.inner(), destination_zone)
            .await
            .map_err(AppError::Internal)?;
        let mut route = Route {
            routing_type: config.as_ref().map(|c| c.routing_type).unwrap_or(RoutingType::OwnDriver),
            carrier_id: config.as_ref().and_then(|c| c.carrier_id),
            window_mins: config.as_ref().map(|c| c.auto_fallback_window_mins).unwrap_or(0),
            not_sent_to_partner: None,
        };

        // Enforcing changes where these parcels go, so say so in either mode.
        if route.routing_type == RoutingType::Carrier && route.carrier_id.is_none() {
            tracing::warn!(
                %tenant_id, hub_id = %container.destination_hub.inner(), zone = destination_zone,
                at = "container_opening",
                "carrier rule without a partner"
            );
        }

        route.not_sent_to_partner = match (route.routing_type, route.carrier_id) {
            (RoutingType::OwnDriver, _) | (RoutingType::Auto, None) => None,
            // A rule saved before a partner was required.
            (RoutingType::Carrier, None) => self
                .enforce_partners
                .then(|| "The rule for this zone names no partner.".to_owned()),
            (_, Some(carrier_id)) => self.partner_refusal(tenant_id, carrier_id, "container_opening").await?,
        };
        if route.not_sent_to_partner.is_some() {
            if route.routing_type == RoutingType::Carrier {
                route.routing_type = RoutingType::OwnDriver;
            }
            route.carrier_id = None;
        }
        Ok(route)
    }

    /// Asks carrier once whether the partner does last mile. `Some` says why it
    /// must not be used. In report mode the answer is only logged: always `None`.
    async fn partner_refusal(
        &self,
        tenant_id:  Uuid,
        carrier_id: Uuid,
        at:         &'static str,
    ) -> AppResult<Option<String>> {
        let refused = self.enforce_partners;
        match self.partners.last_mile(tenant_id, carrier_id).await {
            Ok(Answer::Open) => Ok(None),
            Ok(Answer::Closed { partner, reason }) => {
                tracing::warn!(
                    %tenant_id, %carrier_id, service = "last_mile", %reason, at, refused,
                    "partner service closed"
                );
                let name = if partner.is_empty() { "This partner" } else { partner.as_str() };
                Ok(refused.then(|| closed_message(name, &reason)))
            }
            Err(error) => {
                tracing::warn!(
                    %tenant_id, %carrier_id, service = "last_mile", %error, at, refused,
                    "partner service could not be checked"
                );
                if refused {
                    return Err(AppError::ServiceUnavailable(
                        "The partner could not be checked, so nothing was changed. Try again.".into(),
                    ));
                }
                Ok(None)
            }
        }
    }

    /// Emit one dispatch/carrier request per shipment, as `route` says. Returns
    /// how many shipments were routed.
    async fn fan_out_routing(
        &self,
        container: &Container,
        cmd:       &DeconsolidateCommand,
        route:     &Route,
    ) -> AppResult<usize> {
        let destination_zone = cmd.destination_zone.as_str();
        let shipment_ids     = cmd.shipment_ids.as_slice();
        let service_level    = cmd.service_level.clone();
        let sla_hours        = cmd.sla_hours;
        let tenant_id = container.tenant_id.inner();
        let hub_id    = container.destination_hub.inner();
        let &Route { routing_type, carrier_id, window_mins, .. } = route;
        let now = Utc::now().to_rfc3339();

        let held = self
            .store_hold
            .held_shipments(tenant_id, shipment_ids)
            .await
            .map_err(AppError::Internal)?;

        let mut routed = 0;
        for &shipment_id in shipment_ids {
            if held.contains(&shipment_id) {
                tracing::info!(shipment_id = %shipment_id, "held by a store, not routed");
                continue;
            }
            match routing_type {
                RoutingType::Carrier => {
                    // Committed before publishing; a redelivery publishes again.
                    let free = self
                        .store_hold
                        .mark_carrier_routed(tenant_id, hub_id, shipment_id)
                        .await
                        .map_err(AppError::Internal)?;
                    if !free {
                        tracing::info!(shipment_id = %shipment_id, "held by a store, not routed");
                        continue;
                    }
                    let event = Event::new(
                        "hub-ops",
                        "hub.shipment.carrier_booking_requested",
                        tenant_id,
                        HubCarrierBookingRequested {
                            shipment_id,
                            tenant_id,
                            hub_id,
                            destination_zone: destination_zone.to_string(),
                            carrier_id,
                            service_level: service_level.clone(),
                            sla_hours,
                            total_cost_cents: 0,
                            requested_at: now.clone(),
                        },
                    );
                    self.publish(topics::HUB_CARRIER_BOOKING_REQUESTED, &event)
                        .await
                        .map_err(AppError::Internal)?;
                }
                RoutingType::OwnDriver | RoutingType::Auto => {
                    let fallback = if matches!(routing_type, RoutingType::Auto) { window_mins } else { 0 };
                    let event = Event::new(
                        "hub-ops",
                        "hub.shipment.dispatch_requested",
                        tenant_id,
                        HubDispatchRequested {
                            shipment_id,
                            tenant_id,
                            hub_id,
                            destination_zone: destination_zone.to_string(),
                            auto_fallback_window_mins: fallback,
                            service_level: service_level.clone(),
                            sla_hours,
                            total_cost_cents: 0,
                            fallback_carrier_id: if matches!(routing_type, RoutingType::Auto) { carrier_id } else { None },
                            requested_at: now.clone(),
                        },
                    );
                    self.publish(topics::HUB_DISPATCH_REQUESTED, &event)
                        .await
                        .map_err(AppError::Internal)?;
                }
            }
            routed += 1;
        }

        tracing::info!(
            container_id = %container.id.inner(),
            zone         = destination_zone,
            routing      = ?routing_type,
            shipments    = shipment_ids.len(),
            "Deconsolidation routing fan-out complete"
        );
        Ok(routed)
    }

    // ── Manifests / routing / locations / inventory (read + admin) ───────────────

    /// Transfer manifest for one of the caller's containers. `None` when the
    /// container has no manifest yet, or is not the caller's.
    pub async fn get_manifest(
        &self,
        tenant_id:    &TenantId,
        container_id: Uuid,
    ) -> AppResult<Option<HubTransferManifest>> {
        self.manifest_repo
            .find_by_container(container_id, tenant_id.inner())
            .await
            .map_err(AppError::Internal)
    }

    /// Container + its transfer manifest — backs the `get_container_status` MCP tool.
    pub async fn get_container_status(
        &self,
        tenant_id:    &TenantId,
        container_id: ContainerId,
    ) -> AppResult<(Container, Option<HubTransferManifest>)> {
        let container = self.load_container(tenant_id, &container_id).await?;
        let manifest  = self
            .manifest_repo
            .find_by_container(container_id.inner(), tenant_id.inner())
            .await
            .map_err(AppError::Internal)?;
        Ok((container, manifest))
    }

    pub async fn list_customs_queue(
        &self,
        hub_id:    Uuid,
        tenant_id: Uuid,
    ) -> AppResult<Vec<HubTransferManifest>> {
        self.require_hub(&TenantId::from_uuid(tenant_id), hub_id).await?;
        self.manifest_repo.list_in_customs(hub_id, tenant_id).await.map_err(AppError::Internal)
    }

    pub async fn upsert_routing_config(&self, config: &HubRoutingConfig) -> AppResult<()> {
        self.require_hub(&config.tenant_id, config.hub_id.inner()).await?;
        match (config.routing_type, config.carrier_id) {
            (RoutingType::OwnDriver, _) | (RoutingType::Auto, None) => {}
            // Its parcels would reach nobody, so this is refused in report mode too.
            (RoutingType::Carrier, None) => {
                return Err(AppError::Validation("Choose the partner for this rule".into()));
            }
            (_, Some(carrier_id)) => {
                if let Some(why) = self
                    .partner_refusal(config.tenant_id.inner(), carrier_id, "hub_rule")
                    .await?
                {
                    return Err(AppError::Conflict(why));
                }
            }
        }
        self.routing_repo.save(config).await.map_err(AppError::Internal)
    }

    pub async fn list_routing_configs(
        &self,
        hub_id:    Uuid,
        tenant_id: Uuid,
    ) -> AppResult<Vec<HubRoutingConfig>> {
        self.require_hub(&TenantId::from_uuid(tenant_id), hub_id).await?;
        self.routing_repo.list_for_hub(hub_id, tenant_id).await.map_err(AppError::Internal)
    }

    pub async fn create_location(&self, location: &HubLocation) -> AppResult<()> {
        self.require_hub(&location.tenant_id, location.hub_id.inner()).await?;
        self.location_repo.save(location).await.map_err(AppError::Internal)
    }

    pub async fn list_locations(
        &self,
        tenant_id: &TenantId,
        hub_id:    Uuid,
        zone_id:   Option<&str>,
    ) -> AppResult<Vec<HubLocation>> {
        self.require_hub(tenant_id, hub_id).await?;
        self.location_repo
            .list_for_hub(hub_id, tenant_id.inner(), zone_id)
            .await
            .map_err(AppError::Internal)
    }

    pub async fn check_in_inventory(&self, inventory: &HubInventory) -> AppResult<()> {
        self.require_hub(&inventory.tenant_id, inventory.hub_id.inner()).await?;
        // The location is a request-body id: it must be the caller's.
        self.location_repo
            .find_by_id(inventory.location_id, inventory.tenant_id.inner())
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound {
                resource: "HubLocation",
                id: inventory.location_id.to_string(),
            })?;
        self.inventory_repo.upsert(inventory).await.map_err(AppError::Internal)
    }

    pub async fn list_inventory_at(
        &self,
        tenant_id:   &TenantId,
        location_id: Uuid,
    ) -> AppResult<Vec<HubInventory>> {
        self.location_repo
            .find_by_id(location_id, tenant_id.inner())
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound {
                resource: "HubLocation",
                id: location_id.to_string(),
            })?;
        self.inventory_repo
            .list_at_location(location_id, tenant_id.inner())
            .await
            .map_err(AppError::Internal)
    }

    /// Move a unit to a new location in place (single-row update). Both the
    /// inventory record and the destination location must be the caller's.
    pub async fn move_inventory(
        &self,
        tenant_id:      &TenantId,
        inventory_id:   Uuid,
        to_location_id: Uuid,
    ) -> AppResult<()> {
        let rows = self
            .inventory_repo
            .move_to(inventory_id, to_location_id, tenant_id.inner())
            .await
            .map_err(AppError::Internal)?;
        if rows == 0 {
            return Err(AppError::NotFound {
                resource: "HubInventory",
                id: inventory_id.to_string(),
            });
        }
        Ok(())
    }

    // ── Internal helpers ──────────────────────────────────────────────────────────

    /// 404 unless `hub_id` is one of `tenant_id`'s hubs. Every hub id that
    /// arrives in a path, query or body goes through here.
    pub async fn require_hub(&self, tenant_id: &TenantId, hub_id: Uuid) -> AppResult<()> {
        self.hub_repo
            .find_by_id(&HubId::from_uuid(hub_id), tenant_id)
            .await
            .map_err(AppError::Internal)?
            .map(|_| ())
            .ok_or_else(|| AppError::NotFound { resource: "Hub", id: hub_id.to_string() })
    }

    async fn load_container(&self, tenant_id: &TenantId, id: &ContainerId) -> AppResult<Container> {
        self.container_repo
            .find_by_id(id, tenant_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound {
                resource: "Container",
                id: id.inner().to_string(),
            })
    }

    async fn load_or_create_manifest(&self, container: &Container) -> AppResult<HubTransferManifest> {
        if let Some(m) = self
            .manifest_repo
            .find_by_container(container.id.inner(), container.tenant_id.inner())
            .await
            .map_err(AppError::Internal)?
        {
            return Ok(m);
        }
        let manifest = HubTransferManifest::new(
            container.tenant_id.clone(),
            container.id.clone(),
            container.origin_hub_id.clone(),
            container.destination_hub.clone(),
            container.transport_mode,
        );
        self.manifest_repo.save(&manifest).await.map_err(AppError::Internal)?;
        Ok(manifest)
    }
}

fn master_awb_strings(container: &Container) -> Vec<String> {
    container.master_awbs.iter().map(|a| a.as_str().to_string()).collect()
}

fn business_rule<E: std::fmt::Display>(e: E) -> AppError {
    AppError::BusinessRule(e.to_string())
}

/// What staff read when a partner may not be handed parcels. `reason` is
/// carrier's code; one this service does not know reads as closed.
fn closed_message(partner: &str, reason: &str) -> String {
    let why = match reason {
        "partner_not_active" => "the partner is not active",
        "not_offered" => "the partner has not applied for last mile",
        "not_approved" => "its last mile service is not approved",
        "stopped" => "its last mile service was stopped",
        "paused" => "its last mile service is paused",
        "proof_expired" => "the proof for its last mile service has run out",
        "pickup_not_open" => "its pickup service is not open",
        "no_price_card" => "it has no price card",
        "unknown_partner" => "it is not on your list of partners",
        _ => "its last mile service is closed",
    };
    format!("{partner} cannot take last mile work: {why}. Open Carriers, choose the partner, and look at its services.")
}

#[cfg(test)]
mod closed_message_tests {
    use super::closed_message;

    #[test]
    fn each_reason_reads_as_words_and_says_where_to_fix_it() {
        for (reason, why) in [
            ("partner_not_active", "the partner is not active"),
            ("not_offered", "the partner has not applied for last mile"),
            ("not_approved", "its last mile service is not approved"),
            ("stopped", "its last mile service was stopped"),
            ("paused", "its last mile service is paused"),
            ("proof_expired", "the proof for its last mile service has run out"),
            ("pickup_not_open", "its pickup service is not open"),
            ("no_price_card", "it has no price card"),
            ("unknown_partner", "it is not on your list of partners"),
            ("something_new", "its last mile service is closed"),
        ] {
            assert_eq!(
                closed_message("Sample Partner", reason),
                format!("Sample Partner cannot take last mile work: {why}. Open Carriers, choose the partner, and look at its services."),
                "{reason}",
            );
        }
    }
}
