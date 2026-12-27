use std::{net::SocketAddr, sync::Arc};
use rdkafka::{consumer::StreamConsumer, producer::FutureProducer, ClientConfig};
use sqlx::postgres::PgPoolOptions;
use anyhow::Context as _;
use logisticos_auth::jwt::JwtService;

use crate::{
    application::services::{
        event_consumer::{handle_campaign_triggered, handle_hub_milestone, process_event, EngagementPublisher},
        notification_service::NotificationService,
        repeats::{handle_once, prune_daily},
    },
    config::Config,
    infrastructure::{
        cache::SuppressionCache,
        channels::{
            email::SesEmailAdapter,
            log_adapter::LogChannelAdapter,
            push::ExpoPushAdapter,
            sms::TwilioSmsAdapter,
            whatsapp::MetaWhatsAppAdapter,
            ChannelAdapter,
        },
        db::{consent::ConsentDb, NotificationDb},
    },
};

// ---------------------------------------------------------------------------
// Kafka-backed engagement event publisher (for CAMPAIGN_COMPLETED)
// ---------------------------------------------------------------------------

struct KafkaPublisher {
    producer: FutureProducer,
}

#[async_trait::async_trait]
impl EngagementPublisher for KafkaPublisher {
    async fn publish(&self, topic: &str, key: &str, payload: &[u8]) -> anyhow::Result<()> {
        use rdkafka::producer::FutureRecord;
        use std::time::Duration;
        self.producer
            .send(
                FutureRecord::to(topic).key(key).payload(payload),
                Duration::from_secs(5),
            )
            .await
            .map_err(|(e, _)| anyhow::anyhow!("Kafka publish error: {}", e))?;
        Ok(())
    }
}

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load()?;
    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "engagement",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;

    // Channel adapters — real when credentials present, LogChannelAdapter otherwise.
    // The log adapter prints the full rendered receipt to container stdout and
    // succeeds, making prod booking a verifiable end-to-end test without
    // paying Twilio/SES.
    let twilio_sid   = std::env::var("TWILIO_ACCOUNT_SID").ok();
    let twilio_token = std::env::var("TWILIO_AUTH_TOKEN").ok();
    let twilio_ready = twilio_sid.as_deref().is_some_and(is_real_cred)
        && twilio_token.as_deref().is_some_and(is_real_cred);

    // WhatsApp — Meta Cloud API (direct-to-Meta)
    let meta_token    = std::env::var("META_WHATSAPP_ACCESS_TOKEN").ok();
    let meta_phone_id = std::env::var("META_WHATSAPP_PHONE_NUMBER_ID").ok();
    let meta_ready    = meta_token.as_deref().is_some_and(is_real_cred)
        && meta_phone_id.as_deref().is_some_and(is_real_cred);

    let whatsapp: Arc<dyn ChannelAdapter> = if let (true, Some(meta_token), Some(meta_phone_id)) = (meta_ready, meta_token, meta_phone_id) {
        tracing::info!("engagement: WhatsApp using Meta Cloud API adapter");
        Arc::new(MetaWhatsAppAdapter::new(
            meta_token,
            meta_phone_id,
        ))
    } else {
        tracing::warn!("engagement: WhatsApp using LogChannelAdapter (META_WHATSAPP_* not set) — messages printed to stdout");
        Arc::new(LogChannelAdapter::new("whatsapp"))
    };

    let sms: Arc<dyn ChannelAdapter> = if let (true, Some(twilio_sid), Some(twilio_token)) = (twilio_ready, twilio_sid, twilio_token) {
        tracing::info!("engagement: SMS using Twilio adapter");
        Arc::new(TwilioSmsAdapter::new(
            twilio_sid,
            twilio_token,
            std::env::var("TWILIO_SMS_FROM").unwrap_or_else(|_| "+15005550006".into()),
        ))
    } else {
        tracing::warn!("engagement: SMS using LogChannelAdapter");
        Arc::new(LogChannelAdapter::new("sms"))
    };

    let email: Arc<dyn ChannelAdapter> = match std::env::var("SES_FROM_EMAIL").ok().as_deref() {
        Some(v) if is_real_cred(v) => {
            tracing::info!(from = %v, "engagement: Email using SES adapter");
            Arc::new(SesEmailAdapter::new(
                v.to_string(),
                std::env::var("SES_FROM_NAME").unwrap_or_else(|_| "CargoMarket".into()),
            ).await)
        }
        _ => {
            tracing::warn!("engagement: Email using LogChannelAdapter (SES_FROM_EMAIL not set)");
            Arc::new(LogChannelAdapter::new("email"))
        }
    };

    let push: Arc<dyn ChannelAdapter> = {
        let identity_base_url = std::env::var("SERVICES__IDENTITY_URL")
            .unwrap_or_else(|_| "http://identity:8001".into());
        Arc::new(ExpoPushAdapter::new(identity_base_url))
    };

    // Social / CRM channels — all stubbed via LogChannelAdapter until per-tenant
    // platform connectors (Meta Graph API, Telegram Bot API, Slack Web API, etc.)
    // are wired through the Connectors service. The log adapter succeeds and prints
    // the rendered message to stdout so campaigns flow end-to-end during dev/staging.
    let social: Arc<dyn ChannelAdapter> = Arc::new(LogChannelAdapter::new("social"));
    tracing::info!("engagement: Social channels (Messenger/Telegram/X/Viber/WeChat/Line/Slack) using LogChannelAdapter stub");

    let notification_svc = Arc::new(NotificationService::new(whatsapp.clone(), sms, email, push, social));

    // Database — used for campaign_sends tracking.
    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO engagement, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await?;

    logisticos_common::migrations::run(&pool, "engagement", &sqlx::migrate!("./migrations")).await?;
    let db = Arc::new(NotificationDb::new(pool.clone()));
    let consents = ConsentDb::new(pool.clone());

    // Suppression cache — Redis-backed. Fails open if Redis is unavailable.
    let suppression_cache = Arc::new(
        match SuppressionCache::new(&cfg.redis.url).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(err = %e, "engagement: Redis unavailable — campaign suppression disabled");
                SuppressionCache::new("redis://127.0.0.1/").await
                    .unwrap_or_else(|_| panic!("fallback redis client failed"))
            }
        }
    );

    // Kafka producer — publishes CAMPAIGN_COMPLETED after fan-out.
    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", &cfg.kafka.brokers)
        .set("message.timeout.ms", "5000")
        .create()?;
    let publisher = Arc::new(KafkaPublisher { producer });

    // Kafka consumer
    let consumer: Arc<StreamConsumer> = Arc::new(
        ClientConfig::new()
            .set("bootstrap.servers", &cfg.kafka.brokers)
            .set("group.id", &cfg.kafka.group_id)
            .set("auto.offset.reset", "earliest")
            .set("enable.auto.commit", "false")
            .create()?,
    );

    let consumer_svc       = notification_svc.clone();
    let consumer_cache     = suppression_cache.clone();
    let consumer_db        = db.clone();
    let consumer_consents  = consents.clone();
    let consumer_publisher = publisher.clone();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(prune_daily(db.clone(), shutdown_rx.clone()));
    tokio::spawn(async move {
        run_kafka_consumer(consumer, consumer_svc, consumer_cache, consumer_db, consumer_consents, consumer_publisher, shutdown_rx).await;
    });

    // HTTP API — full REST router (templates, campaigns, notifications)
    let jwt_secret = std::env::var("AUTH__JWT_SECRET")
        .context("AUTH__JWT_SECRET env var not set")?;
    let jwt = Arc::new(JwtService::new(&jwt_secret, 3600, 86400));

    // Job chat asks the service that owns each answer whether the caller is
    // on the job — order-intake for the customer, driver-ops for the driver —
    // with the caller's own token, so this service holds no second rule set.
    let job_participants = Arc::new(crate::infrastructure::job_participants::JobParticipants::new(
        std::env::var("SERVICES__ORDER_INTAKE_URL").unwrap_or_else(|_| "http://order-intake:8004".into()),
        std::env::var("SERVICES__DRIVER_OPS_URL").unwrap_or_else(|_| "http://driver-ops:8006".into()),
    ));

    // Masked calling. Logged either way: a deployment without a voice number
    // answers every call request with "not configured", and that is worth
    // seeing at startup rather than discovering from a driver.
    let masked_calls = Arc::new(crate::infrastructure::masked_calls::MaskedCalls::from_env());
    if masked_calls.configured() {
        tracing::info!("engagement: masked calling ENABLED");
    } else {
        tracing::warn!(
            "engagement: masked calling DISABLED — set TWILIO_VOICE_NUMBER (with \
             TWILIO_ACCOUNT_SID and TWILIO_AUTH_TOKEN); the apps fall back to a normal dial"
        );
    }

    let http_state = crate::api::http::AppState {
        notification_svc: notification_svc.clone(),
        db: pool,
        job_participants,
        masked_calls,
    };

    use tower_http::cors::CorsLayer;
    use axum::{http::{HeaderName, HeaderValue, Method}, Router};
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://localhost:3000"),
            HeaderValue::from_static("http://localhost:3001"),
            HeaderValue::from_static("http://localhost:3002"),
            HeaderValue::from_static("http://localhost:3003"),
        ])
        .allow_methods([
            Method::GET, Method::POST, Method::PUT,
            Method::PATCH, Method::DELETE, Method::OPTIONS,
        ])
        .allow_headers([
            HeaderName::from_static("content-type"),
            HeaderName::from_static("authorization"),
            HeaderName::from_static("x-logisticos-client"),
        ]);

    // Protected REST API — all routes require a valid JWT.
    let protected = crate::api::http::router(http_state.clone())
        .layer(axum::middleware::from_fn_with_state(
            jwt,
            logisticos_auth::middleware::require_auth,
        ));

    // Webhook routes — unauthenticated, verified by provider signatures.
    // Handles inbound WhatsApp messages, WhatsApp delivery/read receipts,
    // Twilio SMS status callbacks, and email open/click/bounce events.
    let webhook_state = crate::api::http::webhook::WebhookState {
        app_secret:   std::env::var("META_WHATSAPP_APP_SECRET").unwrap_or_default(),
        verify_token: std::env::var("META_WHATSAPP_VERIFY_TOKEN").unwrap_or_default(),
        twilio_token: std::env::var("TWILIO_AUTH_TOKEN").unwrap_or_default(),
        publisher:    publisher.clone(),
        db:           db.clone(),
        consents,
        whatsapp,
    };
    let public_routes = crate::api::http::webhook::webhook_router(webhook_state);
    let internal_routes = crate::api::http::internal_router(http_state.clone());

    let app = Router::new()
        .merge(protected)
        // Outside `protected` for the same reason the webhooks are: a probe
        // cannot present a JWT, so /health inside the authenticated router
        // answered 401 and the container reported unhealthy on it.
        .merge(crate::api::http::observability_router(http_state.clone()))
        .merge(public_routes)
        .merge(internal_routes)
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .layer(cors);

    let addr: SocketAddr = format!("{}:{}", cfg.app.host, cfg.app.port).parse()?;
    tracing::info!(addr = %addr, "engagement service listening");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    // Signal the Kafka consumer to stop
    shutdown_tx.send(true).ok();

    Ok(())
}

// ---------------------------------------------------------------------------
// Kafka consumer loop
// ---------------------------------------------------------------------------

async fn run_kafka_consumer(
    consumer:  Arc<StreamConsumer>,
    svc:       Arc<NotificationService>,
    cache:     Arc<SuppressionCache>,
    db:        Arc<NotificationDb>,
    consents:  ConsentDb,
    publisher: Arc<KafkaPublisher>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use rdkafka::{consumer::{CommitMode, Consumer}, Message};
    use logisticos_events::topics;

    consumer.subscribe(&[
        // OmniDeliv order bookends. Without these a customer who orders dinner
        // hears nothing at all — no confirmation, no delivery notice.
        topics::OMNIDELIV_ORDER_PLACED,
        topics::OMNIDELIV_ORDER_DELIVERED,
        // ...and the three ways an order can end without arriving.
        topics::OMNIDELIV_ORDER_CANCELLED,
        topics::OMNIDELIV_ORDER_FAILED,
        topics::OMNIDELIV_ORDER_REFUNDED,
        // A store's own new order (ADR-0017 tier 2). Texted only to a phone an
        // operator has verified; everything else is dropped.
        topics::OMNIDELIV_VENDOR_LEG_RECEIVED,
        topics::SHIPMENT_CREATED,
        topics::DRIVER_ASSIGNED,
        topics::PICKUP_COMPLETED,
        topics::DELIVERY_COMPLETED,
        topics::DELIVERY_FAILED,
        topics::COD_COLLECTED,
        topics::COD_REMITTED,
        topics::WALLET_WITHDRAWAL_DISBURSED,
        topics::WALLET_WITHDRAWAL_REJECTED,
        topics::INVOICE_GENERATED,
        topics::RECEIPT_EMAIL_REQUESTED,
        topics::CAMPAIGN_TRIGGERED,
        topics::SUPPORT_TICKET_OPENED,
        topics::SUPPORT_TICKET_CLOSED,
        topics::CONTAINER_ARRIVED_AT_PORT,
        topics::CONTAINER_CUSTOMS_HOLD,
        topics::CONTAINER_CUSTOMS_CLEARED,
        topics::TENANT_FINALIZED,   // welcome email to new merchants
        topics::OTP_REQUESTED,      // email OTP delivery for passwordless login
        topics::AGENT_ESCALATION_RESOLVED, // human answered an escalated AI chat
        topics::TIER_CHANGED,       // a customer moved up a loyalty tier
        topics::HOME_NOTICE,        // a home move's waitlist window, survey addendum
        // Truck-marketplace bookings: emails to the merchant and the carrier.
        topics::MARKETPLACE_BOOKING_REQUESTED,
        topics::MARKETPLACE_BOOKING_ACCEPTED,
        topics::MARKETPLACE_BOOKING_REJECTED,
        topics::MARKETPLACE_PICKUP_RECORDED,
        topics::MARKETPLACE_BOOKING_DELIVERED,
        topics::MARKETPLACE_BOOKING_CANCELLED,
        topics::MARKETPLACE_BOOKING_DISPUTED,
        topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED,
    ]).expect("Engagement consumer subscription failed");

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow_and_update() {
                    tracing::info!("Engagement Kafka consumer shutting down");
                    break;
                }
            }
            result = consumer.recv() => {
                match result {
                    Ok(msg) => {
                        if let Some(payload) = msg.payload() {
                            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(payload) {
                                let topic = msg.topic();
                                match topic {
                                    topics::SUPPORT_TICKET_OPENED => {
                                        handle_ticket_opened(&json, &cache).await;
                                    }
                                    topics::SUPPORT_TICKET_CLOSED => {
                                        handle_ticket_closed(&json, &cache).await;
                                    }
                                    // Everything else sends messages, so a
                                    // repeated event is ignored.
                                    _ => {
                                        let handle = async {
                                            match topic {
                                                topics::CAMPAIGN_TRIGGERED => {
                                                    handle_campaign_triggered(
                                                        &json,
                                                        &db,
                                                        &consents,
                                                        &svc,
                                                        cache.as_ref(),
                                                        publisher.as_ref(),
                                                    ).await;
                                                }
                                                topics::CONTAINER_ARRIVED_AT_PORT
                                                | topics::CONTAINER_CUSTOMS_HOLD
                                                | topics::CONTAINER_CUSTOMS_CLEARED => {
                                                    handle_hub_milestone(topic, &json, &db, &svc, &cache).await;
                                                }
                                                _ => {
                                                    process_event(topic, &json, &db, &svc, &cache).await;
                                                }
                                            }
                                        };
                                        handle_once(&db, topic, &json, handle).await;
                                    }
                                }
                            }
                        }
                        consumer.commit_message(&msg, CommitMode::Async).ok();
                    }
                    Err(e) => {
                        tracing::error!(err = %e, "Engagement Kafka error");
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }
                }
            }
        }
    }
}

async fn handle_ticket_opened(payload: &serde_json::Value, cache: &SuppressionCache) {
    let data = payload.get("data").unwrap_or(payload);
    let customer_id = data["customer_id"].as_str()
        .and_then(|s| s.parse::<uuid::Uuid>().ok());
    if let Some(id) = customer_id {
        if let Err(e) = cache.suppress(id).await {
            tracing::warn!(customer_id = %id, err = %e, "Failed to set campaign suppression flag");
        } else {
            tracing::info!(customer_id = %id, "Campaign suppression set — support ticket opened");
        }
    }
}

async fn handle_ticket_closed(payload: &serde_json::Value, cache: &SuppressionCache) {
    let data = payload.get("data").unwrap_or(payload);
    let customer_id = data["customer_id"].as_str()
        .and_then(|s| s.parse::<uuid::Uuid>().ok());
    if let Some(id) = customer_id {
        if let Err(e) = cache.lift(id).await {
            tracing::warn!(customer_id = %id, err = %e, "Failed to lift campaign suppression flag");
        } else {
            tracing::info!(customer_id = %id, "Campaign suppression lifted — support ticket closed");
        }
    }
}

/// Returns true if the env value looks like a real credential (not unset,
/// not empty, not one of our known placeholders).
fn is_real_cred(v: &str) -> bool {
    let t = v.trim();
    if t.is_empty() { return false; }
    !matches!(
        t,
        "dev-placeholder"
            | "placeholder"
            | "changeme"
            | "noreply@logisticos.app"
            | "noreply@cargomarket.net"
    )
}

async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async { signal::ctrl_c().await.expect("ctrl-c") };
    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate()).expect("SIGTERM").recv().await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
    tracing::info!("engagement shutdown");
}
