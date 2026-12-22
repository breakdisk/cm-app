//! Who may read hub data. Driver, customer and merchant roles hold
//! `shipment:read` for their own shipments, so the tenant-wide hub reads need a
//! second check. It names who belongs, so a mix of other roles never adds up to
//! access.

use logisticos_auth::{claims::Claims, rbac::permissions};
use logisticos_errors::AppError;

/// Office staff, or hub staff: they work the driver app with `hub_scanner`
/// granted on top of `driver`.
fn has_hub_authority(c: &Claims) -> bool {
    c.has_permission(permissions::FLEET_READ)
        || c.has_permission(permissions::SHIPMENT_UPDATE)
        || c.has_role("hub_scanner")
        || c.has_role("readonly")
}

fn allow(ok: bool) -> Result<(), AppError> {
    if ok {
        Ok(())
    } else {
        Err(AppError::Forbidden { resource: "hub operations".to_owned() })
    }
}

pub fn require_office(c: &Claims) -> Result<(), AppError> {
    allow(has_hub_authority(c))
}

/// For the one lookup every driver uses.
pub fn require_office_or_driver(c: &Claims) -> Result<(), AppError> {
    allow(has_hub_authority(c) || c.has_role("driver"))
}
