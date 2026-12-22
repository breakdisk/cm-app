//! Who may read hub data. Driver, customer and merchant roles hold
//! `shipment:read` for their own shipments, so the tenant-wide hub reads need a
//! second check.

use logisticos_auth::{claims::Claims, rbac::permissions};
use logisticos_errors::AppError;

/// A driver with no office or hub authority. Hub staff work the driver app with
/// `hub_scanner` granted on top of `driver`.
pub fn is_driver_only(c: &Claims) -> bool {
    c.has_role("driver")
        && !c.has_role("hub_scanner")
        && !c.has_role("readonly")
        && !c.has_permission(permissions::FLEET_READ)
}

/// A customer or merchant with no other role that belongs in a hub.
fn is_client_only(c: &Claims) -> bool {
    !c.roles.is_empty()
        && c.roles.iter().all(|r| matches!(r.as_str(), "customer" | "merchant" | "driver"))
        && c.roles.iter().any(|r| r != "driver")
        && !c.has_permission(permissions::FLEET_READ)
}

/// For the one lookup the driver app also uses.
pub fn refuse_clients(c: &Claims) -> Result<(), AppError> {
    if is_client_only(c) && !c.has_role("driver") {
        return Err(AppError::Forbidden { resource: "hub operations".to_owned() });
    }
    Ok(())
}

pub fn require_office(c: &Claims) -> Result<(), AppError> {
    if is_driver_only(c) || is_client_only(c) {
        return Err(AppError::Forbidden { resource: "hub operations".to_owned() });
    }
    Ok(())
}
