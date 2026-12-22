//! What a driver may read. The driver role holds `dispatch:view` for its own
//! work, so the tenant-wide reads need a second check.

use logisticos_auth::{claims::Claims, rbac::permissions};
use logisticos_errors::AppError;

/// A driver with no office authority. `fleet:read` is the operator marker,
/// as in the driver-ops roster; `readonly` is an office role without it.
pub fn is_driver_only(c: &Claims) -> bool {
    c.has_role("driver") && !c.has_role("readonly") && !c.has_permission(permissions::FLEET_READ)
}

pub fn require_office(c: &Claims, resource: &str) -> Result<(), AppError> {
    if is_driver_only(c) {
        return Err(AppError::Forbidden { resource: resource.to_owned() });
    }
    Ok(())
}
