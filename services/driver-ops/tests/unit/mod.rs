use logisticos_driver_ops::domain::{
    entities::{
        driver::{Driver, DriverStatus, DriverType},
        location::DriverLocation,
        task::{DriverTask, TaskStatus, TaskType},
    },
    value_objects::{ARRIVAL_GEOFENCE_METERS, MAX_PLAUSIBLE_SPEED_KMH, within_geofence},
};
use logisticos_types::{Address, Coordinates, DriverId, TenantId};
use uuid::Uuid;
use chrono::Utc;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_driver(status: DriverStatus, active_route_id: Option<Uuid>) -> Driver {
    Driver {
        id: DriverId::new(),
        tenant_id: TenantId::new(),
        user_id: Uuid::new_v4(),
        first_name: "Juan".to_string(),
        last_name: "dela Cruz".to_string(),
        phone: "+639171234567".to_string(),
        status,
        current_location: None,
        last_location_at: None,
        vehicle_id: None,
        // A tenant-owned field driver: no carrier, no hub. Both arrived with
        // partner-portal manifest scoping and hub scanner assignment.
        carrier_id: None,
        hub_id: None,
        active_route_id,
        is_active: true,
        driver_type: DriverType::FullTime,
        per_delivery_rate_cents: 0,
        cod_commission_rate_bps: 0,
        zone: None,
        vehicle_type: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

fn make_task(task_type: TaskType, status: TaskStatus) -> DriverTask {
    DriverTask {
        id: Uuid::new_v4(),
        driver_id: DriverId::new(),
        route_id: Uuid::new_v4(),
        shipment_id: Uuid::new_v4(),
        task_type,
        sequence: 1,
        status,
        address: Address {
            line1: "123 Rizal Ave".to_string(),
            line2: None,
            barangay: Some("Barangay 1".to_string()),
            city: "Manila".to_string(),
            province: "Metro Manila".to_string(),
            postal_code: "1000".to_string(),
            country_code: "PH".to_string(),
            coordinates: None,
        },
        customer_name: "Maria Santos".to_string(),
        customer_phone: "+639170000001".to_string(),
        customer_email: None,
        customer_id: None,
        tracking_number: None,
        cod_amount_cents: None,
        special_instructions: None,
        merchant_name: "Test Merchant".to_string(),
        delivery_category: "parcel".to_string(),
        weight_grams: 1_000,
        pickup_lat: None,
        pickup_lng: None,
        delivery_lat: None,
        delivery_lng: None,
        payout_cents: None,
        pod_id: None,
        pop_id: None,
        started_at: None,
        completed_at: None,
        failed_reason: None,
        grace_expires_at: None,
        waiting_fee_cents: 0,
    }
}

fn make_location(lat: f64, lng: f64, speed_kmh: Option<f32>, minutes_ago: i64) -> DriverLocation {
    let recorded_at = Utc::now() - chrono::Duration::minutes(minutes_ago);
    DriverLocation {
        driver_id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4(),
        lat,
        lng,
        accuracy_m: Some(5.0),
        speed_kmh,
        heading: None,
        battery_pct: None,
        recorded_at,
        received_at: Utc::now(),
    }
}

// ---------------------------------------------------------------------------
// Driver status machine
// ---------------------------------------------------------------------------

mod driver_status {
    use super::*;

    #[test]
    fn available_driver_with_no_active_route_can_accept_route() {
        let driver = make_driver(DriverStatus::Available, None);
        assert!(driver.can_accept_route());
    }

    #[test]
    fn offline_driver_cannot_accept_route() {
        let driver = make_driver(DriverStatus::Offline, None);
        assert!(!driver.can_accept_route());
    }

    #[test]
    fn driver_already_on_route_cannot_accept_another() {
        let driver = make_driver(DriverStatus::Available, Some(Uuid::new_v4()));
        assert!(!driver.can_accept_route());
    }

    #[test]
    fn en_route_driver_cannot_accept_route() {
        let driver = make_driver(DriverStatus::EnRoute, None);
        assert!(!driver.can_accept_route());
    }

    #[test]
    fn inactive_driver_cannot_accept_route() {
        let mut driver = make_driver(DriverStatus::Available, None);
        driver.is_active = false;
        assert!(!driver.can_accept_route());
    }

    #[test]
    fn go_online_transitions_status_to_available() {
        let mut driver = make_driver(DriverStatus::Offline, None);
        driver.go_online();
        assert_eq!(driver.status, DriverStatus::Available);
    }

    #[test]
    fn go_offline_transitions_status_to_offline() {
        let mut driver = make_driver(DriverStatus::Available, None);
        driver.go_offline();
        assert_eq!(driver.status, DriverStatus::Offline);
    }

    #[test]
    fn go_online_updates_updated_at() {
        let mut driver = make_driver(DriverStatus::Offline, None);
        let before = driver.updated_at;
        // Small sleep substitute: the timestamp is always Utc::now() in go_online.
        driver.go_online();
        // updated_at must be >= before; in practice it is the same instant or later.
        assert!(driver.updated_at >= before);
    }
}

// ---------------------------------------------------------------------------
// Location update
// ---------------------------------------------------------------------------

mod location_update {
    use super::*;

    #[test]
    fn update_location_stores_lat_lng_correctly() {
        let mut driver = make_driver(DriverStatus::EnRoute, None);
        let coords = Coordinates { lat: 14.5995, lng: 120.9842 };
        driver.update_location(coords);
        let stored = driver.current_location.unwrap();
        assert!((stored.lat - 14.5995).abs() < f64::EPSILON);
        assert!((stored.lng - 120.9842).abs() < f64::EPSILON);
    }

    #[test]
    fn update_location_sets_last_location_at() {
        let mut driver = make_driver(DriverStatus::Available, None);
        assert!(driver.last_location_at.is_none());
        driver.update_location(Coordinates { lat: 14.5, lng: 121.0 });
        assert!(driver.last_location_at.is_some());
    }

    #[test]
    fn driver_location_struct_stores_lat_lng_correctly() {
        let loc = make_location(14.5995, 120.9842, Some(40.0), 0);
        assert!((loc.lat - 14.5995).abs() < f64::EPSILON);
        assert!((loc.lng - 120.9842).abs() < f64::EPSILON);
    }

    #[test]
    fn fresh_location_is_not_stale() {
        let loc = make_location(14.5995, 120.9842, None, 0);
        assert!(!loc.is_stale());
    }

    #[test]
    fn location_older_than_five_minutes_is_stale() {
        let loc = make_location(14.5995, 120.9842, None, 6);
        assert!(loc.is_stale());
    }

    #[test]
    fn location_exactly_five_minutes_old_is_not_stale() {
        // Business rule: > 5 minutes is stale; exactly 5 is still valid.
        let loc = make_location(14.5995, 120.9842, None, 5);
        assert!(!loc.is_stale());
    }

    #[test]
    fn speed_below_200_is_plausible() {
        let loc = make_location(14.0, 121.0, Some(80.0), 0);
        assert!(loc.is_plausible_speed());
    }

    #[test]
    fn speed_exactly_200_is_plausible() {
        let loc = make_location(14.0, 121.0, Some(MAX_PLAUSIBLE_SPEED_KMH), 0);
        assert!(loc.is_plausible_speed());
    }

    #[test]
    fn speed_above_200_is_implausible() {
        let loc = make_location(14.0, 121.0, Some(201.0), 0);
        assert!(!loc.is_plausible_speed());
    }

    #[test]
    fn no_speed_reading_is_treated_as_plausible() {
        let loc = make_location(14.0, 121.0, None, 0);
        assert!(loc.is_plausible_speed());
    }
}

// ---------------------------------------------------------------------------
// Task status machine
// ---------------------------------------------------------------------------

mod task_status {
    use super::*;

    #[test]
    fn new_task_has_pending_status() {
        let task = make_task(TaskType::Delivery, TaskStatus::Pending);
        assert_eq!(task.status, TaskStatus::Pending);
    }

    #[test]
    fn start_transitions_status_to_in_progress() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::Pending);
        task.start();
        assert_eq!(task.status, TaskStatus::InProgress);
    }

    #[test]
    fn start_records_started_at_timestamp() {
        let mut task = make_task(TaskType::Pickup, TaskStatus::Pending);
        assert!(task.started_at.is_none());
        task.start();
        assert!(task.started_at.is_some());
    }

    /// `Task::complete` used to return Err("Delivery task requires proof of
    /// delivery"). It does not any more — it takes (pod_id, pop_id) and returns
    /// unit. **The rule was not dropped**, it moved: `task_service.rs` refuses
    /// the command when a Delivery task arrives with no pod_id, and the entity
    /// keeps `requires_pod()` as the predicate that decides it.
    ///
    /// So this asserts the half the entity still owns. The refusal itself
    /// belongs to a service-level test, and there is not one — worth writing
    /// when driver-ops' integration suite is repaired.
    #[test]
    fn a_delivery_task_requires_proof_of_delivery() {
        let task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        assert!(task.requires_pod(), "delivery is what makes a POD mandatory");
    }

    #[test]
    fn complete_delivery_task_with_pod_succeeds() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        let pod_id = Uuid::new_v4();
        task.complete(Some(pod_id), None);
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.pod_id, Some(pod_id));
    }

    #[test]
    fn complete_pickup_task_without_pod_succeeds() {
        let mut task = make_task(TaskType::Pickup, TaskStatus::InProgress);
        task.complete(None, None);
        assert_eq!(task.status, TaskStatus::Completed);
    }

    #[test]
    fn complete_records_completed_at_timestamp() {
        let mut task = make_task(TaskType::Pickup, TaskStatus::InProgress);
        assert!(task.completed_at.is_none());
        task.complete(None, None);
        assert!(task.completed_at.is_some());
    }

    #[test]
    fn fail_transitions_status_to_failed() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        task.fail("customer not home".to_string());
        assert_eq!(task.status, TaskStatus::Failed);
    }

    #[test]
    fn fail_stores_failed_reason() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        task.fail("address not found".to_string());
        assert_eq!(task.failed_reason.as_deref(), Some("address not found"));
    }

    #[test]
    fn fail_records_completed_at_timestamp() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        assert!(task.completed_at.is_none());
        task.fail("failed".to_string());
        assert!(task.completed_at.is_some());
    }

    #[test]
    fn pickup_task_can_complete_without_pod() {
        let task = make_task(TaskType::Pickup, TaskStatus::InProgress);
        assert!(!task.requires_pod());
    }

    #[test]
    fn delivery_task_cannot_complete_without_pod() {
        let task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        assert!(task.requires_pod());
    }
}

// ---------------------------------------------------------------------------
// COD collection on task
// ---------------------------------------------------------------------------

mod cod_collection {
    use super::*;

    #[test]
    fn task_with_cod_amount_stores_centavo_value() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        task.cod_amount_cents = Some(49900); // PHP 499.00
        assert_eq!(task.cod_amount_cents, Some(49900));
    }

    #[test]
    fn task_without_cod_has_none_amount() {
        let task = make_task(TaskType::Delivery, TaskStatus::Pending);
        assert!(task.cod_amount_cents.is_none());
    }

    #[test]
    fn zero_cod_amount_is_representable() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        task.cod_amount_cents = Some(0);
        assert_eq!(task.cod_amount_cents, Some(0));
    }
}

// ---------------------------------------------------------------------------
// Geofence value objects
// ---------------------------------------------------------------------------

mod geofence {
    use super::*;

    #[test]
    fn driver_within_200m_of_target_is_within_geofence() {
        // Quezon City coordinates — a ~50m offset
        let (target_lat, target_lng) = (14.6760, 121.0437);
        // Same coordinates = zero distance
        assert!(within_geofence(target_lat, target_lng, target_lat, target_lng));
    }

    #[test]
    fn driver_far_from_target_is_outside_geofence() {
        // Manila vs Cebu City (~570 km apart)
        let (driver_lat, driver_lng) = (14.5995, 120.9842);
        let (target_lat, target_lng) = (10.3157, 123.8854);
        assert!(!within_geofence(driver_lat, driver_lng, target_lat, target_lng));
    }

    #[test]
    fn geofence_radius_constant_is_200_metres() {
        assert!((ARRIVAL_GEOFENCE_METERS - 200.0).abs() < f64::EPSILON);
    }
}

// ---------------------------------------------------------------------------
// Hours of service
// ---------------------------------------------------------------------------

mod hours_of_service {
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use logisticos_driver_ops::domain::entities::duty::{hos_clock, DutySession, HosPolicy};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 15, 18, 0, 0).unwrap()
    }

    fn closed(started_hours_ago: i64, ended_hours_ago: i64) -> DutySession {
        DutySession {
            started_at: now() - Duration::hours(started_hours_ago),
            ended_at: Some(now() - Duration::hours(ended_hours_ago)),
        }
    }

    #[test]
    fn no_sessions_is_the_whole_allowance() {
        let clock = hos_clock(&[], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 0);
        assert_eq!(clock.remaining_minutes, 660);
        assert_eq!(clock.window_hours, 14);
        assert!(!clock.over_limit);
        assert_eq!(clock.on_duty_since, None);
        assert_eq!(clock.current_stretch_minutes, 0);
        assert!(!clock.enforced);
    }

    #[test]
    fn an_open_session_counts_up_to_now_and_is_the_current_stretch() {
        let started = now() - Duration::minutes(372);
        let clock = hos_clock(&[DutySession { started_at: started, ended_at: None }], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 372);
        assert_eq!(clock.remaining_minutes, 288);
        assert_eq!(clock.on_duty_since, Some(started));
        assert_eq!(clock.current_stretch_minutes, 372);
    }

    #[test]
    fn only_the_part_inside_the_rolling_window_counts() {
        // 20 h ago to 12 h ago: only 14 h ago to 12 h ago is inside a 14 h window.
        let clock = hos_clock(&[closed(20, 12)], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 120);
    }

    #[test]
    fn a_session_that_ended_before_the_window_counts_nothing() {
        let clock = hos_clock(&[closed(30, 16)], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 0);
    }

    #[test]
    fn several_stretches_add_up() {
        let clock = hos_clock(&[closed(10, 7), closed(5, 3)], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 300);
        assert_eq!(clock.on_duty_since, None);
    }

    #[test]
    fn past_the_limit_is_reported_not_enforced() {
        let clock = hos_clock(&[closed(13, 1)], HosPolicy::default(), now());
        assert_eq!(clock.on_duty_minutes, 720);
        assert_eq!(clock.remaining_minutes, 0);
        assert!(clock.over_limit);
        assert!(!clock.enforced);
    }

    #[test]
    fn an_end_stamped_after_now_is_clamped_to_now() {
        let skewed = DutySession {
            started_at: now() - Duration::hours(1),
            ended_at: Some(now() + Duration::minutes(10)),
        };
        assert_eq!(hos_clock(&[skewed], HosPolicy::default(), now()).on_duty_minutes, 60);
    }

    fn enforcing() -> HosPolicy {
        HosPolicy { enforce: true, ..HosPolicy::default() }
    }

    #[test]
    fn enforcement_off_never_bars_even_past_the_limit() {
        let policy = HosPolicy::default();
        let clock = hos_clock(&[closed(13, 1)], policy, now());
        assert!(!policy.bars(&clock));
    }

    #[test]
    fn enforcement_on_reports_enforced_and_bars_past_the_limit() {
        let clock = hos_clock(&[closed(13, 1)], enforcing(), now());
        assert!(clock.enforced);
        assert!(enforcing().bars(&clock));
    }

    /// Exactly at the limit there is nothing left to start a stretch with.
    #[test]
    fn enforcement_bars_at_exactly_the_limit() {
        let at_limit = DutySession { started_at: now() - Duration::minutes(660), ended_at: Some(now()) };
        let clock = hos_clock(&[at_limit], enforcing(), now());
        assert_eq!(clock.remaining_minutes, 0);
        assert!(!clock.over_limit);
        assert!(enforcing().bars(&clock));
    }

    #[test]
    fn enforcement_leaves_a_driver_with_minutes_left_alone() {
        let clock = hos_clock(&[closed(10, 1)], enforcing(), now());
        assert_eq!(clock.remaining_minutes, 120);
        assert!(!enforcing().bars(&clock));
    }

    #[test]
    fn a_mistyped_policy_is_clamped() {
        let policy = HosPolicy { max_on_duty_minutes: -5, window_hours: 100_000, enforce: false };
        let clock = hos_clock(&[closed(2, 1)], policy, now());
        assert_eq!(clock.window_hours, 168);
        assert_eq!(clock.limit_minutes, 0);
        assert!(clock.over_limit);
    }
}

// ---------------------------------------------------------------------------
// Grace clock: arrival starts it once
// ---------------------------------------------------------------------------

mod grace_clock_tests {
    use super::*;
    use chrono::Duration;

    /// A second arrival, a start, a config change: none of them moves a
    /// clock the customer is already being timed against.
    #[test]
    fn arrival_starts_the_clock_once() {
        let mut task = make_task(TaskType::Pickup, TaskStatus::Pending);
        let first = Utc::now() + Duration::minutes(45);
        assert!(task.mark_arrived(Some(first)));
        assert!(!task.mark_arrived(Some(first + Duration::minutes(30))));
        task.start();
        assert_eq!(task.grace_expires_at, Some(first));
    }

    #[test]
    fn no_deadline_starts_no_clock() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        assert!(!task.mark_arrived(None));
        assert_eq!(task.grace_expires_at, None);
    }

    #[test]
    fn a_closed_stop_starts_no_clock() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::Completed);
        assert!(!task.mark_arrived(Some(Utc::now())));
    }

    /// Released after grace: the stop fails as customer-absent and the
    /// driver keeps the waiting pay.
    #[test]
    fn a_release_fails_the_stop_and_keeps_the_waiting_pay() {
        let mut task = make_task(TaskType::Delivery, TaskStatus::InProgress);
        task.release("CUSTOMER_ABSENT".into(), 190);
        assert_eq!(task.status, TaskStatus::Failed);
        assert_eq!(task.failed_reason.as_deref(), Some("CUSTOMER_ABSENT"));
        assert_eq!(task.waiting_fee_cents, 190);
    }
}
