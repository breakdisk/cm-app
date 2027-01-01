//! A partner's services against a real database. Needs carrier's migrations
//! applied; skipped locally without DATABASE_URL, fatal in CI.

use chrono::{DateTime, Duration, Utc};
use logisticos_carrier::domain::entities::{Carrier, SlaCommitment};
use logisticos_carrier::domain::partner_services::{
    Closed, Country, Details, Move, PartnerService, Proof, Service, Status,
};
use logisticos_carrier::domain::repositories::CarrierRepository;
use logisticos_carrier::infrastructure::db::{
    PartnerServiceRepository, PgCarrierRepository, PgPartnerServiceRepository,
};
use logisticos_types::TenantId;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect"))
}

/// A new carrier of the tenant.
async fn partner(pool: &PgPool, tenant: Uuid) -> Uuid {
    let tag = Uuid::new_v4().simple().to_string();
    let carrier = Carrier::new(
        TenantId::from_uuid(tenant), "Partner".into(), tag.clone(), format!("{tag}@partner.test"),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    );
    PgCarrierRepository::new(pool.clone()).save(&carrier).await.expect("carrier");
    carrier.id.inner()
}

/// Whole seconds: the database keeps no finer than microseconds.
fn now() -> DateTime<Utc> { "2027-01-10T08:00:00Z".parse().expect("time") }

async fn make_microhub(pool: &PgPool, tenant: Uuid, carrier: Uuid) {
    sqlx::query(
        "INSERT INTO carrier.store_partner_profiles (carrier_id, tenant_id, origin_product, origin_ref,
            status, lat, lng, daily_capacity, max_weight_g, idempotency_key, request_hash, created_by)
         VALUES ($1, $2, 'test', $1, 'active', 0, 0, 1, 1, $3, 'x', $1)",
    )
    .bind(carrier)
    .bind(tenant)
    .bind(carrier.to_string())
    .execute(pool)
    .await
    .expect("profile");
}

/// Rows and history entries stored for a carrier, whatever the tenant.
async fn stored(pool: &PgPool, carrier: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM carrier.partner_services WHERE carrier_id = $1),
                (SELECT count(*) FROM carrier.partner_service_events WHERE carrier_id = $1)",
    )
    .bind(carrier)
    .fetch_one(pool)
    .await
    .expect("count")
}

fn application(tenant: Uuid, carrier: Uuid, by: Uuid) -> PartnerService {
    let details = Details { country: Some(Country::Uae), cities: vec!["Dubai".into()], ..Details::default() };
    PartnerService::new(tenant, carrier, Service::Pickup)
        .apply(Move::Save { details, submit: true }, by, now())
        .expect("apply")
}

#[tokio::test]
async fn a_save_with_an_old_version_writes_nothing() {
    let Some(pool) = pool().await else { return };
    let (tenant, by) = (Uuid::new_v4(), Uuid::new_v4());
    let carrier = partner(&pool, tenant).await;
    let repo = PgPartnerServiceRepository::new(pool);
    let first = application(tenant, carrier, by);
    assert!(repo.save(&first, 0, "submitted", by).await.expect("save"));

    let sent_back = first.apply(Move::SendBack { reason: "Which city?".into() }, by, now()).expect("move");
    assert!(!repo.save(&sent_back, 0, "sent_back", by).await.expect("a second first save"));
    assert!(!repo.save(&sent_back, 2, "sent_back", by).await.expect("wrong version"));

    let facts = repo.facts(tenant, Some(carrier)).await.expect("facts");
    let read = &facts[0].services[0];
    assert_eq!((read.status, read.version, &read.details), (Status::Submitted, 1, &first.details));
    assert_eq!(repo.events(tenant, carrier, Service::Pickup).await.expect("events").len(), 1);

    assert!(repo.save(&sent_back, 1, "sent_back", by).await.expect("save"));
    let read = repo.facts(tenant, Some(carrier)).await.expect("facts").remove(0).services.remove(0);
    assert_eq!((read.status, read.version, read.reason.as_deref()), (Status::SentBack, 2, Some("Which city?")));

    let events = repo.events(tenant, carrier, Service::Pickup).await.expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!((events[1].action.as_str(), events[1].version, events[1].actor_id), ("sent_back", 2, by));
    assert_eq!(events[1].reason.as_deref(), Some("Which city?"));
    assert_eq!(events[1].before.as_ref(), Some(&events[0].after));
    assert_eq!(events[0].before, None);
}

#[tokio::test]
async fn history_cannot_be_changed() {
    let Some(pool) = pool().await else { return };
    let (tenant, by) = (Uuid::new_v4(), Uuid::new_v4());
    let carrier = partner(&pool, tenant).await;
    let repo = PgPartnerServiceRepository::new(pool.clone());
    assert!(repo.save(&application(tenant, carrier, by), 0, "submitted", by).await.expect("save"));

    for change in [
        "UPDATE carrier.partner_service_events SET reason = 'x' WHERE carrier_id = $1",
        "DELETE FROM carrier.partner_service_events WHERE carrier_id = $1",
    ] {
        let err = sqlx::query(change).bind(carrier).execute(&pool).await.expect_err(change);
        assert!(err.to_string().contains("append-only"), "{err}");
    }
}

#[tokio::test]
async fn a_microhub_has_no_facts() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let carrier = partner(&pool, tenant).await;
    make_microhub(&pool, tenant, carrier).await;

    let repo = PgPartnerServiceRepository::new(pool);
    assert!(repo.facts(tenant, Some(carrier)).await.expect("facts").is_empty());
    assert!(repo.facts(tenant, None).await.expect("facts").is_empty());
}

#[tokio::test]
async fn a_first_save_needs_a_partner_of_the_company() {
    let Some(pool) = pool().await else { return };
    let (tenant, other, by) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (hub, carrier) = (partner(&pool, tenant).await, partner(&pool, tenant).await);
    make_microhub(&pool, tenant, hub).await;
    let repo = PgPartnerServiceRepository::new(pool.clone());

    assert!(!repo.save(&application(tenant, hub, by), 0, "submitted", by).await.expect("a MicroHub"));
    assert!(!repo.save(&application(other, carrier, by), 0, "submitted", by).await.expect("not theirs"));
    assert_eq!((stored(&pool, hub).await, stored(&pool, carrier).await), ((0, 0), (0, 0)));

    // The wrong company's try does not stand in the partner's way.
    assert!(repo.save(&application(tenant, carrier, by), 0, "submitted", by).await.expect("save"));
}

#[tokio::test]
async fn a_microhub_has_no_history() {
    let Some(pool) = pool().await else { return };
    let (tenant, by) = (Uuid::new_v4(), Uuid::new_v4());
    let carrier = partner(&pool, tenant).await;
    let repo = PgPartnerServiceRepository::new(pool.clone());
    assert!(repo.save(&application(tenant, carrier, by), 0, "submitted", by).await.expect("save"));
    make_microhub(&pool, tenant, carrier).await;
    assert!(repo.events(tenant, carrier, Service::Pickup).await.expect("events").is_empty());
}

#[tokio::test]
async fn a_history_entry_has_a_reason_only_when_the_move_brought_one() {
    let Some(pool) = pool().await else { return };
    let (tenant, by) = (Uuid::new_v4(), Uuid::new_v4());
    let carrier = partner(&pool, tenant).await;
    let repo = PgPartnerServiceRepository::new(pool);
    let later = |hours| now() + Duration::hours(hours);
    let read = || async { repo.facts(tenant, Some(carrier)).await.expect("facts").remove(0).services.remove(0) };
    let proof = vec![Proof { code: "UAE_PARTNER_TRADE_LICENSE".into(), document_id: Uuid::new_v4(), expiry_date: None }];

    let first = application(tenant, carrier, by);
    assert!(repo.save(&first, 0, "submitted", by).await.expect("save"));
    let change = Move::Save { details: first.details.clone(), submit: true };
    let send_back = || Move::SendBack { reason: "Which city?".into() };
    for (action, m, at) in [
        ("approved", Move::Approve { proof }, 1),
        ("submitted", change.clone(), 2),
        ("sent_back", send_back(), 3),
        ("paused", Move::Pause, 4),
        ("resumed", Move::Resume, 5),
        ("submitted", change, 6),
        ("sent_back", send_back(), 7),
        // The same words again, in a new decision.
        ("stopped", Move::Stop { reason: "Which city?".into() }, 8),
    ] {
        let current = read().await;
        let next = current.apply(m, by, later(at)).expect(action);
        assert!(repo.save(&next, current.version, action, by).await.expect(action));
    }

    let events = repo.events(tenant, carrier, Service::Pickup).await.expect("events");
    let reasons: Vec<_> = events.iter().map(|e| (e.action.as_str(), e.reason.as_deref())).collect();
    let why = Some("Which city?");
    assert_eq!(reasons, [
        ("submitted", None), ("approved", None), ("submitted", None), ("sent_back", why),
        ("paused", None), ("resumed", None), ("submitted", None), ("sent_back", why), ("stopped", why),
    ]);
}

#[tokio::test]
async fn another_company_sees_nothing() {
    let Some(pool) = pool().await else { return };
    let (tenant, other, by) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let carrier = partner(&pool, tenant).await;
    let repo = PgPartnerServiceRepository::new(pool);
    let first = application(tenant, carrier, by);
    assert!(repo.save(&first, 0, "submitted", by).await.expect("save"));

    assert_eq!(repo.facts(tenant, None).await.expect("facts").len(), 1);
    assert!(repo.facts(other, None).await.expect("facts").is_empty());
    assert!(repo.facts(other, Some(carrier)).await.expect("facts").is_empty());
    assert!(repo.events(other, carrier, Service::Pickup).await.expect("events").is_empty());

    let mut theirs = first.clone();
    theirs.tenant_id = other;
    theirs.version = 2;
    assert!(!repo.save(&theirs, 1, "submitted", by).await.expect("save"));
}

#[tokio::test]
async fn proof_rules_follow_the_service_and_the_country() {
    let Some(pool) = pool().await else { return };
    let repo = PgPartnerServiceRepository::new(pool);
    let codes = |service, country| {
        let repo = &repo;
        async move {
            let rules = repo.proof_rules(service, country).await.expect("rules");
            rules.into_iter().map(|r| (r.code, r.needs_end_date)).collect::<Vec<_>>()
        }
    };
    let rule = |code: &str, end: bool| (code.to_owned(), end);

    assert_eq!(codes(Service::BalikbayanBox, Country::Uae).await, [rule("UAE_PARTNER_TRADE_LICENSE", true)]);
    assert_eq!(codes(Service::BalikbayanBox, Country::Ph).await, [
        rule("PH_PARTNER_BUSINESS_REGISTRATION", false),
        rule("PH_PARTNER_FORWARDER_ACCREDITATION", true),
    ]);
    assert_eq!(codes(Service::Pickup, Country::Uae).await, [
        rule("UAE_PARTNER_GOODS_INSURANCE", true),
        rule("UAE_PARTNER_TRADE_LICENSE", true),
    ]);
    assert_eq!(codes(Service::LastMile, Country::Ph).await, [
        rule("PH_PARTNER_BUSINESS_REGISTRATION", false),
        rule("PH_PARTNER_GOODS_INSURANCE", true),
    ]);
    assert_eq!(codes(Service::Freight, Country::Uae).await, [
        rule("UAE_PARTNER_GOODS_INSURANCE", true),
        rule("UAE_PARTNER_TRADE_LICENSE", true),
        rule("UAE_PARTNER_TRANSPORT_LICENSE", true),
    ]);
    assert!(codes(Service::Hub, Country::Ph).await.is_empty());
}

#[tokio::test]
async fn partners_working_before_the_release_are_carried_over() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let (boxes, trucks) = (partner(&pool, tenant).await, partner(&pool, tenant).await);
    let (recent, long_ago) = (partner(&pool, tenant).await, partner(&pool, tenant).await);
    let (many, hub) = (partner(&pool, tenant).await, partner(&pool, tenant).await);
    make_microhub(&pool, tenant, hub).await;

    for (carrier, version) in [(boxes, 1), (many, 1), (many, 2)] {
        sqlx::query(
            "INSERT INTO carrier.box_rate_cards (id, tenant_id, carrier_id, version, rates, created_by)
             VALUES (gen_random_uuid(), $1, $2, $3, '{}', $2)",
        )
        .bind(tenant).bind(carrier).bind(version).execute(&pool).await.expect("card");
    }
    // `trucks` has only a listing that has ended.
    for (carrier, status) in [(trucks, "expired"), (many, "active"), (many, "paused")] {
        sqlx::query(
            "INSERT INTO carrier.vehicle_listings
                (tenant_id, carrier_id, vehicle_plate, size_class, idle_from, idle_until, status)
             VALUES ($1, $2, 'TEST', 'van', now(), now(), $3)",
        )
        .bind(tenant).bind(carrier).bind(status).execute(&pool).await.expect("listing");
    }
    for (carrier, days) in [(recent, 10), (long_ago, 200), (hub, 10), (many, 10), (many, 20)] {
        sqlx::query(
            "INSERT INTO carrier.sla_records (tenant_id, carrier_id, shipment_id, zone, promised_by, created_at)
             VALUES ($1, $2, gen_random_uuid(), 'north', now(), now() - make_interval(days => $3))",
        )
        .bind(tenant).bind(carrier).bind(days).execute(&pool).await.expect("sla");
    }

    let migration = include_str!("../migrations/0012_partner_services.sql");
    let carry_over = &migration[migration.find("WITH working").expect("carry-over")..];
    sqlx::query(carry_over).execute(&pool).await.expect("carry over");
    sqlx::query(carry_over).execute(&pool).await.expect("and again");

    assert_eq!(stored(&pool, hub).await, (0, 0), "a MicroHub is not carried over");
    assert_eq!(stored(&pool, many).await, (4, 4), "one row and one entry per service");

    let repo = PgPartnerServiceRepository::new(pool);
    let facts = repo.facts(tenant, None).await.expect("facts");
    let of = |id: Uuid| facts.iter().find(|f| f.carrier_id == id).expect("partner");
    let services = |id: Uuid| of(id).services.iter().map(|s| s.service).collect::<Vec<_>>();
    assert_eq!(services(boxes), [Service::BalikbayanBox, Service::Pickup]);
    assert_eq!(services(trucks), [Service::Freight]);
    assert_eq!(services(recent), [Service::LastMile]);
    assert_eq!(services(many), [Service::BalikbayanBox, Service::Freight, Service::LastMile, Service::Pickup]);
    assert!(services(long_ago).is_empty());

    for s in facts.iter().flat_map(|f| &f.services) {
        assert_eq!((s.status, s.carried_over, s.version, s.valid_until), (Status::Approved, true, 1, None));
        let events = repo.events(tenant, s.carrier_id, s.service).await.expect("events");
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].action.as_str(), events[0].actor_id), ("carried_over", Uuid::nil()));
        // The same shape as the entries `save` writes.
        assert_eq!(events[0].after, serde_json::to_value(s).expect("json"));
    }

    // A new carrier is not active; once it is, the carried-over box is open.
    assert!(of(boxes).has_price_card && !of(trucks).has_price_card);
    let mut open = of(boxes).clone();
    assert_eq!(open.check(Service::BalikbayanBox, now()), Err(Closed::PartnerNotActive));
    open.active = true;
    assert_eq!(open.check(Service::BalikbayanBox, now()), Ok(()));
}
