/// Shipment tracking read model.
///
/// This is a projection / materialised view of shipment state.
/// The authoritative source is order-intake; this service owns the
/// customer-facing presentation layer and event timeline.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use logisticos_events::payloads::ShipmentStatusChanged;
use logisticos_types::TenantId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackingStatus {
    Pending,
    Confirmed,
    AssignedToDriver,
    OutForPickup,
    PickedUp,
    InTransit,
    OutForDelivery,
    DeliveryAttempted,
    Delivered,
    DeliveryFailed,
    Cancelled,
    ReturnInitiated,
    Returned,
}

impl TrackingStatus {
    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Pending           => "Order Placed",
            Self::Confirmed         => "Order Confirmed",
            Self::AssignedToDriver  => "Driver Assigned",
            Self::OutForPickup      => "Driver On The Way",
            Self::PickedUp          => "Package Picked Up",
            Self::InTransit         => "In Transit",
            Self::OutForDelivery    => "Out for Delivery",
            Self::DeliveryAttempted => "Delivery Attempted",
            Self::Delivered         => "Delivered",
            Self::DeliveryFailed    => "Delivery Failed",
            Self::Cancelled         => "Cancelled",
            Self::ReturnInitiated   => "Return Initiated",
            Self::Returned          => "Returned",
        }
    }

    /// True if this is a terminal status — no further updates expected.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Delivered | Self::Cancelled | Self::Returned)
    }
}

/// Immutable point-in-time entry on the tracking timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusEvent {
    pub status:      TrackingStatus,
    pub description: String,
    pub occurred_at: DateTime<Utc>,
    /// Optional driver or hub location at the time of the event.
    pub location:    Option<String>,
}

/// Live driver position — updated via LocationUpdated Kafka events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriverPosition {
    pub lat:          f64,
    pub lng:          f64,
    pub updated_at:   DateTime<Utc>,
}

/// The core read model: everything a customer or merchant needs to display
/// a rich tracking page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackingRecord {
    pub shipment_id:          Uuid,
    pub tenant_id:            TenantId,
    pub tracking_number:      String,

    /// Who booked it (order-intake's `merchant_id`, which is the booking
    /// user). Owner-scoped readers see only their own. `None` on records
    /// projected before the owner was carried.
    #[serde(default)]
    pub owner_id:             Option<Uuid>,

    pub current_status:       TrackingStatus,
    pub status_history:       Vec<StatusEvent>,   // chronological, JSONB in DB

    // Addresses (display only)
    pub origin_address:       String,
    pub destination_address:  String,

    // Driver info (populated once assigned)
    pub driver_id:            Option<Uuid>,
    pub driver_name:          Option<String>,
    pub driver_phone:         Option<String>,
    pub driver_position:      Option<DriverPosition>,

    // Timing
    pub estimated_delivery:   Option<DateTime<Utc>>,
    pub delivered_at:         Option<DateTime<Utc>>,

    // POD
    pub pod_id:               Option<Uuid>,
    pub recipient_name:       Option<String>,

    // Attempt tracking
    pub attempt_number:       u8,
    pub next_attempt_at:      Option<DateTime<Utc>>,
    pub reschedule_count:     i32,

    /// Version of the last status change order-intake announced. 0 until the
    /// first one, and until then driver events move the status.
    #[serde(skip)]
    pub status_version:       i64,
    /// Why the driver's last attempt failed, waiting for its announcement.
    #[serde(skip)]
    pub failure_reason:       Option<String>,

    pub created_at:           DateTime<Utc>,
    pub updated_at:           DateTime<Utc>,
}

impl TrackingRecord {
    pub fn new(
        shipment_id: Uuid,
        tenant_id: TenantId,
        tracking_number: String,
        origin_address: String,
        destination_address: String,
    ) -> Self {
        let now = Utc::now();
        let initial_event = StatusEvent {
            status:      TrackingStatus::Pending,
            description: "Order placed".into(),
            occurred_at: now,
            location:    None,
        };
        Self {
            shipment_id,
            tenant_id,
            tracking_number,
            owner_id:            None,
            current_status:      TrackingStatus::Pending,
            status_history:      vec![initial_event],
            origin_address,
            destination_address,
            driver_id:           None,
            driver_name:         None,
            driver_phone:        None,
            driver_position:     None,
            estimated_delivery:  None,
            delivered_at:        None,
            pod_id:              None,
            recipient_name:      None,
            attempt_number:      0,
            next_attempt_at:     None,
            reschedule_count:    0,
            status_version:      0,
            failure_reason:      None,
            created_at:          now,
            updated_at:          now,
        }
    }

    /// Stamp who booked it. Set once, from `shipment.created`.
    #[must_use]
    pub fn with_owner(mut self, owner_id: Uuid) -> Self {
        self.owner_id = Some(owner_id);
        self
    }

    /// Transition to a new status, appending to the history.
    pub fn transition(&mut self, status: TrackingStatus, description: String, location: Option<String>) {
        // Don't append duplicate adjacent status.
        if self.current_status == status {
            return;
        }
        // Don't allow backward transitions from terminal state.
        if self.current_status.is_terminal() {
            return;
        }
        self.status_history.push(StatusEvent {
            status:      status.clone(),
            description,
            occurred_at: Utc::now(),
            location,
        });
        self.current_status = status;
        self.updated_at = Utc::now();
    }

    /// Apply order-intake's word on the status. A repeat or an older change is
    /// ignored; a newer one applies also over a finished status.
    pub fn announce(&mut self, change: &ShipmentStatusChanged) {
        use TrackingStatus::*;

        if change.version <= self.status_version {
            return;
        }
        self.status_version = change.version;
        let driver_reason = self.failure_reason.take();
        let from = change.from_status.as_deref();
        let mut location = None;

        let (shown, line): (TrackingStatus, String) = match change.to_status.as_str() {
            "pending" => (Pending, "Order placed".into()),
            "confirmed" if matches!(from, None | Some("pending")) => {
                (Confirmed, "Shipment confirmed".into())
            }
            "confirmed" => (Confirmed, "Delivery rescheduled".into()),
            "pickup_assigned" if from == Some("out_for_delivery") => {
                (OutForDelivery, "A driver is assigned to your delivery".into())
            }
            "pickup_assigned" => (AssignedToDriver, "Driver assigned to your shipment".into()),
            "picked_up" => {
                location = Some(self.origin_address.clone());
                (PickedUp, "Package picked up by driver".into())
            }
            "at_hub" => (InTransit, "Arrived at the hub".into()),
            "in_transit" => (
                InTransit,
                match from {
                    Some("customs_hold") => "Cleared customs",
                    Some("at_hub") => "Left the hub",
                    _ => "On its way",
                }
                .into(),
            ),
            "customs_hold" => (InTransit, "Held at customs".into()),
            "piece_exception" => (InTransit, "A piece of your shipment is being checked".into()),
            "out_for_delivery" => (OutForDelivery, "Out for delivery".into()),
            "partial_delivery" => (OutForDelivery, "Part of your shipment was delivered".into()),
            "failed" if from == Some("delivery_attempted") => {
                (DeliveryFailed, "Delivery failed".into())
            }
            to @ ("delivery_attempted" | "failed") => {
                self.attempt_number = self.attempt_number.saturating_add(1);
                let reason = driver_reason
                    .or_else(|| change.reason.as_deref().filter(|r| !r.is_empty()).map(in_words));
                let shown = if to == "failed" { DeliveryFailed } else { DeliveryAttempted };
                (shown, attempt_line(self.attempt_number, reason.as_deref()))
            }
            "delivered" => {
                self.delivered_at.get_or_insert(change.occurred_at);
                let line = match &self.recipient_name {
                    Some(name) => delivered_to(name),
                    None => DELIVERED.into(),
                };
                (Delivered, line)
            }
            "cancelled" => (Cancelled, CANCELLED.into()),
            "returned" => (Returned, "Returned to the sender".into()),
            unknown => {
                tracing::warn!(
                    shipment_id = %self.shipment_id, status = unknown,
                    "announced status is not known to tracking"
                );
                return;
            }
        };

        let said_already = self.current_status == shown
            && matches!(shown, Pending | Confirmed | AssignedToDriver | PickedUp | Delivered | Cancelled);
        if !said_already {
            self.status_history.push(StatusEvent {
                status: shown.clone(),
                description: line,
                occurred_at: change.occurred_at,
                location,
            });
        }
        if self.current_status == Delivered && shown != Delivered {
            self.delivered_at = None;
        }
        self.current_status = shown;
        self.updated_at = Utc::now();
    }

    /// `shipment.confirmed`. Once announced, the status is order-intake's.
    pub fn confirm(&mut self) {
        if self.status_version == 0 {
            self.transition(TrackingStatus::Confirmed, "Shipment confirmed".into(), None);
        }
    }

    /// `shipment.cancelled`, which alone carries why.
    pub fn cancel(&mut self, reason: Option<String>) {
        let reason = reason.filter(|r| !r.is_empty()).map(|r| in_words(&r));
        if let (Some(reason), TrackingStatus::Cancelled) = (&reason, &self.current_status) {
            if let Some(line) = self.status_history.iter_mut().rev().find(|e| e.description == CANCELLED) {
                line.description = reason.clone();
            }
            return;
        }
        self.transition(
            TrackingStatus::Cancelled,
            reason.unwrap_or_else(|| "Cancelled by merchant".into()),
            None,
        );
    }

    /// A driver's pickup event, or the proof of pickup.
    pub fn picked_up(&mut self) {
        if self.status_version == 0 {
            let location = Some(self.origin_address.clone());
            self.transition(TrackingStatus::PickedUp, "Package picked up by driver".into(), location);
        }
    }

    /// The driver's completion event: the photo and who received it.
    pub fn delivery_completed(
        &mut self,
        pod_id: Option<Uuid>,
        recipient_name: Option<String>,
        delivered_at: Option<DateTime<Utc>>,
    ) {
        if self.status_version == 0 {
            self.mark_delivered(
                pod_id.unwrap_or_else(Uuid::nil),
                recipient_name.unwrap_or_else(|| "Recipient".into()),
                delivered_at.unwrap_or_else(Utc::now),
            );
            return;
        }
        self.pod_id = pod_id.or(self.pod_id);
        self.delivered_at = delivered_at.or(self.delivered_at);
        if let Some(name) = recipient_name.filter(|n| !n.is_empty()) {
            if let Some(line) = self.status_history.iter_mut().rev().find(|e| e.description == DELIVERED) {
                line.description = delivered_to(&name);
            }
            self.recipient_name = Some(name);
        }
    }

    /// The driver left the job before finishing it. Their name, number and
    /// position come off the record, so the customer is not shown — or put
    /// through to — someone who has gone, and the shipment waits for the next.
    pub fn unassign_driver(&mut self) {
        self.driver_id = None;
        self.driver_name = None;
        self.driver_phone = None;
        self.driver_position = None;
        self.estimated_delivery = None;
        self.transition(
            TrackingStatus::Confirmed,
            "Your driver changed — finding you a new one".into(),
            None,
        );
    }

    pub fn assign_driver(
        &mut self,
        driver_id: Uuid,
        driver_name: String,
        driver_phone: String,
        estimated_delivery: Option<DateTime<Utc>>,
    ) {
        self.driver_id = Some(driver_id);
        self.driver_name = Some(driver_name);
        self.driver_phone = Some(driver_phone);
        self.estimated_delivery = estimated_delivery;
        let may_move = self.status_version == 0
            || matches!(self.current_status, TrackingStatus::Pending | TrackingStatus::Confirmed);
        if may_move {
            self.transition(
                TrackingStatus::AssignedToDriver,
                "Driver assigned to your shipment".into(),
                None,
            );
        }
    }

    pub fn mark_delivered(&mut self, pod_id: Uuid, recipient_name: String, delivered_at: DateTime<Utc>) {
        self.pod_id = Some(pod_id);
        self.delivered_at = Some(delivered_at);
        let description = format!("Package delivered. Received by: {}", recipient_name);
        self.recipient_name = Some(recipient_name);
        self.transition(
            TrackingStatus::Delivered,
            description,
            None,
        );
    }

    pub fn mark_failed(
        &mut self,
        reason: String,
        attempt_number: u32,
        next_attempt_at: Option<DateTime<Utc>>,
    ) {
        let reason = Some(reason).filter(|r| !r.is_empty()).map(|r| in_words(&r));
        if self.status_version == 0 {
            self.attempt_number = attempt_number as u8;
            self.next_attempt_at = next_attempt_at;
            self.transition(
                TrackingStatus::DeliveryFailed,
                attempt_line(self.attempt_number, reason.as_deref()),
                None,
            );
            return;
        }

        // The driver's event has no date as a rule; a customer's chosen one stays.
        self.next_attempt_at = next_attempt_at.or(self.next_attempt_at);
        let Some(reason) = reason else { return };
        // A redelivery must not leave the reason waiting for the next attempt.
        let repeat = self.status_history.last().is_some_and(|e| {
            e.description.starts_with(ATTEMPT) && e.description.ends_with(&format!(": {reason}"))
        });
        if repeat {
            return;
        }
        // Once the parcel is out again, the reason is about the attempt still to be announced.
        let failed_now = matches!(
            self.current_status,
            TrackingStatus::DeliveryAttempted | TrackingStatus::DeliveryFailed
        );
        let unexplained = self
            .status_history
            .iter_mut()
            .rev()
            .find(|e| e.description.starts_with(ATTEMPT))
            .filter(|e| failed_now && !e.description.contains(": "));
        match unexplained {
            Some(line) => line.description = format!("{}: {reason}", line.description),
            None => self.failure_reason = Some(reason),
        }
    }

    pub fn update_driver_position(&mut self, lat: f64, lng: f64) {
        self.driver_position = Some(DriverPosition { lat, lng, updated_at: Utc::now() });
        self.updated_at = Utc::now();
    }
}

const ATTEMPT: &str = "Delivery attempt";
const DELIVERED: &str = "Package delivered";
const CANCELLED: &str = "Cancelled";

fn delivered_to(name: &str) -> String {
    format!("{DELIVERED}. Received by: {name}")
}

fn attempt_line(number: u8, reason: Option<&str>) -> String {
    let mut line = ATTEMPT.to_owned();
    if number > 0 {
        line = format!("{line} #{number}");
    }
    line.push_str(" failed");
    if let Some(reason) = reason {
        line = format!("{line}: {reason}");
    }
    line
}

/// `CUSTOMER_ABSENT` reads "customer absent". Text somebody wrote is left alone.
fn in_words(reason: &str) -> String {
    let is_code = !reason.contains(' ')
        && (reason.contains('_') || !reason.chars().any(char::is_lowercase));
    if is_code {
        reason.replace('_', " ").to_lowercase()
    } else {
        reason.to_owned()
    }
}
