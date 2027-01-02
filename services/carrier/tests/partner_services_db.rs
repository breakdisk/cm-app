//! A partner's services against a real database. Needs carrier's migrations
//! applied; skipped locally without DATABASE_URL, fatal in CI.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use logisticos_carrier::application::services::proof_refresh::refresh;
use logisticos_carrier::application::services::service_gate::ServiceGate;
use logisticos_carrier::infrastructure::compliance_client::{PartnerDocument, PartnerDocuments};
use logisticos_carrier::domain::entities::{Carrier, SizeClass, SlaCommitment, VehicleListing};
use logisticos_carrier::domain::partner_services::{
    Closed, Country, Details, Mode, Move, PartnerService, Proof, Service, Status,
};
use logisticos_carrier::domain::repositories::{CarrierRepository, MarketplaceRepository};
use logisticos_carrier::infrastructure::db::partner_service_repo::{OpenWork, LIST_LIMIT};
use logisticos_carrier::infrastructure::db::{
    PartnerServiceRepository, PgCarrierRepository, PgMarketplaceRepository, PgPartnerServiceRepository,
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
async fn waiting_lists_applications_and_changes_oldest_first() {
    let Some(pool) = pool().await else { return };
    let (tenant, other, by) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (new, changed) = (partner(&pool, tenant).await, partner(&pool, tenant).await);
    let (hub, theirs) = (partner(&pool, tenant).await, partner(&pool, other).await);
    let repo = PgPartnerServiceRepository::new(pool.clone());
    let sent = |tenant, carrier, hours| {
        let mut s = application(tenant, carrier, by);
        s.submitted_at = Some(now() + Duration::hours(hours));
        s
    };
    assert!(repo.save(&sent(tenant, new, 2), 0, "submitted", by).await.expect("save"));
    assert!(repo.save(&sent(other, theirs, 0), 0, "submitted", by).await.expect("save"));
    assert!(repo.save(&sent(tenant, hub, 0), 0, "submitted", by).await.expect("save"));
    make_microhub(&pool, tenant, hub).await;

    // Approved without a change is not waiting; with one it is.
    let proof = vec![Proof { code: "UAE_PARTNER_TRADE_LICENSE".into(), document_id: Uuid::new_v4(), expiry_date: None }];
    let first = sent(tenant, changed, 0);
    assert!(repo.save(&first, 0, "submitted", by).await.expect("save"));
    let approved = first.apply(Move::Approve { proof }, by, now()).expect("approve");
    assert!(repo.save(&approved, 1, "approved", by).await.expect("save"));
    assert_eq!(repo.waiting(tenant).await.expect("waiting").1, 1);
    let change = Move::Save { details: approved.details.clone(), submit: true };
    let asked = approved.apply(change, by, now() + Duration::hours(1)).expect("change");
    assert!(repo.save(&asked, 2, "submitted", by).await.expect("save"));

    let (list, total) = repo.waiting(tenant).await.expect("waiting");
    assert_eq!(total, 2);
    let seen: Vec<_> = list.iter().map(|a| (a.carrier_id, a.service, a.is_change, a.submitted_at)).collect();
    assert_eq!(seen, [
        (changed, Service::Pickup, true, Some(now() + Duration::hours(1))),
        (new, Service::Pickup, false, Some(now() + Duration::hours(2))),
    ]);
    assert_eq!(list[0].carrier_name, "Partner");
}

#[tokio::test]
async fn waiting_is_cut_at_the_limit_and_counts_everything() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let carrier = partner(&pool, tenant).await;
    // Copies of one partner, each with a waiting application.
    sqlx::query(
        "WITH copies AS (
            INSERT INTO carrier.carriers
            SELECT (jsonb_populate_record(c, jsonb_build_object(
                        'id', gen_random_uuid(), 'code', gen_random_uuid(),
                        'contact_email', gen_random_uuid() || '@partner.test'))).*
              FROM carrier.carriers c, generate_series(1, $2) WHERE c.id = $1
            RETURNING id, tenant_id
        )
        INSERT INTO carrier.partner_services (tenant_id, carrier_id, service, status, version, submitted_at)
        SELECT tenant_id, id, 'freight', 'submitted', 1, now() FROM copies",
    )
    .bind(carrier)
    .bind(i32::try_from(LIST_LIMIT + 1).expect("small"))
    .execute(&pool)
    .await
    .expect("partners");

    let (list, total) = PgPartnerServiceRepository::new(pool).waiting(tenant).await.expect("waiting");
    assert_eq!((i64::try_from(list.len()).expect("small"), total), (LIST_LIMIT, LIST_LIMIT + 1));
}

/// A truck booking of the carrier, `age` minutes old.
async fn booking(pool: &PgPool, tenant: Uuid, carrier: Uuid, status: &str, age: i32) -> Uuid {
    sqlx::query_scalar(
        "WITH listing AS (
            INSERT INTO carrier.vehicle_listings
                (tenant_id, carrier_id, vehicle_plate, size_class, idle_from, idle_until)
            VALUES ($1, $2, 'TEST', 'van', now(), now()) RETURNING id
        )
        INSERT INTO carrier.marketplace_bookings
            (tenant_id, listing_id, carrier_id, shipment_id, awb, status, pickup_at, created_at)
        SELECT $1, id, $2, gen_random_uuid(), $3, $3, now(), now() - make_interval(mins => $4)
          FROM listing RETURNING id",
    )
    .bind(tenant)
    .bind(carrier)
    .bind(status)
    .bind(age)
    .fetch_one(pool)
    .await
    .expect("booking")
}

async fn parcel(pool: &PgPool, tenant: Uuid, carrier: Uuid, status: &str) {
    sqlx::query(
        "INSERT INTO carrier.sla_records (tenant_id, carrier_id, shipment_id, zone, promised_by, status)
         VALUES ($1, $2, gen_random_uuid(), 'north', now(), $3)",
    )
    .bind(tenant).bind(carrier).bind(status).execute(pool).await.expect("sla");
}

#[tokio::test]
async fn open_work_is_what_is_not_finished() {
    let Some(pool) = pool().await else { return };
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let (carrier, rival, hub) =
        (partner(&pool, tenant).await, partner(&pool, tenant).await, partner(&pool, tenant).await);

    for status in ["in_transit", "in_transit", "delivered", "failed"] {
        parcel(&pool, tenant, carrier, status).await;
    }
    parcel(&pool, tenant, rival, "in_transit").await;

    let mut open = Vec::new();
    for (status, age) in [("pending", 40), ("accepted", 30), ("in_transit", 20), ("disputed", 10)] {
        open.push((booking(&pool, tenant, carrier, status, age).await, status));
    }
    for status in ["rejected", "delivered", "cancelled"] {
        booking(&pool, tenant, carrier, status, 5).await;
    }
    booking(&pool, tenant, rival, "pending", 5).await;
    booking(&pool, tenant, hub, "pending", 5).await;
    parcel(&pool, tenant, hub, "in_transit").await;
    make_microhub(&pool, tenant, hub).await;

    let repo = PgPartnerServiceRepository::new(pool.clone());
    let work = repo.open_work(tenant, carrier).await.expect("work");
    assert_eq!((work.parcels, work.truck_bookings_total), (2, 4));
    let seen: Vec<_> = work.truck_bookings.iter().map(|b| (b.id, b.status.as_str())).collect();
    assert_eq!(seen, open, "oldest first");
    assert_eq!(work.truck_bookings[0].awb, "pending");

    assert_eq!(repo.open_work(other, carrier).await.expect("work"), OpenWork::default());
    assert_eq!(repo.open_work(tenant, hub).await.expect("work"), OpenWork::default());
}

#[tokio::test]
async fn open_bookings_are_cut_at_the_limit_and_counted() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let carrier = partner(&pool, tenant).await;
    booking(&pool, tenant, carrier, "pending", 0).await;
    sqlx::query(
        "INSERT INTO carrier.marketplace_bookings (tenant_id, listing_id, carrier_id, shipment_id, awb, pickup_at)
         SELECT b.tenant_id, b.listing_id, b.carrier_id, gen_random_uuid(), 'more', now()
           FROM carrier.marketplace_bookings b, generate_series(1, $2) WHERE b.carrier_id = $1",
    )
    .bind(carrier)
    .bind(i32::try_from(LIST_LIMIT).expect("small"))
    .execute(&pool)
    .await
    .expect("bookings");

    let work = PgPartnerServiceRepository::new(pool).open_work(tenant, carrier).await.expect("work");
    assert_eq!(
        (i64::try_from(work.truck_bookings.len()).expect("small"), work.truck_bookings_total),
        (LIST_LIMIT, LIST_LIMIT + 1),
    );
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

/// One approved pickup application resting on `document`.
async fn approved_on(repo: &PgPartnerServiceRepository, tenant: Uuid, carrier: Uuid, document: Uuid) {
    let by = Uuid::new_v4();
    let applied = application(tenant, carrier, by);
    assert!(repo.save(&applied, 0, "submitted", by).await.expect("apply"));
    let proof = vec![Proof { code: "UAE_PARTNER_TRADE_LICENSE".into(), document_id: document, expiry_date: None }];
    let approved = applied.apply(Move::Approve { proof }, by, now()).expect("approve");
    assert!(repo.save(&approved, 1, "approved", by).await.expect("save"));
}

#[tokio::test]
async fn only_approved_services_with_proof_are_listed_for_the_daily_check() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let repo = PgPartnerServiceRepository::new(pool.clone());
    let proven = partner(&pool, tenant).await;
    approved_on(&repo, tenant, proven, Uuid::new_v4()).await;

    let waiting = partner(&pool, tenant).await;
    let by = Uuid::new_v4();
    assert!(repo.save(&application(tenant, waiting, by), 0, "submitted", by).await.expect("save"));

    let carried = partner(&pool, tenant).await;
    let service = PartnerService {
        status: Status::Approved, carried_over: true, version: 1,
        ..PartnerService::new(tenant, carried, Service::Pickup)
    };
    assert!(repo.save(&service, 0, "carried_over", by).await.expect("save"));

    // Other tests share the database.
    let listed: Vec<(Uuid, Uuid)> = repo.carriers_with_proof().await.expect("list")
        .into_iter()
        .filter(|(t, _)| *t == tenant)
        .collect();
    assert_eq!(listed, vec![(tenant, proven)]);
}

struct Documents(Vec<PartnerDocument>);

#[async_trait]
impl PartnerDocuments for Documents {
    async fn list(&self, _t: Uuid, _c: Uuid) -> logisticos_errors::AppResult<Vec<PartnerDocument>> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn a_refused_document_sends_the_stored_service_back_once() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let repo = PgPartnerServiceRepository::new(pool.clone());
    let carrier = partner(&pool, tenant).await;
    let document = Uuid::new_v4();
    approved_on(&repo, tenant, carrier, document).await;
    let docs = Documents(vec![PartnerDocument {
        id: document,
        code: "UAE_PARTNER_TRADE_LICENSE".into(),
        name: "Trade licence".into(),
        status: "rejected".into(),
        expiry_date: None,
        rejection_reason: None,
        submitted_at: now(),
    }]);

    assert_eq!(refresh(&repo, &docs, tenant, carrier).await.expect("first"), 1);
    assert_eq!(refresh(&repo, &docs, tenant, carrier).await.expect("second"), 0);

    let facts = repo.facts(tenant, Some(carrier)).await.expect("facts");
    let row = &facts[0].services[0];
    assert_eq!((row.status, row.version), (Status::SentBack, 3));
    let events = repo.events(tenant, carrier, Service::Pickup).await.expect("events");
    let last = events.last().expect("entry");
    assert_eq!((events.len(), last.action.as_str(), last.actor_id), (3, "proof_rejected", Uuid::nil()));
    assert_eq!(last.reason.as_deref(), Some("Trade licence was refused"));
}

/// An active carrier of the tenant with one listing at `price`, open for freight.
async fn trucker(pool: &PgPool, tenant: Uuid, price: i64) -> (Uuid, Uuid) {
    let carrier = partner(pool, tenant).await;
    sqlx::query("UPDATE carrier.carriers SET status = 'active' WHERE id = $1")
        .bind(carrier)
        .execute(pool)
        .await
        .expect("activate");
    let by = Uuid::new_v4();
    let repo = PgPartnerServiceRepository::new(pool.clone());
    let details = Details {
        country: Some(Country::Uae), modes: vec![Mode::Road], routes: "Dubai".into(), ..Details::default()
    };
    let asked = PartnerService::new(tenant, carrier, Service::Freight)
        .apply(Move::Save { details, submit: true }, by, now())
        .expect("apply");
    assert!(repo.save(&asked, 0, "submitted", by).await.expect("save"));
    let proof = vec![Proof { code: "UAE_PARTNER_TRADE_LICENSE".into(), document_id: Uuid::new_v4(), expiry_date: None }];
    let approved = asked.apply(Move::Approve { proof }, by, now()).expect("approve");
    assert!(repo.save(&approved, 1, "approved", by).await.expect("save"));

    let listing = VehicleListing::new(
        tenant, carrier, "ABC-123".into(), SizeClass::Van, 1000.0, None, price, 200, None,
        "Metro".into(), Utc::now() - Duration::hours(1), Utc::now() + Duration::hours(8), 15,
    );
    PgMarketplaceRepository::new(pool.clone()).create_listing(&listing).await.expect("listing");
    (carrier, listing.id)
}

#[tokio::test]
async fn a_hidden_listing_does_not_use_up_the_limit_of_the_query() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let (cheap_carrier, cheap) = trucker(&pool, tenant, 1_000).await;
    let (_, dear) = trucker(&pool, tenant, 2_000).await;
    // Another company's open partner is never in the answer.
    trucker(&pool, Uuid::new_v4(), 1).await;

    let services = PgPartnerServiceRepository::new(pool.clone());
    let row = services.facts(tenant, Some(cheap_carrier)).await.expect("facts").remove(0).services.remove(0);
    let by = Uuid::new_v4();
    let stopped = row.apply(Move::Stop { reason: "No insurance".into() }, by, now()).expect("stop");
    assert!(services.save(&stopped, row.version, "stopped", by).await.expect("save"));

    let market = PgMarketplaceRepository::new(pool.clone());
    let found = |only: Option<Vec<Uuid>>, limit: i64| {
        let market = &market;
        async move {
            let listings = market
                .find_available_listings(tenant, 0.0, None, Utc::now(), limit, only.as_deref())
                .await
                .expect("listings");
            listings.into_iter().map(|l| l.id).collect::<Vec<_>>()
        }
    };
    let enforcing = ServiceGate::new(Arc::new(PgPartnerServiceRepository::new(pool.clone())), true);
    let open = enforcing.only(tenant, Service::Freight).await.expect("open");
    assert_eq!(found(open, 1).await, vec![dear]);
    assert_eq!(found(None, 1).await, vec![cheap]);
    assert_eq!(found(None, 10).await, vec![cheap, dear]);
    // No partner open is no listing, not every listing.
    assert_eq!(found(Some(vec![]), 10).await, Vec::<Uuid>::new());
}
