//! Internal service-to-service endpoint for billing clearance checks.
//!
//! Called by hub-ops before allowing a container to depart. Returns the
//! billing clearance status for a batch of shipment IDs.
//!
//! Route: `GET /v1/internal/billing-clearance?shipment_ids=<uuid>&shipment_ids=<uuid>...`
//!
//! No JWT required — the route sits behind Istio mTLS which gates caller identity.
//!
//! Response shape:
//! ```json
//! {
//!   "clearances": [
//!     { "shipment_id": "...", "is_cleared": true,  "unpaid_invoice_ids": [] },
//!     { "shipment_id": "...", "is_cleared": false, "unpaid_invoice_ids": ["..."] }
//!   ],
//!   "all_cleared": false
//! }
//! ```

use axum::{extract::{RawQuery, State}, Json};
use serde::Serialize;
use std::sync::Arc;
use uuid::Uuid;

use logisticos_errors::AppError;
use crate::api::http::AppState;

pub struct ClearanceQuery {
    pub shipment_ids: Vec<Uuid>,
}

impl ClearanceQuery {
    /// Parses `shipment_ids=<uuid>&shipment_ids=<uuid>...`. `axum::extract::Query`
    /// cannot read a repeated key into a `Vec`, so the form hub-ops sends was a
    /// 400 on every request. UUIDs need no percent-decoding.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let shipment_ids = raw
            .unwrap_or_default()
            .split('&')
            .filter_map(|pair| pair.strip_prefix("shipment_ids="))
            .map(|id| id.parse().map_err(|_| "shipment_ids must be UUIDs".to_owned()))
            .collect::<Result<_, _>>()?;
        Ok(Self { shipment_ids })
    }
}

#[derive(Serialize)]
pub struct ShipmentClearance {
    pub shipment_id:       Uuid,
    pub is_cleared:        bool,
    pub unpaid_invoice_ids: Vec<Uuid>,
}

#[derive(Serialize)]
pub struct BillingClearanceResponse {
    pub clearances:  Vec<ShipmentClearance>,
    pub all_cleared: bool,
}

/// `GET /v1/internal/billing-clearance?shipment_ids=<uuid>&...`
///
/// Returns clearing status for each requested shipment.
/// A shipment is "cleared" when it has no invoices in `draft` or `issued` status
/// that are outstanding (i.e., all are `paid`, `void`, or no invoice exists yet).
///
/// For Track A (Balikbayan) container departure, the guard is:
///   - If a non-draft invoice exists → cleared (invoice was raised, billing chain is open).
///   - If no invoice exists at all → cleared (parcel may not have a billing obligation).
///   - If any invoice is in `draft` status → NOT cleared (billing setup incomplete).
pub async fn get_billing_clearance(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
) -> Result<Json<BillingClearanceResponse>, AppError> {
    let q = ClearanceQuery::parse(raw.as_deref()).map_err(AppError::Validation)?;
    if q.shipment_ids.is_empty() {
        return Ok(Json(BillingClearanceResponse {
            clearances:  vec![],
            all_cleared: true,
        }));
    }

    let clearances = state.invoice_service
        .check_billing_clearance_batch(&q.shipment_ids)
        .await?;

    let all_cleared = clearances.iter().all(|c| c.is_cleared);

    Ok(Json(BillingClearanceResponse {
        clearances,
        all_cleared,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_repeated_shipment_id_is_read() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let q = ClearanceQuery::parse(Some(&format!("shipment_ids={a}&shipment_ids={b}"))).expect("the form hub-ops sends");
        assert_eq!(q.shipment_ids, vec![a, b]);
    }

    #[test]
    fn a_malformed_id_is_an_error_not_a_skipped_shipment() {
        assert!(ClearanceQuery::parse(Some("shipment_ids=nope")).is_err());
    }
}
