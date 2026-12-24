use std::sync::Arc;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use logisticos_auth::partner::PartnerAccess;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{awb::Awb, ShipmentId};

use crate::{
    application::services::shipment_service::{authorize_shipment, ShipmentListFilter, ShipmentRepository},
    domain::value_objects::cancel_authority::{effective_merchant_filter, Actor, ActingAs},
    domain::entities::shipment::Shipment,
};

#[derive(Debug, Deserialize)]
pub struct ListShipmentsQuery {
    pub status:      Option<String>,
    pub merchant_id: Option<Uuid>,
    /// One tracking number, in any form `Awb::parse` reads.
    pub awb:         Option<String>,
    pub page:        Option<i64>,
    pub per_page:    Option<i64>,
}

/// Internal billing query — used by payments' BillingAggregationService to
/// pull the set of delivered shipments a merchant owes for in a period.
#[derive(Debug, Deserialize)]
pub struct BillingShipmentsQuery {
    pub tenant_id:   Uuid,
    pub merchant_id: Uuid,
    /// Inclusive — typically the first instant of the billing period.
    pub from:        DateTime<Utc>,
    /// Exclusive — typically the first instant of the following period.
    pub to:          DateTime<Utc>,
}

/// Billing-ready breakdown for a single delivered shipment.
/// Mirrors `payments::ShipmentBillingDto`; kept here so order-intake owns the shape.
#[derive(Debug, Serialize)]
pub struct BillingShipmentDto {
    pub shipment_id:          Uuid,
    pub awb:                  String,
    pub merchant_id:          Uuid,
    pub currency:             String,
    pub base_freight_cents:   i64,
    pub fuel_surcharge_cents: i64,
    pub insurance_cents:      i64,
    pub total_cents:          i64,
    pub delivered_at:         DateTime<Utc>,
}

pub struct ShipmentQueryService {
    repo: Arc<dyn ShipmentRepository>,
}

impl ShipmentQueryService {
    pub fn new(repo: Arc<dyn ShipmentRepository>) -> Self {
        Self { repo }
    }

    /// A user-facing read. Tenant always enforced; merchants and customers see
    /// only their own. `get_by_id` below stays for mesh-internal callers.
    ///
    /// A partner-scoped token additionally needs the shipment linked to its
    /// partner. An unlinked shipment answers exactly like a missing one, so a
    /// partner cannot probe which ids exist.
    pub async fn get_for(
        &self,
        id: Uuid,
        acting_as: &ActingAs,
        partner: PartnerAccess,
    ) -> AppResult<Shipment> {
        let shipment = self.get_by_id(id).await?;
        authorize_shipment(acting_as, &shipment)?;
        if let PartnerAccess::Scoped(carrier_id) = partner {
            let linked = self
                .repo
                .is_linked(shipment.tenant_id.inner(), id, carrier_id)
                .await
                .map_err(AppError::Internal)?;
            if !linked {
                return Err(AppError::NotFound { resource: "Shipment", id: id.to_string() });
            }
        }
        Ok(shipment)
    }

    /// Unscoped. Only for `/v1/internal/*` callers, which Istio asserts.
    pub async fn get_by_id(&self, id: Uuid) -> AppResult<Shipment> {
        self.repo
            .find_by_id(&ShipmentId::from_uuid(id))
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Shipment", id: id.to_string() })
    }

    /// A user-facing list. Tenant is always enforced, and an owner-scoped
    /// caller sees only what they booked whatever `merchant_id` they pass.
    pub async fn list(
        &self,
        actor: &Actor,
        partner: PartnerAccess,
        q: ListShipmentsQuery,
    ) -> AppResult<(Vec<Shipment>, i64)> {
        let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
        let page     = q.page.unwrap_or(1).max(1);
        let filter = ShipmentListFilter {
            tenant_id: actor.tenant_id,
            merchant_id: effective_merchant_filter(actor, q.merchant_id),
            status: q.status,
            updated_from: None,
            updated_to:   None,
            partner_id: match partner {
                PartnerAccess::Scoped(carrier_id) => Some(carrier_id),
                PartnerAccess::Unscoped => None,
            },
            // A number that does not parse still filters: it matches nothing.
            awb: q.awb.map(|raw| Awb::parse(&raw).map_or_else(|_| raw.trim().to_owned(), |awb| awb.as_str().to_owned())),
            limit:  per_page,
            offset: (page - 1) * per_page,
        };
        self.repo.list(&filter).await.map_err(AppError::Internal)
    }

    /// Internal use: enumerate delivered shipments for a merchant in a time window,
    /// with fee breakdown computed per the same rules as `/internal/shipments/:id/billing`.
    ///
    /// Paginates in 500-row chunks to cap memory for large merchants; caller
    /// receives the full flattened list.
    pub async fn list_for_billing(
        &self,
        q: BillingShipmentsQuery,
    ) -> AppResult<Vec<BillingShipmentDto>> {
        const CHUNK: i64 = 500;
        let mut out   = Vec::new();
        let mut offset = 0i64;
        loop {
            let filter = ShipmentListFilter {
                tenant_id:    q.tenant_id,
                merchant_id:  Some(q.merchant_id),
                status:       Some("delivered".into()),
                updated_from: Some(q.from),
                updated_to:   Some(q.to),
                // Mesh-internal billing reads the merchant's whole period.
                partner_id:   None,
                awb:          None,
                limit:        CHUNK,
                offset,
            };
            let (chunk, _total) = self.repo.list(&filter).await.map_err(AppError::Internal)?;
            if chunk.is_empty() { break; }
            let chunk_len = chunk.len() as i64;
            let ids: Vec<Uuid> = chunk.iter().map(|s| s.id.inner()).collect();
            let fees = self.repo.booking_fees(&ids).await.map_err(AppError::Internal)?;
            for s in chunk {
                // A price fixed at booking is billed as it is: nothing on top.
                let (base_freight, fuel_surcharge, insurance, currency) = match fees.get(&s.id.inner()) {
                    Some((fee, currency)) => (*fee, 0, 0, currency.clone()),
                    None => {
                        let base = s.compute_base_fee();
                        let fuel = (base.amount as f64 * 0.05).round() as i64;
                        let insurance = s.declared_value
                            .as_ref()
                            .map(|v| (v.amount as f64 * 0.005).round() as i64)
                            .unwrap_or(0);
                        (base.amount, fuel, insurance, format!("{:?}", base.currency))
                    }
                };
                let total = base_freight + fuel_surcharge + insurance;
                out.push(BillingShipmentDto {
                    shipment_id:          s.id.inner(),
                    awb:                  s.awb.as_str().to_string(),
                    merchant_id:          s.merchant_id.inner(),
                    currency,
                    base_freight_cents:   base_freight,
                    fuel_surcharge_cents: fuel_surcharge,
                    insurance_cents:      insurance,
                    total_cents:          total,
                    delivered_at:         s.updated_at,
                });
            }
            if chunk_len < CHUNK { break; }
            offset += CHUNK;
        }
        Ok(out)
    }
}
