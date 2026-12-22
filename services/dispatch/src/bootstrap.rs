use std::sync::Arc;
use sqlx::postgres::PgPoolOptions;
use anyhow::Context;
use tokio::sync::{watch, Mutex};
use crate::config::Config;
use crate::application::services::DriverAssignmentService;
use crate::infrastructure::db::{
    PgRouteRepository, PgDriverAssignmentRepository, PgDriverAvailabilityRepository,
    ComplianceCache, DispatchQueueRepository, DriverProfilesRepository,
    PgDispatchQueueRepository, PgDriverProfilesRepository,
};
use crate::infrastructure::messaging::compliance_consumer::start_compliance_consumer;
use crate::infrastructure::messaging::{start_partner_consumer, start_driver_available_consumer, start_hub_dispatch_consumer, start_job_dropped_consumer, start_shipment_cancelled_consumer, start_shipment_consumer, start_shipment_rescheduled_consumer, start_task_outcome_consumer, start_user_consumer};
use crate::application::commands::QuickDispatchCommand;
use crate::api::http::{router, AppState};
use logisticos_types::TenantId;
use logisticos_auth::jwt::JwtService;
use logisticos_events::{envelope::Event, payloads::JobDropped, producer::KafkaProducer, topics};
use crate::infrastructure::db::{clean_up_unanswered, ReleasedAssignment};

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load().context("Failed to load dispatch config")?;

    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "dispatch",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;
    logisticos_auth::partner::log_partner_scope_mode();
    tracing::info!(close_assignments = cfg.dispatch.close_assignments, "assignment close mode (DISPATCH__CLOSE_ASSIGNMENTS)");
    tracing::info!(release_unanswered = cfg.dispatch.release_unanswered, "unanswered jobs taken back (DISPATCH__RELEASE_UNANSWERED)");

    tracing::info!(env = %cfg.app.env, "dispatch service starting");

    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .after_connect(|conn, _meta| Box::pin(async move {
            // driver_ops included so PostGIS types (geography, geometry) resolve.
            // PostGIS was created while connected with search_path = driver_ops,public
            // so its types live in driver_ops and can't be relocated (ALTER EXTENSION
            // postgis SET SCHEMA is unsupported). dispatch still owns its own tables —
            // dispatch comes first, so unqualified writes land in dispatch.
            sqlx::query("SET search_path TO dispatch, driver_ops, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await
        .context("Failed to connect to PostgreSQL")?;

    // dispatch now shares the svc_driver_ops database so driver_avail_repo can read
    // driver_ops.drivers and driver_ops.driver_latest_locations in the same query.
    // The dispatch schema won't exist yet on that DB — create it before migrations run.
    sqlx::query("CREATE SCHEMA IF NOT EXISTS dispatch").execute(&pool).await
        .context("Failed to create dispatch schema")?;
    sqlx::query(r#"CREATE EXTENSION IF NOT EXISTS "uuid-ossp""#).execute(&pool).await
        .context("Failed to enable uuid-ossp extension")?;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS postgis").execute(&pool).await
        .context("Failed to enable postgis extension")?;

    logisticos_common::migrations::run(&pool, "dispatch", &sqlx::migrate!("./migrations")).await
        .context("Dispatch database migration failed")?;

    let kafka = Arc::new(
        KafkaProducer::new(&cfg.kafka.brokers)
            .context("Failed to connect Kafka producer")?
    );

    let jwt_secret = std::env::var("AUTH__JWT_SECRET")
        .context("AUTH__JWT_SECRET env var not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    // Redis — compliance status cache
    let redis_manager = redis::aio::ConnectionManager::new(
        redis::Client::open(cfg.redis.url.as_str())
            .context("Failed to create Redis client")?,
    )
    .await
    .context("Failed to connect to Redis")?;

    let compliance_cache = Arc::new(Mutex::new(ComplianceCache::new(redis_manager)));

    // Spawn compliance Kafka consumer — updates cache on compliance.status_changed events
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let cache_for_consumer = Arc::clone(&compliance_cache);
    let brokers_clone = cfg.kafka.brokers.clone();
    let consumer_group = format!("{}-compliance", cfg.kafka.group_id);
    tokio::spawn(async move {
        if let Err(e) = start_compliance_consumer(
            &brokers_clone,
            &consumer_group,
            cache_for_consumer,
            shutdown_rx,
        ).await {
            tracing::error!("Compliance consumer error: {e}");
        }
    });

    // Repositories
    let route_repo       = Arc::new(PgRouteRepository::new(pool.clone()));
    let assignment_repo  = Arc::new(PgDriverAssignmentRepository::new(pool.clone()));
    let driver_avail     = Arc::new(PgDriverAvailabilityRepository::new(pool.clone()));
    let queue_repo       = Arc::new(PgDispatchQueueRepository::new(pool.clone()));
    let drivers_repo     = Arc::new(PgDriverProfilesRepository::new(pool.clone()));

    // Application service
    let dispatch_service = Arc::new(DriverAssignmentService::new(
        Arc::clone(&route_repo) as _,
        Arc::clone(&assignment_repo) as _,
        Arc::clone(&driver_avail) as _,
        Arc::clone(&kafka),
        Some(Arc::clone(&compliance_cache)),
        Arc::clone(&queue_repo) as Arc<dyn DispatchQueueRepository>,
    ));

    // Gig offer broadcast ("grab") service + its expiry sweeper.
    let offer_repo = Arc::new(crate::infrastructure::db::PgTaskOfferRepository::new(pool.clone()));
    let home_repo = Arc::new(crate::infrastructure::db::HomeRepo::new(pool.clone()));
    let offer_service = Arc::new(
        crate::application::services::OfferService::new(
            Arc::clone(&offer_repo),
            Arc::clone(&queue_repo) as Arc<dyn DispatchQueueRepository>,
            Arc::clone(&driver_avail) as _,
            Arc::clone(&kafka),
            Some(Arc::clone(&compliance_cache)),
        )
        .with_home(Arc::clone(&home_repo)),
    );

    // Home-move activation: a lead's reservation becomes the real assignment
    // twelve hours before the move. Until then the lead keeps working, since
    // an assignment is active and one per driver. A lead still busy then is
    // retried every five minutes.
    {
        let home = Arc::clone(&home_repo);
        let dispatch = Arc::clone(&dispatch_service);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                tick.tick().await;
                let due = match home.due(chrono::Utc::now() + chrono::Duration::hours(12)).await {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!(err = %e, "home-activation: listing due reservations failed");
                        continue;
                    }
                };
                for (tenant_id, shipment_id, driver_id, payout_cents) in due {
                    let cmd = QuickDispatchCommand { shipment_id, preferred_driver_id: Some(driver_id) };
                    // The pay the lead accepted on the offer rides on the task.
                    match dispatch.quick_dispatch_paying(TenantId::from_uuid(tenant_id), cmd, payout_cents).await {
                        Ok(_) => {
                            if let Err(e) = home.mark_activated(shipment_id).await {
                                tracing::error!(%shipment_id, err = %e, "home-activation: assigned but not marked — it will not be assigned twice (queue is dispatched)");
                            } else {
                                tracing::info!(%shipment_id, %driver_id, "home move activated for its lead");
                            }
                        }
                        Err(e) => tracing::warn!(%shipment_id, %driver_id, err = %e, "home-activation: not yet — retrying"),
                    }
                }
            }
        });
    }
    // Sweeper: every 10 s, escalate expired waves (wider radius, fresh TTL)
    // or expire wave-3 offers onto the ops console. 10 s granularity against
    // a 30 s TTL keeps worst-case wave lag at ~33% of the TTL.
    let offer_svc_sweep = Arc::clone(&offer_service);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
        loop {
            tick.tick().await;
            if let Err(e) = offer_svc_sweep.sweep().await {
                tracing::warn!(err = %e, "offer-sweep: tick failed");
            }
        }
    });

    // Spawn shipment consumer — populates dispatch_queue from SHIPMENT_CREATED events
    // and auto-dispatches customer-app bookings (booked_by_customer == true).
    let pool_for_shipment     = pool.clone();
    let brokers_shipment      = cfg.kafka.brokers.clone();
    let group_shipment        = cfg.kafka.group_id.clone();
    let dispatch_svc_shipment = Arc::clone(&dispatch_service);
    let offer_svc_shipment    = Arc::clone(&offer_service);
    let shutdown_rx_shipment  = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_shipment_consumer(
            &brokers_shipment,
            &group_shipment,
            pool_for_shipment,
            dispatch_svc_shipment,
            offer_svc_shipment,
            cfg.app.ai_dispatch_enabled,
            shutdown_rx_shipment,
        ).await {
            tracing::error!("Shipment consumer crashed: {e}");
        }
    });

    // Spawn hub-dispatch consumer — last-mile dispatch requests from hub-ops
    // deconsolidation (own-driver, with Auto fallback to carrier).
    let pool_for_hub       = pool.clone();
    let brokers_hub        = cfg.kafka.brokers.clone();
    let group_hub          = cfg.kafka.group_id.clone();
    let dispatch_svc_hub   = Arc::clone(&dispatch_service);
    let kafka_hub          = Arc::clone(&kafka);
    let shutdown_rx_hub    = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_hub_dispatch_consumer(
            &brokers_hub,
            &group_hub,
            pool_for_hub,
            dispatch_svc_hub,
            kafka_hub,
            shutdown_rx_hub,
        ).await {
            tracing::error!("Hub-dispatch consumer crashed: {e}");
        }
    });

    // Spawn user consumer — caches driver profiles from USER_CREATED events
    let pool_for_users    = pool.clone();
    let brokers_users     = cfg.kafka.brokers.clone();
    let group_users       = cfg.kafka.group_id.clone();
    let shutdown_rx_users = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_user_consumer(&brokers_users, &group_users, pool_for_users, shutdown_rx_users).await {
            tracing::error!("User consumer crashed: {e}");
        }
    });

    // Spawn driver-available consumer — when a driver goes online, retry all
    // pending dispatch_queue rows for their tenant.
    let pool_for_driver_avail    = pool.clone();
    let brokers_driver_avail     = cfg.kafka.brokers.clone();
    let group_driver_avail       = cfg.kafka.group_id.clone();
    let dispatch_svc_avail       = Arc::clone(&dispatch_service);
    let shutdown_rx_driver_avail = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_driver_available_consumer(
            &brokers_driver_avail,
            &group_driver_avail,
            pool_for_driver_avail,
            dispatch_svc_avail,
            shutdown_rx_driver_avail,
        ).await {
            tracing::error!("Driver-available consumer crashed: {e}");
        }
    });

    // Spawn job-dropped consumer — a driver left an accepted job: take it off
    // them, requeue it, and offer it to the gig pool again.
    let pool_for_drops     = pool.clone();
    let brokers_drops      = cfg.kafka.brokers.clone();
    let group_drops        = cfg.kafka.group_id.clone();
    let offer_svc_drops    = Arc::clone(&offer_service);
    let shutdown_rx_drops  = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_job_dropped_consumer(
            &brokers_drops,
            &group_drops,
            pool_for_drops,
            offer_svc_drops,
            shutdown_rx_drops,
        ).await {
            tracing::error!("Job-dropped consumer crashed: {e}");
        }
    });

    // Spawn task-outcome consumer — a finished task may end the rider's work;
    // closes the assignment and route. Writes nothing unless
    // DISPATCH__CLOSE_ASSIGNMENTS is on.
    let close_assignments   = cfg.dispatch.close_assignments;
    let assignment_repo_out = Arc::clone(&assignment_repo);
    let brokers_outcome     = cfg.kafka.brokers.clone();
    let group_outcome       = cfg.kafka.group_id.clone();
    let shutdown_rx_outcome = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_task_outcome_consumer(
            &brokers_outcome,
            &group_outcome,
            assignment_repo_out,
            close_assignments,
            shutdown_rx_outcome,
        ).await {
            tracing::error!("Task-outcome consumer crashed: {e}");
        }
    });

    // Spawn shipment-cancelled consumer — a cancelled shipment leaves the
    // queue, its offers, a home reservation and any route carrying it.
    let pool_for_cancels    = pool.clone();
    let brokers_cancels     = cfg.kafka.brokers.clone();
    let group_cancels       = cfg.kafka.group_id.clone();
    let offer_svc_cancels   = Arc::clone(&offer_service);
    let shutdown_rx_cancels = shutdown_tx.subscribe();
    tokio::spawn(async move {
        if let Err(e) = start_shipment_cancelled_consumer(
            &brokers_cancels,
            &group_cancels,
            pool_for_cancels,
            offer_svc_cancels,
            shutdown_rx_cancels,
        ).await {
            tracing::error!("Shipment-cancelled consumer crashed: {e}");
        }
    });

    // Spawn shipment-rescheduled consumer — puts a rescheduled shipment back
    // in the queue for the date the customer asked for.
    let pool_for_reschedules  = pool.clone();
    let brokers_reschedules   = cfg.kafka.brokers.clone();
    let group_reschedules     = cfg.kafka.group_id.clone();
    let offer_svc_reschedules = Arc::clone(&offer_service);
    let mut shutdown_rx_reschedules = shutdown_tx.subscribe();
    tokio::spawn(async move {
        tokio::select! {
            _ = shutdown_rx_reschedules.changed() => {}
            r = start_shipment_rescheduled_consumer(
                &brokers_reschedules,
                &group_reschedules,
                pool_for_reschedules,
                offer_svc_reschedules,
            ) => {
                if let Err(e) = r {
                    tracing::error!("Shipment-rescheduled consumer crashed: {e}");
                }
            }
        }
    });

    // Orphan-assignment cleanup tick. Drivers reinstall the app, lose their
    // session, leave a `pending` row in dispatch.driver_assignments behind.
    // The unique index `uq_driver_active_assignment` then blocks every new
    // dispatch to that driver. Any pending assignment older than
    // ORPHAN_CLEANUP_AGE_MINUTES (30) is cancelled, which frees the driver and
    // leaves the job with them. DISPATCH__RELEASE_UNANSWERED also puts the
    // shipment back in the queue; see the config before turning it on.
    let pool_for_cleanup = pool.clone();
    let kafka_cleanup = Arc::clone(&kafka);
    let release_unanswered = cfg.dispatch.release_unanswered;
    let cleanup_age_minutes: i32 = std::env::var("ORPHAN_CLEANUP_AGE_MINUTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            match clean_up_unanswered(&pool_for_cleanup, cleanup_age_minutes, release_unanswered).await {
                Ok(released) => {
                    for r in released {
                        tracing::info!(
                            assignment_id = %r.assignment_id,
                            driver_id = %r.driver_id,
                            requeued = r.requeued.len(),
                            "orphan-cleanup: released unanswered assignment"
                        );
                        announce_release(&kafka_cleanup, &r).await;
                    }
                }
                Err(e) => tracing::warn!(err = %e, "orphan-cleanup: query failed"),
            }
        }
    });

    // Periodic dispatch sweep — retries ALL pending shipments every 90 seconds.
    //
    // The `driver_available_consumer` only fires when a driver goes online.  If a
    // booking arrives while a driver is *already* online, auto-dispatch runs once
    // at booking time; if it fails (no coords, compliance hold, stale assignment)
    // the shipment parks in `dispatch_queue` with no further retry.  This loop
    // closes that gap by sweeping the queue continuously, ensuring every pending
    // booking eventually reaches an available driver without operator intervention.
    //
    // `quick_dispatch` is safe to call repeatedly — it checks `status = 'pending'`
    // before any mutation, so dispatched rows are skipped without side effects.
    let pool_for_sweep        = pool.clone();
    let dispatch_svc_sweep    = Arc::clone(&dispatch_service);
    let assignment_repo_sweep = Arc::clone(&assignment_repo);
    let close_assignments_sweep = cfg.dispatch.close_assignments;
    tokio::spawn(async move {
        let sweep_repo = PgDispatchQueueRepository::new(pool_for_sweep);
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(90));
        loop {
            tick.tick().await;
            // Repair pass: free riders whose outcome event was missed.
            match crate::infrastructure::db::assignment_repo::repair_pass(
                close_assignments_sweep, assignment_repo_sweep.as_ref(), 100,
            ).await {
                Ok(n) if n > 0 => tracing::info!(closed = n, "dispatch-sweep: closed finished assignments"),
                Ok(_) => {}
                Err(e) => tracing::warn!(err = %e, "dispatch-sweep: close_finished_assignments failed"),
            }
            let pending = match sweep_repo.list_all_pending().await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!(err = %e, "dispatch-sweep: list_all_pending failed");
                    continue;
                }
            };
            if pending.is_empty() { continue; }
            tracing::info!(count = pending.len(), "dispatch-sweep: retrying pending queue items");
            for row in pending {
                let cmd = QuickDispatchCommand {
                    shipment_id:         row.shipment_id,
                    preferred_driver_id: None,
                };
                match dispatch_svc_sweep
                    .quick_dispatch(TenantId::from_uuid(row.tenant_id), cmd)
                    .await
                {
                    Ok(a) => tracing::info!(
                        shipment_id  = %row.shipment_id,
                        driver_id    = %a.driver_id,
                        "dispatch-sweep: dispatched"
                    ),
                    Err(e) => tracing::debug!(
                        shipment_id = %row.shipment_id,
                        err         = %e,
                        "dispatch-sweep: retry skipped (will retry next tick)"
                    ),
                }
            }
        }
    });

    // Neighborhood stores: the store projection, custody scans and delivery
    // outcomes, and the relay for the events those changes record.
    let partner = Arc::new(crate::application::services::PartnerDelivery::new(pool.clone(), Arc::clone(&kafka)));
    {
        use topics::{DELIVERY_ATTEMPTED, DELIVERY_COMPLETED, DELIVERY_FAILED};
        let consumers: [(&str, Vec<&'static str>); 3] = [
            ("partner-store", vec![topics::PARTNER_STORE_UPDATED]),
            ("partner-parcel", vec![topics::STORE_PARCEL_CHANGED]),
            ("partner-outcome", vec![DELIVERY_COMPLETED, DELIVERY_FAILED, DELIVERY_ATTEMPTED]),
        ];
        for (name, subscribed) in consumers {
            let brokers = cfg.kafka.brokers.clone();
            let group = format!("{}-{name}", cfg.kafka.group_id);
            let delivery = Arc::clone(&partner);
            let shutdown = shutdown_tx.subscribe();
            tokio::spawn(async move {
                if let Err(e) = start_partner_consumer(&brokers, &group, &subscribed, delivery, shutdown).await {
                    tracing::error!("{group} consumer crashed: {e}");
                }
            });
        }
        let delivery = Arc::clone(&partner);
        tokio::spawn(async move { delivery.run_relay().await });
    }

    let state = Arc::new(AppState {
        dispatch_service,
        offer_service,
        jwt:          Arc::clone(&jwt),
        queue_repo:   queue_repo as Arc<dyn DispatchQueueRepository>,
        drivers_repo: drivers_repo as Arc<dyn DriverProfilesRepository>,
        home:         Some(home_repo),
        partner:      Some(partner),
    });
    use tower_http::cors::CorsLayer;
    use axum::http::{HeaderName, HeaderValue, Method};

    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://localhost:3001"),
            HeaderValue::from_static("http://localhost:3002"),
            HeaderValue::from_static("http://localhost:3003"),
            HeaderValue::from_static("http://localhost:8083"),
        ])
        .allow_methods([
            Method::GET, Method::POST, Method::PUT,
            Method::PATCH, Method::DELETE, Method::OPTIONS,
        ])
        .allow_headers([
            HeaderName::from_static("content-type"),
            HeaderName::from_static("authorization"),
        ]);

    let app = router(state).layer(cors);

    let addr = format!("{}:{}", cfg.app.host, cfg.app.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("Failed to bind to {addr}"))?;

    tracing::info!(addr = %addr, "dispatch service listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("Dispatch server error")?;

    // Signal Kafka consumer to stop
    if shutdown_tx.send(true).is_err() {
        tracing::warn!("Compliance consumer already stopped before shutdown signal");
    }

    Ok(())
}

/// Tells delivery-experience to take the driver off the tracking page, with the
/// event a dropped job already uses. Dispatch's own consumer of it finds the
/// drop recorded and does nothing more.
async fn announce_release(kafka: &KafkaProducer, r: &ReleasedAssignment) {
    if r.requeued.is_empty() {
        return;
    }
    let event = Event::new("dispatch", "job.dropped", r.tenant_id, JobDropped {
        tenant_id:    r.tenant_id,
        driver_id:    r.driver_id,
        route_id:     r.route_id,
        shipment_ids: r.requeued.clone(),
        reason_code:  "no_response".into(),
        fee_cents:    0,
        dropped_at:   chrono::Utc::now(),
    });
    if let Err(e) = kafka.publish_event(topics::JOB_DROPPED, &event).await {
        tracing::warn!(assignment_id = %r.assignment_id, err = %e, "orphan-cleanup: job.dropped publish failed");
    }
}

async fn shutdown_signal() {
    let ctrl_c = async { tokio::signal::ctrl_c().await.expect("ctrl_c handler") };

    #[cfg(unix)]
    let term = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("sigterm handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = term   => {},
    }
}
