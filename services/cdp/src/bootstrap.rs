use std::{net::SocketAddr, sync::Arc};

use rdkafka::consumer::StreamConsumer;
use rdkafka::ClientConfig;
use sqlx::postgres::PgPoolOptions;

use anyhow::Context;
use logisticos_auth::internal::{self, InternalGuard};
use logisticos_auth::jwt::JwtService;
use logisticos_events::producer::KafkaProducer;
use crate::{
    api::http,
    application::{handlers, services::{ConsentService, ProfileService, SegmentService}},
    config::Config,
    infrastructure::db::{PgConsentRepository, PgCustomerProfileRepository, PgSegmentRepository},
    AppState,
};

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load()?;
    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "cdp",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;

    // Database pool
    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO cdp, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await?;

    logisticos_common::migrations::run(&pool, "cdp", &sqlx::migrate!("./migrations")).await?;

    // Domain layer
    let profile_repo  = Arc::new(PgCustomerProfileRepository::new(pool.clone()));
    let profile_svc   = Arc::new(ProfileService::new(profile_repo));
    let segment_repo  = Arc::new(PgSegmentRepository::new(pool.clone()));
    let segment_svc   = Arc::new(SegmentService::new(segment_repo));
    let consent_repo  = Arc::new(PgConsentRepository::new(pool.clone()));
    let consent_svc   = Arc::new(ConsentService::new(consent_repo));

    // Kafka consumer for behavioral events
    let consumer: Arc<StreamConsumer> = Arc::new(
        ClientConfig::new()
            .set("bootstrap.servers", &cfg.kafka.brokers)
            .set("group.id", &cfg.kafka.group_id)
            .set("auto.offset.reset", "earliest")
            .set("enable.auto.commit", "false")
            .create()?,
    );

    let consumer_svc = profile_svc.clone();
    let consumer_handle = consumer.clone();
    tokio::spawn(async move {
        handlers::run_consumer(consumer_handle, consumer_svc).await;
    });

    let jwt_secret = std::env::var("AUTH__JWT_SECRET")
        .context("AUTH__JWT_SECRET env var not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    let kafka = Arc::new(KafkaProducer::new(&cfg.kafka.brokers)?);

    let state = AppState { profile_svc, segment_svc, consent_svc, jwt: Arc::clone(&jwt), kafka };

    // Merged *outside* the auth layer: a probe cannot present a JWT, so an
    // authenticated /health is a permanently failing one. This service had no
    // health route at all, so its container has been reporting unhealthy on a
    // 404/401 — see the platform-wide audit in the accompanying commit.
    let observability = axum::Router::new()
        .route("/health",  axum::routing::get(|| async {
            axum::Json(serde_json::json!({"status": "ok", "service": "cdp"}))
        }))
        .route("/ready",   axum::routing::get(|| async {
            axum::Json(serde_json::json!({"status": "ready"}))
        }))
        .route("/metrics", axum::routing::get(|| async { "" }));

    // The internal routes hand out contact details and have no older caller to
    // accommodate, so they are refused without the secret whatever
    // INTERNAL_AUTH_MODE says.
    let internal_secret = internal::secret();
    if internal_secret.is_empty() {
        tracing::warn!("{} is not set: /v1/internal will refuse every call", internal::SECRET_ENV);
    }

    let app = http::app(state, InternalGuard::new(internal_secret, false))
        .merge(observability)
        .layer(tower_http::trace::TraceLayer::new_for_http());

    let addr: SocketAddr = format!("{}:{}", cfg.app.host, cfg.app.port).parse()?;
    tracing::info!(addr = %addr, "cdp service listening");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async { signal::ctrl_c().await.expect("ctrl-c handler") };
    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("cdp shutdown signal received");
}
