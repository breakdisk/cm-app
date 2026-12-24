//! A parcel a neighborhood store delivers.

use logisticos_types::Coordinates;
use uuid::Uuid;

/// A failed attempt is evidenced only this close to the address.
pub const EVIDENCE_RADIUS_M: f64 = 200.0;
/// The most parcels a manager gives one rider at once.
pub const MAX_BATCH: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Reserved,
    AtStore,
    Assigned,
    OutForDelivery,
    Delivered,
    Failed,
    ReturnPending,
    Returned,
    Cancelled,
}

impl JobStatus {
    pub const ALL: [Self; 9] = [
        Self::Reserved,
        Self::AtStore,
        Self::Assigned,
        Self::OutForDelivery,
        Self::Delivered,
        Self::Failed,
        Self::ReturnPending,
        Self::Returned,
        Self::Cancelled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::AtStore => "at_store",
            Self::Assigned => "assigned",
            Self::OutForDelivery => "out_for_delivery",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::ReturnPending => "return_pending",
            Self::Returned => "returned",
            Self::Cancelled => "cancelled",
        }
    }

    /// `None` for anything unknown: a status is never guessed.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Open jobs hold the shipment: one per shipment.
    pub const fn is_open(self) -> bool {
        !matches!(self, Self::Delivered | Self::Returned | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartnerJob {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub awb: String,
    pub carrier_id: Uuid,
    pub status: JobStatus,
    pub attempt_no: i32,
    pub rider_user_id: Option<Uuid>,
    pub route_id: Option<Uuid>,
    pub task_id: Option<Uuid>,
    pub parcel_status: Option<String>,
    pub parcel_version: i64,
    pub rate_id: Uuid,
    pub delivery_fee_cents: i64,
    pub failed_attempt_fee_cents: i64,
    pub currency: String,
    pub dest_lat: f64,
    pub dest_lng: f64,
    pub max_attempts: i16,
    pub version: i64,
}

impl PartnerJob {
    /// Reported missing or damaged: it goes to no rider, and only a delivery
    /// or the hub's return scan closes it.
    pub fn parcel_reported(&self) -> bool {
        matches!(self.parcel_status.as_deref(), Some("missing" | "damaged"))
    }

    pub fn attempts_exhausted(&self) -> bool {
        self.attempt_no >= i32::from(self.max_attempts)
    }
}

/// A reason, and a GPS fix at the address. No fix means no evidence.
pub fn evidence_ok(reason: Option<&str>, gps: Option<(f64, f64)>, dest: (f64, f64)) -> bool {
    let Some((lat, lng)) = gps else { return false };
    let reasoned = reason.is_some_and(|r| !r.trim().is_empty());
    let valid = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng);
    reasoned
        && valid
        && Coordinates { lat, lng }.distance_km(&Coordinates { lat: dest.0, lng: dest.1 }) * 1000.0
            <= EVIDENCE_RADIUS_M
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_round_trips_and_an_unknown_one_is_refused() {
        for s in JobStatus::ALL {
            assert_eq!(JobStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(JobStatus::parse("pending"), None);
        assert_eq!(JobStatus::parse(""), None);
    }

    #[test]
    fn evidence_needs_a_reason_and_a_fix_within_200_metres() {
        let dest = (14.5, 121.0);
        // 0.0015 degrees of latitude is about 167 m, 0.0022 about 245 m.
        assert!(evidence_ok(Some("nobody home"), Some((14.5015, 121.0)), dest));
        assert!(!evidence_ok(Some("nobody home"), Some((14.5022, 121.0)), dest));
        assert!(!evidence_ok(Some("nobody home"), None, dest));
        assert!(!evidence_ok(Some("  "), Some(dest), dest));
        assert!(!evidence_ok(None, Some(dest), dest));
        assert!(!evidence_ok(Some("x"), Some((f64::NAN, 121.0)), dest));
    }
}
