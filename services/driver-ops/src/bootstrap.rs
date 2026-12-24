use std::sync::Arc;
use sqlx::postgres::PgPoolOptions;
use anyhow::Context;
use tokio::sync::{broadcast, watch};
use crate::config::Config;
use crate::application::services::{DriverService, TaskService, LocationService};
use crate::infrastructure::db::{PgDriverRepository, PgTaskRepository, PgLocationRepository};
use crate::infrastructure::messaging::{start_task_consumer, start_assignment_rejected_consumer, start_offer_consumer, start_shipment_cancelled_consumer, start_feedback_consumer, start_hub_drop_consumer};
use crate::infrastructure::external::FcmClient;
use crate::api::http::{router, AppState, RosterEvent};
use logisticos_auth::jwt::JwtService;
use logisticos_events::producer::KafkaProducer;

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load().context("Failed to load driver-ops config")?;

    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "driver-ops",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;
    logisticos_auth::partner::log_partner_scope_mode();

    tracing::info!(env = %cfg.app.env, "driver-ops service starting");

    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO driver_ops, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await
        .context("Failed to connect to PostgreSQL")?;

    logisticos_common::migrations::run(&pool, "driver_ops", &sqlx::migrate!("./migrations")).await
        .context("driver-ops migration failed")?;

    let kafka = Arc::new(
        KafkaProducer::new(&cfg.kafka.brokers)
            .context("Failed to connect Kafka")?
    );

    // Shutdown watch channel — broadcast to all background consumers.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Build FCM client — optional; logs a warning if env vars are not set.
    let fcm_client = FcmClient::new(
        cfg.identity.internal_url.clone(),
        cfg.fcm.project_id.clone(),
        &cfg.fcm.service_account_json,
    ).map(std::sync::Arc::new);
    if fcm_client.is_none() {
        tracing::warn!(
            "FCM push disabled: set IDENTITY__INTERNAL_URL, FCM__PROJECT_ID, \
             FCM__SERVICE_ACCOUNT_JSON to enable driver push notifications"
        );
    }

    // Clone the Arc before moving fcm_client into the task consumer so we can
    // also attach it to AppState for the HTTP instruction endpoint.
    let fcm_for_state = fcm_client.clone();
    let fcm_for_rejections = fcm_client.clone();
    let fcm_for_offers = fcm_client.clone();
    let fcm_for_cancels = fcm_client.clone();
    let fcm_for_hub_drops = fcm_client.clone();
    let hub_drops = crate::infrastructure::db::PgHubDropStore::new(pool.clone());

    // `driver.registered` -> compliance opens the driver's profile.
    let registrations: Arc<dyn crate::infrastructure::messaging::registrations::DriverRegistrations> =
        Arc::new(crate::infrastructure::messaging::registrations::KafkaDriverRegistrations::new(
            Arc::clone(&kafka),
            cfg.compliance.default_jurisdiction.clone(),
        ));
    let registrations_for_tasks = Arc::clone(&registrations);

    // Spawn TASK_ASSIGNED consumer — creates driver_ops.tasks rows on dispatch.
    let pool_for_tasks    = pool.clone();
    let brokers_for_tasks = cfg.kafka.brokers.clone();
    let group_for_tasks   = cfg.kafka.group_id.clone();
    let shutdown_rx_tasks = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_task_consumer(
            &brokers_for_tasks,
            &group_for_tasks,
            pool_for_tasks,
            fcm_client,
            registrations_for_tasks,
            shutdown_rx_tasks,
        ).await {
            tracing::error!("Task consumer crashed: {e}");
        }
    });

    // Spawn gig offer consumer — FCM fan-out for task_offer / offer_closed.
    let brokers_for_offers = cfg.kafka.brokers.clone();
    let group_for_offers   = cfg.kafka.group_id.clone();
    let shutdown_rx_offers = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_offer_consumer(
            &brokers_for_offers,
            &group_for_offers,
            fcm_for_offers,
            shutdown_rx_offers,
        ).await {
            tracing::error!("Offer consumer crashed: {e}");
        }
    });

    // Spawn SHIPMENT_CANCELLED consumer — the driver's task goes with it.
    let pool_for_cancels    = pool.clone();
    let brokers_for_cancels = cfg.kafka.brokers.clone();
    let group_for_cancels   = cfg.kafka.group_id.clone();
    let shutdown_rx_cancels = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_shipment_cancelled_consumer(
            &brokers_for_cancels,
            &group_for_cancels,
            pool_for_cancels,
            fcm_for_cancels,
            shutdown_rx_cancels,
        ).await {
            tracing::error!("Shipment-cancelled consumer crashed: {e}");
        }
    });

    // Spawn the hub drop consumer: store projection + hub inbound scans.
    let store_for_hub_drops = hub_drops.clone();
    let brokers_for_hub_drops = cfg.kafka.brokers.clone();
    let group_for_hub_drops   = cfg.kafka.group_id.clone();
    let shutdown_rx_hub_drops = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_hub_drop_consumer(
            &brokers_for_hub_drops,
            &group_for_hub_drops,
            store_for_hub_drops,
            fcm_for_hub_drops,
            shutdown_rx_hub_drops,
        ).await {
            tracing::error!("Hub drop consumer crashed: {e}");
        }
    });

    // Spawn ASSIGNMENT_REJECTED consumer — decline counter + automatic ban.
    let pool_for_rejections    = pool.clone();
    let brokers_for_rejections = cfg.kafka.brokers.clone();
    let group_for_rejections   = cfg.kafka.group_id.clone();
    let shutdown_rx_rejections = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_assignment_rejected_consumer(
            &brokers_for_rejections,
            &group_for_rejections,
            pool_for_rejections,
            fcm_for_rejections,
            shutdown_rx_rejections,
        ).await {
            tracing::error!("Assignment-rejected consumer crashed: {e}");
        }
    });

    // Spawn DELIVERY_FEEDBACK_SUBMITTED consumer: customer ratings into rating_avg/rating_count.
    let pool_for_feedback    = pool.clone();
    let brokers_for_feedback = cfg.kafka.brokers.clone();
    let group_for_feedback   = cfg.kafka.group_id.clone();
    let shutdown_rx_feedback = shutdown_rx.clone();
    tokio::spawn(async move {
        if let Err(e) = start_feedback_consumer(
            &brokers_for_feedback,
            &group_for_feedback,
            pool_for_feedback,
            shutdown_rx_feedback,
        ).await {
            tracing::error!("Feedback consumer crashed: {e}");
        }
    });

    let jwt_secret = std::env::var("AUTH__JWT_SECRET")
        .context("AUTH__JWT_SECRET not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    // Repositories
    let driver_repo   = Arc::new(PgDriverRepository::new(pool.clone()));
    let task_repo     = Arc::new(PgTaskRepository::new(pool.clone()));
    let location_repo = Arc::new(PgLocationRepository::new(pool.clone()));
    let duty_repo     = Arc::new(crate::infrastructure::db::PgDutySessionRepository::new(pool.clone()));

    // Application services
    let driver_service = Arc::new(
        DriverService::new(Arc::clone(&driver_repo) as _, Arc::clone(&duty_repo) as _)
            .with_registrations(Arc::clone(&registrations)),
    );
    let task_service = Arc::new(TaskService::new(
        Arc::clone(&task_repo) as _,
        Arc::clone(&driver_repo) as _,
        Arc::new(crate::infrastructure::db::PgJobDropRepository::new(pool.clone())) as _,
        Arc::clone(&location_repo) as _,
        Arc::clone(&kafka),
        crate::domain::value_objects::leave_policy::PenaltyPolicy {
            grace_minutes:              cfg.penalty.grace_minutes,
            drop_fee_pct:               cfg.penalty.drop_fee_pct,
            waiting_fee_cents_per_hour: cfg.penalty.waiting_fee_cents_per_hour,
            drop_counts_as_declines:    cfg.penalty.drop_counts_as_declines,
        },
    ).with_hub_drops(hub_drops.clone()));
    let location_service = Arc::new(LocationService::new(
        Arc::clone(&driver_repo) as _,
        Arc::clone(&location_repo) as _,
        Arc::clone(&kafka),
        Arc::clone(&duty_repo) as _,
        crate::domain::entities::HosPolicy {
            max_on_duty_minutes: cfg.hos.max_on_duty_minutes,
            window_hours:        cfg.hos.window_hours,
            enforce:             cfg.hos.enforce,
        },
    ));

    // HOS sweep — only when HOS__ENFORCE is on. Once a minute is finer than the
    // clock needs (it counts whole minutes) and costs one indexed read of the
    // on-duty set.
    if cfg.hos.enforce {
        let sweep = Arc::clone(&location_service);
        let mut shutdown_rx_hos = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if let Err(e) = sweep.enforce_hos().await {
                            tracing::warn!(err = %e, "HOS sweep failed");
                        }
                    }
                    _ = shutdown_rx_hos.changed() => break,
                }
            }
        });
        tracing::info!(
            max_on_duty_minutes = cfg.hos.max_on_duty_minutes,
            window_hours = cfg.hos.window_hours,
            "HOS enforcement ON: go-online refused and idle drivers taken off duty at the limit",
        );
    }

    // Broadcast channel for WebSocket roster streaming — location + status (capacity 512)
    let (roster_tx, _) = broadcast::channel::<RosterEvent>(512);

    let credits: Arc<dyn crate::infrastructure::db::CreditStore> =
        Arc::new(crate::infrastructure::db::PgCreditStore::new(pool.clone()));
    let state = Arc::new(AppState {
        driver_service,
        task_service,
        location_service,
        jwt: Arc::clone(&jwt),
        roster_tx,
        fcm: fcm_for_state,
        providers: Arc::new(crate::infrastructure::db::PgProviderStore::new(pool.clone())),
        credits,
        idle: Arc::new(crate::infrastructure::db::PgIdleDriverStore::new(pool.clone())),
        hub_drops,
        partner_links: crate::infrastructure::db::PgPartnerLinks::new(pool.clone()),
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

    tracing::info!(addr = %addr, "driver-ops service listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("driver-ops server error")?;

    // Signal background consumers to stop.
    if shutdown_tx.send(true).is_err() {
        tracing::warn!("Task consumer already stopped before shutdown signal");
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async { tokio::signal::ctrl_c().await.expect("ctrl_c") };
    #[cfg(unix)]
    let term = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("sigterm").recv().await;
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
