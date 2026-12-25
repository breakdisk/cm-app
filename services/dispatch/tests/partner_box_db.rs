//! A box booked at a partner's rate: the queue keeps the partner, and only its
//! drivers are picked while the pickup is owed. Real database.

mod support;

use std::sync::Arc;

use rdkafka::mocking::MockCluster;
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::application::services::{DriverAssignmentService, OfferService};
use logisticos_dispatch::infrastructure::db::{
    DispatchQueueRepository, HomeRepo, PgDispatchQueueRepository, PgDriverAssignmentRepository,
    PgDriverAvailabilityRepository, PgRouteRepository, PgTaskOfferRepository,
};
use logisticos_dispatch::infrastructure::messaging::shipment_consumer::handle_shipment_created;
use logisticos_events::envelope::Event;
use logisticos_events::payloads::ShipmentCreated;
use logisticos_events::producer::KafkaProducer;
use logisticos_types::TenantId;
use support::*;

struct Env {
    pool: PgPool,
    repo: Arc<PgDispatchQueueRepository>,
    dispatch: DriverAssignmentService,
    offers: OfferService,
    home: HomeRepo,
    tenant: Uuid,
    _cluster: MockCluster<'static, rdkafka::producer::DefaultProducerContext>,
}

fn env(pool: &PgPool) -> Env {
    let cluster = MockCluster::new(1).expect("mock cluster");
    let kafka = Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"));
    let repo = Arc::new(PgDispatchQueueRepository::new(pool.clone()));
    let avail = Arc::new(PgDriverAvailabilityRepository::new(pool.clone()));
    let dispatch = DriverAssignmentService::new(
        Arc::new(PgRouteRepository::new(pool.clone())),
        Arc::new(PgDriverAssignmentRepository::new(pool.clone())),
        avail.clone(),
        kafka.clone(),
        None,
        repo.clone(),
    );
    let offers = OfferService::new(
        Arc::new(PgTaskOfferRepository::new(pool.clone())),
        repo.clone(),
        avail,
        kafka,
        None,
    );
    Env {
        pool: pool.clone(),
        repo,
        dispatch,
        offers,
        home: HomeRepo::new(pool.clone()),
        tenant: Uuid::new_v4(),
        _cluster: cluster,
    }
}

impl Env {
    async fn created(&self, shipment: Uuid, partner: Option<Uuid>) {
        let data: ShipmentCreated = serde_json::from_value(serde_json::json!({
            "shipment_id": shipment, "merchant_id": Uuid::new_v4(), "customer_id": Uuid::new_v4(),
            "customer_name": "c", "customer_phone": "p",
            "origin_address": "o", "origin_city": "o", "origin_lat": 25.2, "origin_lng": 55.3,
            "destination_address": "d", "destination_city": "m",
            "origin_country": "AE", "destination_country": "PH",
            "service_type": "balikbayan", "cod_amount_cents": null,
            "partner_carrier_id": partner,
        }))
        .expect("payload");
        let json = serde_json::to_value(Event::new("order-intake", "shipment.created", self.tenant, data))
            .expect("event");
        handle_shipment_created(json, &self.repo, &self.dispatch, &self.offers, false, &self.home)
            .await
            .expect("created");
    }

    /// An available gig driver at the pickup.
    async fn driver(&self, carrier: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO driver_ops.drivers
                (id, user_id, tenant_id, first_name, last_name, phone, status, carrier_id, driver_type, per_delivery_rate_cents)
             VALUES ($1, $1, $2, 'D', '', '', 'available', $3, 'part_time', 500)",
        )
        .bind(id)
        .bind(self.tenant)
        .bind(carrier)
        .execute(&self.pool)
        .await
        .expect("driver");
        id
    }

    async fn partner_of(&self, shipment: Uuid) -> Option<Uuid> {
        self.repo.find_by_shipment(shipment).await.expect("read").expect("row").partner_carrier_id
    }
}

#[tokio::test]
async fn the_partner_is_kept_through_redelivery() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let e = env(&s.pool);
    let (shipment, partner) = (Uuid::new_v4(), Uuid::new_v4());

    e.created(shipment, Some(partner)).await;
    e.created(shipment, None).await;
    e.created(shipment, Some(Uuid::new_v4())).await;

    assert_eq!(e.partner_of(shipment).await, Some(partner));
    for rows in [
        e.repo.list_pending(e.tenant).await.expect("pending"),
        e.repo.list_all_pending().await.expect("sweep"),
        e.repo.list_by_status(e.tenant, None).await.expect("all"),
    ] {
        assert_eq!(rows[0].partner_carrier_id, Some(partner));
    }
    s.drop_db().await;
}

#[tokio::test]
async fn only_the_partners_drivers_are_offered_or_assigned_the_pickup() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let e = env(&s.pool);
    let (shipment, partner) = (Uuid::new_v4(), Uuid::new_v4());
    e.driver(None).await;
    e.driver(Some(Uuid::new_v4())).await;
    e.created(shipment, Some(partner)).await;
    let tenant = || TenantId::from_uuid(e.tenant);

    let refused = e.offers.broadcast(tenant(), shipment).await.expect_err("nobody");
    assert!(refused.to_string().contains("chosen partner has no available driver"), "{refused}");
    let refused = e.dispatch.auto_dispatch(tenant(), shipment).await.expect_err("nobody");
    assert!(refused.to_string().contains("chosen partner has no available driver"), "{refused}");
    assert_eq!(queue_state(&s.pool, shipment).await.0, "pending");

    let theirs = e.driver(Some(partner)).await;
    let offer = e.offers.broadcast(tenant(), shipment).await.expect("offered");
    let candidates: Vec<Uuid> =
        sqlx::query_scalar("SELECT driver_id FROM dispatch.task_offer_candidates WHERE offer_id = $1")
            .bind(offer.id)
            .fetch_all(&s.pool)
            .await
            .expect("candidates");
    assert_eq!(candidates, vec![theirs]);
    s.drop_db().await;
}
