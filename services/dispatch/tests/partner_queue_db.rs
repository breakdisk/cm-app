//! A queue row owned by a store job is picked by no automatic path, and a
//! store's riders are offered no platform work. Real database.

mod support;

use std::sync::Arc;

use chrono::Utc;
use rdkafka::mocking::MockCluster;
use uuid::Uuid;

use logisticos_dispatch::application::commands::QuickDispatchCommand;
use logisticos_dispatch::application::services::DriverAssignmentService;
use logisticos_dispatch::domain::repositories::DriverAvailabilityRepository;
use logisticos_dispatch::infrastructure::db::cancel_repo::{CancelOutcome, ReleaseCause};
use logisticos_dispatch::infrastructure::db::{
    DispatchQueueRepository, HoldOutcome, PgDispatchQueueRepository, PgDriverAssignmentRepository,
    PgDriverAvailabilityRepository, PgRouteRepository, RescheduleOutcome,
};
use logisticos_dispatch::infrastructure::messaging::hub_dispatch_consumer::handle_hub_dispatch;
use logisticos_events::envelope::Event;
use logisticos_events::payloads::HubDispatchRequested;
use logisticos_events::producer::KafkaProducer;
use logisticos_types::{Coordinates, TenantId};
use support::*;

async fn rider(pool: &sqlx::PgPool, tenant: Uuid, carrier: Option<Uuid>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status, carrier_id, is_active)
         VALUES ($1, $1, $2, 'R', '', '', 'available', $3, true)",
    )
    .bind(id)
    .bind(tenant)
    .bind(carrier)
    .execute(pool)
    .await
    .expect("driver");
    id
}

async fn store(pool: &sqlx::PgPool, tenant: Uuid, carrier: Uuid) {
    sqlx::query(
        "INSERT INTO dispatch.store_projection
            (carrier_id, tenant_id, name, status, lat, lng, daily_capacity, max_weight_g, version, updated_at)
         VALUES ($1, $2, 's', 'active', 14.5, 121.0, 10, 0, 1, NOW())",
    )
    .bind(carrier)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("store");
}

#[tokio::test]
async fn no_automatic_path_takes_a_store_owned_row() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let (tenant, shipment) = (Uuid::new_v4(), Uuid::new_v4());
    queue_row(&s.pool, tenant, shipment, "partner_fulfilment").await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET dest_lat = 14.5, dest_lng = 121.0")
        .execute(&s.pool)
        .await
        .expect("coords");
    rider(&s.pool, tenant, None).await;

    let repo = Arc::new(PgDispatchQueueRepository::new(s.pool.clone()));
    let cluster = MockCluster::new(1).expect("mock");
    let kafka = Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"));
    let dispatch = DriverAssignmentService::new(
        Arc::new(PgRouteRepository::new(s.pool.clone())),
        Arc::new(PgDriverAssignmentRepository::new(s.pool.clone())),
        Arc::new(PgDriverAvailabilityRepository::new(s.pool.clone())),
        kafka.clone(),
        None,
        repo.clone(),
    );

    assert!(repo.list_all_pending().await.expect("sweep").is_empty());
    assert!(repo.list_pending(tenant).await.expect("available").is_empty());
    assert!(!repo.claim_for_dispatch(shipment).await.expect("claim"));
    repo.reset_to_pending(shipment).await.expect("requeue");
    assert_eq!(
        repo.cancel_dispatch(shipment, tenant, ReleaseCause::Ops).await.expect("cancel dispatch"),
        CancelOutcome::NotDispatched
    );
    assert!(repo.mark_dispatched(shipment).await.is_err());
    assert_eq!(
        repo.place_marketplace_hold(tenant, shipment, Uuid::new_v4()).await.expect("hold"),
        HoldOutcome::AlreadyDispatched
    );
    let out = repo
        .requeue_rescheduled(tenant, Uuid::new_v4(), Utc::now(), shipment, Utc::now())
        .await
        .expect("reschedule");
    assert_eq!(out, RescheduleOutcome::WithStore);
    let cmd = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: None };
    assert!(dispatch.quick_dispatch(TenantId::from_uuid(tenant), cmd).await.is_err());

    let request = HubDispatchRequested {
        shipment_id: shipment,
        tenant_id: tenant,
        hub_id: Uuid::new_v4(),
        destination_zone: "Z".into(),
        auto_fallback_window_mins: 30,
        service_level: "standard".into(),
        sla_hours: 24,
        total_cost_cents: 0,
        fallback_carrier_id: Some(Uuid::new_v4()),
        requested_at: Utc::now().to_rfc3339(),
    };
    let event = serde_json::to_value(Event::new("hub-ops", "x", tenant, request)).expect("event");
    handle_hub_dispatch(event, &repo, &dispatch, &kafka).await.expect("ignored");

    assert_eq!(queue_state(&s.pool, shipment).await.0, "partner_fulfilment");
    let answered: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.handled_hub_dispatches")
        .fetch_one(&s.pool)
        .await
        .expect("count");
    assert_eq!(answered, 0, "no driver and no carrier booked");
    s.drop_db().await;
}

#[tokio::test]
async fn store_riders_are_not_candidates_for_platform_work() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let tenant = Uuid::new_v4();
    let (store_carrier, courier_carrier) = (Uuid::new_v4(), Uuid::new_v4());
    store(&s.pool, tenant, store_carrier).await;
    let own = rider(&s.pool, tenant, None).await;
    let carriers = rider(&s.pool, tenant, Some(courier_carrier)).await;
    rider(&s.pool, tenant, Some(store_carrier)).await;

    let repo = PgDriverAvailabilityRepository::new(s.pool.clone());
    let mut found: Vec<Uuid> = repo
        .find_available_near(&TenantId::from_uuid(tenant), Coordinates { lat: 14.5, lng: 121.0 }, 10.0)
        .await
        .expect("candidates")
        .into_iter()
        .map(|d| d.driver_id.inner())
        .collect();
    let mut expected = vec![own, carriers];
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    s.drop_db().await;
}
