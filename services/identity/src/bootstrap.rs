use std::sync::Arc;
use sqlx::postgres::PgPoolOptions;
use anyhow::Context;
use crate::config::Config;
use crate::infrastructure::cache::company_blocks::{CompanyBlocks, REPUBLISH_EVERY};
use crate::application::services::{AuthService, TenantService, ApiKeyService, InvitationService, ProfileService, PlatformAuthService, PlatformService};
use crate::infrastructure::db::{PgTenantRepository, PgBrandingRepository, PgUserRepository, PgApiKeyRepository, PgPasswordResetTokenRepository, PgEmailVerificationTokenRepository, PgAuthIdentityRepository, PgAuditLogRepository, PgPickupAddressRepository, PgDriverInviteTokenRepository, PgPricingFeatureRepository, PgPartnerMembershipRepository, PgInvitationRepository, PgPlatformStaffRepository, PlatformRepo};
use crate::infrastructure::external::{SesEmailAdapter, LogEmailAdapter};
use crate::api::http::{router, AppState};
use logisticos_auth::jwt::JwtService;
use logisticos_events::producer::KafkaProducer;

pub async fn run() -> anyhow::Result<()> {
    // 1. Load config from environment
    let cfg = Config::load().context("Failed to load config")?;

    // 2. Init structured tracing (JSON in prod, pretty in dev)
    let otlp = std::env::var("OTLP_ENDPOINT").ok();
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "identity",
        env: &cfg.app.env,
        otlp_endpoint: otlp.as_deref(),
        log_level: None,
    })?;

    tracing::info!(env = %cfg.app.env, "identity service starting");

    // 3. Connect PostgreSQL with connection pool
    let pool = PgPoolOptions::new()
        .max_connections(cfg.database.max_connections)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO identity, public")
                .execute(&mut *conn)
                .await?;
            Ok(())
        }))
        .connect(&cfg.database.url)
        .await
        .context("Failed to connect to PostgreSQL")?;

    tracing::info!("PostgreSQL pool established");

    // 4. Run pending migrations (sqlx compile-time checked, schema-isolated tracking table)
    logisticos_common::migrations::run(&pool, "identity", &sqlx::migrate!("./migrations"))
        .await
        .context("Database migration failed")?;

    tracing::info!("Database migrations applied");

    // 5. Connect Kafka producer
    let kafka = Arc::new(
        KafkaProducer::new(&cfg.kafka.brokers)
            .context("Failed to connect Kafka producer")?
    );

    tracing::info!(brokers = %cfg.kafka.brokers, "Kafka producer ready");

    // 6. JWT service — shared across auth service and middleware
    let jwt = Arc::new(JwtService::new(
        &cfg.auth.jwt_secret,
        cfg.auth.jwt_expiry_seconds as i64,
        cfg.auth.refresh_token_expiry_seconds as i64,
    ));

    // 7. Redis cache — OTP storage and token revocation
    let redis_cache = Arc::new(
        crate::infrastructure::cache::RedisCache::new(&cfg.redis.url)
            .context("Failed to connect Redis")?
    );

    tracing::info!("Redis cache ready");

    // 8. Repositories — injected as trait objects (hexagonal architecture)
    let tenant_repo = Arc::new(PgTenantRepository::new(pool.clone()));
    let branding_repo = Arc::new(PgBrandingRepository::new(pool.clone()));
    let user_repo   = Arc::new(PgUserRepository::new(pool.clone()));
    let api_key_repo = Arc::new(PgApiKeyRepository::new(pool.clone()));
    let reset_token_repo = Arc::new(PgPasswordResetTokenRepository::new(pool.clone()));
    let email_verification_token_repo = Arc::new(PgEmailVerificationTokenRepository::new(pool.clone()));
    let push_token_repo = Arc::new(crate::infrastructure::db::PgPushTokenRepository::new(pool.clone()));
    let auth_identity_repo = Arc::new(PgAuthIdentityRepository::new(pool.clone()));
    let audit_log = Arc::new(PgAuditLogRepository::new(pool.clone()));
    let address_repo = Arc::new(PgPickupAddressRepository::new(pool.clone()));
    let driver_invite_token_repo = Arc::new(PgDriverInviteTokenRepository::new(pool.clone()));
    let pricing_feature_repo = Arc::new(PgPricingFeatureRepository::new(pool.clone()));
    let partner_membership_repo = Arc::new(PgPartnerMembershipRepository::new(pool.clone()));

    // Email adapter — SES when from_address is configured, dev-log otherwise.
    let app_base_url = cfg.email.app_base_url.clone()
        .unwrap_or_else(|| "http://localhost:3002".to_string());
    let email: Arc<dyn crate::infrastructure::external::EmailAdapter> =
        if let Some(from_address) = cfg.email.from_address.clone() {
            Arc::new(
                SesEmailAdapter::new(from_address, cfg.email.aws_region.clone())
                    .await
                    .context("Failed to init SES email adapter")?,
            )
        } else {
            tracing::warn!("EMAIL__FROM_ADDRESS not set — emails will only be logged (dev mode)");
            Arc::new(LogEmailAdapter)
        };

    let invitation_service = Arc::new(InvitationService::new(
        Arc::new(PgInvitationRepository::new(pool.clone())),
        Arc::clone(&tenant_repo) as _,
        Arc::clone(&audit_log),
    ));

    let platform_auth = Arc::new(PlatformAuthService::new(
        Arc::new(PgPlatformStaffRepository::new(pool.clone())),
        Arc::clone(&jwt),
    ));

    // The gateway reads which companies are restricted or closed from Redis.
    let platform_repo = Arc::new(PlatformRepo::new(pool.clone()));
    let company_blocks = Arc::new(
        CompanyBlocks::new(Arc::clone(&platform_repo), &cfg.redis.url)
            .context("Failed to connect Redis")?,
    );
    tokio::spawn(Arc::clone(&company_blocks).keep_published(REPUBLISH_EVERY));

    let platform_service = Arc::new(PlatformService::new(
        platform_repo,
        Arc::clone(&kafka),
        company_blocks,
    ));

    // 9. Application services — depend only on repository traits, not DB types
    let auth_service = Arc::new(AuthService::new(
        Arc::clone(&tenant_repo) as _,
        Arc::clone(&user_repo) as _,
        Arc::clone(&auth_identity_repo) as _,
        Arc::clone(&pricing_feature_repo) as _,
        Arc::clone(&partner_membership_repo) as _,
        Arc::clone(&jwt),
        Arc::clone(&reset_token_repo),
        Arc::clone(&email_verification_token_repo),
        Arc::clone(&redis_cache),
        email,
        app_base_url,
        Arc::clone(&kafka),
        Arc::clone(&invitation_service),
    ).with_platform(Arc::clone(&platform_auth)));

    let tenant_service = Arc::new(TenantService::new(
        Arc::clone(&tenant_repo) as _,
        Arc::clone(&user_repo) as _,
        Arc::clone(&kafka),
        Arc::clone(&driver_invite_token_repo),
    ));

    let profile_service = Arc::new(ProfileService::new(
        Arc::clone(&user_repo) as _,
        Arc::clone(&redis_cache),
        Arc::clone(&kafka),
    ));

    let api_key_service = Arc::new(ApiKeyService::new(
        Arc::clone(&api_key_repo) as _,
    ));

    // 9. Build Axum router with shared application state
    let state = Arc::new(AppState {
        auth_service,
        tenant_service,
        profile_service,
        api_key_service,
        invitation_service,
        platform_auth,
        platform_service,
        jwt: Arc::clone(&jwt),
        reset_token_repo,
        email_verification_token_repo,
        push_token_repo,
        audit_log,
        address_repo: address_repo as _,
        branding_repo: branding_repo as _,
        pricing_feature_repo: pricing_feature_repo as _,
        partner_membership_repo: partner_membership_repo as _,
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

    // 10. Bind and serve
    let addr = format!("{}:{}", cfg.app.host, cfg.app.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("Failed to bind to {addr}"))?;

    tracing::info!(addr = %addr, "identity service listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("Server error")?;

    tracing::info!("identity service shutdown complete");
    Ok(())
}

/// Listen for SIGTERM/SIGINT for graceful pod termination in Kubernetes.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => { tracing::info!("Received SIGINT, shutting down"); },
        _ = terminate => { tracing::info!("Received SIGTERM, shutting down"); },
    }
}
