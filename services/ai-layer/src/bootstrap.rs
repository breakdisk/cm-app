use std::{net::SocketAddr, sync::Arc};

use rdkafka::{consumer::StreamConsumer, ClientConfig};
use sqlx::postgres::PgPoolOptions;

use anyhow::Context;
use logisticos_auth::jwt::JwtService;
use crate::{
    api::{http, mcp},
    application::{agent::AgentRunner, triggers::run_trigger_consumer},
    config::Config,
    infrastructure::{
        claude::ClaudeClient,
        db::{PgSessionRepository, SessionRepository},
        tools::{ServiceUrls, ToolRegistry},
    },
    AppState,
};

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load()?;
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "ai-layer",
        env: &cfg.app.env,
        otlp_endpoint: None,
        log_level: None,
    })?;

    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO ai, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await?;

    logisticos_common::migrations::run(&pool, "ai", &sqlx::migrate!("./migrations")).await?;

    // Claude API client
    let claude = Arc::new(ClaudeClient::new(
        cfg.anthropic.api_key.clone(),
        cfg.anthropic.model.clone(),
        cfg.anthropic.max_tokens,
    ));

    // Tool registry — all available MCP-style tools agents can call
    let tools = Arc::new(ToolRegistry::new(ServiceUrls {
        dispatch:     cfg.services.dispatch_url.clone(),
        order_intake: cfg.services.order_intake_url.clone(),
        driver_ops:   cfg.services.driver_ops_url.clone(),
        payments:     cfg.services.payments_url.clone(),
        engagement:   cfg.services.engagement_url.clone(),
        analytics:    cfg.services.analytics_url.clone(),
        cdp:          cfg.services.cdp_url.clone(),
        hub_ops:      cfg.services.hub_ops_url.clone(),
        fleet:        cfg.services.fleet_url.clone(),
    }));

    // Session repository
    // One concrete repository, coerced to two trait objects: the wide
    // `SessionRepository` the dashboard handlers query through, and the narrow
    // `SessionStore` the shared agent runtime persists through.
    let pg_sessions = Arc::new(PgSessionRepository::new(pool));
    let session_store: Arc<dyn logisticos_agent_runtime::store::SessionStore> = pg_sessions.clone();
    let session_repo: Arc<dyn SessionRepository> = pg_sessions;

    // Agent runner
    let runner = Arc::new(AgentRunner::new(
        claude,
        tools.clone(),
        session_store,
    ));

    // Kafka trigger consumer — autonomously activates agents on domain events
    let consumer: Arc<StreamConsumer> = Arc::new(
        ClientConfig::new()
            .set("bootstrap.servers", &cfg.kafka.brokers)
            .set("group.id", &cfg.kafka.group_id)
            .set("auto.offset.reset", "earliest")
            .set("enable.auto.commit", "false")
            .create()?,
    );

    let trigger_runner = runner.clone();
    tokio::spawn(async move {
        run_trigger_consumer(consumer, trigger_runner).await;
    });

    let jwt_secret = std::env::var("AUTH__JWT_SECRET")
        .context("AUTH__JWT_SECRET env var not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    // Remote MCP transport — built from the same tool registry the internal
    // Python-sidecar bridge uses, so both surfaces stay a single source of truth.
    // Tool calls are persisted through session_repo as AgentAction audit records.
    let mcp_service = mcp::streamable_http_service(tools.clone(), session_repo.clone());

    // Producer for outbound domain events (currently: escalation resolutions
    // routed to the customer via engagement). Non-fatal if it can't be built —
    // the agent runtime is useful without it.
    let kafka = match logisticos_events::producer::KafkaProducer::new(&cfg.kafka.brokers) {
        Ok(p) => Some(Arc::new(p)),
        Err(e) => {
            tracing::error!(err = %e, "Kafka producer unavailable — escalation-resolved notifications disabled");
            None
        }
    };

    // One structured answer of a few hundred tokens — no agent loop.
    // One tool per call (route a prompt, read a photo or a message), always
    // answered through that tool. 1024: a label with both parties, phones and
    // a size runs past 512.
    let classifier = Arc::new(
        ClaudeClient::new(cfg.anthropic.api_key.clone(), cfg.anthropic.classify_model.clone(), 1024).forcing_tool(),
    );
    let state = AppState { runner, classifier, session_repo, tools, jwt: Arc::clone(&jwt), kafka };

    // Outside the auth layer: a probe cannot present a JWT, so /health inside
    // the authenticated router answers 401 and the container reports unhealthy
    // on it — which is what this service had been doing.
    let observability = axum::Router::new()
        .route("/health",  axum::routing::get(|| async {
            axum::Json(serde_json::json!({"status": "ok", "service": "ai-layer"}))
        }))
        .route("/ready",   axum::routing::get(|| async {
            axum::Json(serde_json::json!({"status": "ready"}))
        }))
        .route("/metrics", axum::routing::get(|| async { "" }));

    let app = http::router()
        // Mounted before the auth layer below so `require_auth` also guards
        // /mcp — Claims land in the request extensions the MCP handler reads.
        .nest_service("/mcp", mcp_service)
        .layer(axum::middleware::from_fn_with_state(jwt, logisticos_auth::middleware::require_auth))
        .merge(observability)
        .layer(
            // Every response is logged with its status, so a refused request
            // (401, 413, 422) is visible, not only a 5xx.
            tower_http::trace::TraceLayer::new_for_http()
                .on_response(tower_http::trace::DefaultOnResponse::new().level(tracing::Level::INFO)),
        )
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", cfg.app.host, cfg.app.port).parse()?;
    tracing::info!(addr = %addr, "ai-layer (agentic runtime) listening");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async { signal::ctrl_c().await.expect("ctrl-c") };
    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("SIGTERM")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    tracing::info!("ai-layer shutdown");
}
