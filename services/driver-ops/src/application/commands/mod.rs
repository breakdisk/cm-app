use serde::{Deserialize, Serialize};
use uuid::Uuid;
use validator::Validate;
use crate::domain::entities::DriverType;

#[derive(Debug, Deserialize, Validate)]
pub struct RegisterDriverCommand {
    pub user_id: Uuid,
    #[validate(length(min = 1, max = 100))]
    pub first_name: String,
    #[validate(length(min = 1, max = 100))]
    pub last_name: String,
    #[validate(length(min = 7, max = 20))]
    pub phone: String,
    pub vehicle_id: Option<Uuid>,
    /// Partner portal passes its own carrier UUID on registration so the driver
    /// is immediately visible in that carrier's manifest.
    pub carrier_id: Option<Uuid>,
}

/// Partial-update command from the partner portal. Every field is optional;
/// only provided fields are written to the driver record.
#[derive(Debug, Deserialize, Validate)]
pub struct UpdateDriverCommand {
    #[validate(length(min = 1, max = 100))]
    pub first_name: Option<String>,
    #[validate(length(min = 1, max = 100))]
    pub last_name: Option<String>,
    #[validate(length(min = 7, max = 20))]
    pub phone: Option<String>,
    pub driver_type: Option<DriverType>,
    #[validate(range(min = 0, max = 1_000_000))]
    pub per_delivery_rate_cents: Option<i32>,
    #[validate(range(min = 0, max = 10_000))]
    pub cod_commission_rate_bps: Option<i32>,
    #[validate(length(max = 100))]
    pub zone: Option<String>,
    #[validate(length(max = 50))]
    pub vehicle_type: Option<String>,
    pub is_active: Option<bool>,
    /// Set to link (or unlink with null) a driver to a carrier for manifest scoping.
    pub carrier_id: Option<Uuid>,
    /// Set the driver's hub assignment. None = not sent (no change).
    pub hub_id: Option<Uuid>,
    /// Set true to explicitly clear the driver's hub assignment.
    pub remove_hub_id: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateLocationCommand {
    pub lat: f64,
    pub lng: f64,
    pub accuracy_m: Option<f32>,
    pub speed_kmh: Option<f32>,
    pub heading: Option<f32>,
    pub battery_pct: Option<u8>,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
}

/// GPS breadcrumbs the app kept while offline.
#[derive(Debug, Deserialize)]
pub struct BulkLocationCommand {
    pub locations: Vec<TrailPoint>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TrailPoint {
    pub lat: f64,
    pub lng: f64,
    pub accuracy_m: Option<f32>,
    pub speed_kmh: Option<f32>,
    pub heading: Option<f32>,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize)]
pub struct StartTaskCommand {
    pub task_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct CompleteTaskCommand {
    #[serde(default)]
    pub task_id: Uuid,
    pub pod_id: Option<Uuid>,       // Required for delivery tasks
    pub pop_id: Option<Uuid>,       // Required for pickup tasks
    pub cod_collected_cents: Option<i64>,
}

#[derive(Debug, Deserialize, Validate)]
pub struct FailTaskCommand {
    #[serde(default)]
    pub task_id: Uuid,
    #[validate(length(min = 3, max = 500))]
    pub reason: String,
    /// Where the driver stood when they confirmed. Both or neither.
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lng: Option<f64>,
    /// RFC 3339, the phone's clock at that moment. Any JSON is accepted, so
    /// that a bad value never blocks the report.
    #[serde(default)]
    pub device_timestamp: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct TaskSummary {
    pub task_id: Uuid,
    pub shipment_id: Uuid,
    pub sequence: u32,
    pub status: String,
    pub task_type: String,
    pub customer_name: String,
    pub customer_phone: String,
    pub address: String,
    pub tracking_number: Option<String>,
    pub cod_amount_cents: Option<i64>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    /// Merchant / sender display name — task-card header in the driver app.
    pub merchant_name: String,
    /// "food" | "parcel" | "grocery" | "medicine" | "heavy" | "large".
    pub delivery_category: String,
    /// Declared weight in grams (0 = unknown).
    pub weight_grams: i64,
    /// Full route ends so the app draws the pickup→delivery sketch on the card.
    pub pickup_lat: Option<f64>,
    pub pickup_lng: Option<f64>,
    pub delivery_lat: Option<f64>,
    pub delivery_lng: Option<f64>,
    /// Per-task payout in cents — populated ONLY for part-time (gig) drivers.
    /// `None` for full-time drivers: the app must not show a price to them.
    pub payout_cents: Option<i64>,
    /// Capture requirements derived from task_type — driver app uses these to
    /// decide which sections of POD/Pickup screens to render. Pickup always
    /// needs the parcel photo + AWB scan; delivery additionally needs a
    /// signature, plus OTP/COD as applicable.
    pub requires_photo: bool,
    pub requires_signature: bool,
    pub requires_otp: bool,
    /// When the driver arrived (task start), and when they may leave this
    /// stop for free. The app counts down to the second; it never sets either.
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub grace_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// `POST /v1/tasks/:id/leave`. The server decides whether this is a drop or
/// a release; the body only says why.
#[derive(Debug, Deserialize, Validate)]
pub struct LeaveTaskCommand {
    #[validate(length(min = 2, max = 64))]
    pub reason_code: String,
    #[serde(default)]
    #[validate(length(max = 500))]
    pub note: Option<String>,
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lng: Option<f64>,
}
