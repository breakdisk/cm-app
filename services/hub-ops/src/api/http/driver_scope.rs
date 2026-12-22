//! What a driver login may read. The driver role holds `shipment:read` for its
//! own work, so the tenant-wide hub reads need a second check.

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

pub fn require_office(c: &Claims) -> Result<(), AppError> {
    if is_driver_only(c) {
        return Err(AppError::Forbidden { resource: "hub operations".to_owned() });
    }
    Ok(())
}
