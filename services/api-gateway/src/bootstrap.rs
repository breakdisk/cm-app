use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde_json::json;
use tower_http::{
    cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer},
    trace::TraceLayer,
};

use logisticos_auth::jwt::JwtService;

use crate::{
    api_keys::{carries_key, key_in, key_may_reach, ApiKeys, KeyError, KeySession},
    company_gate::{self, applicant_may_reach, platform_may_reach, refusal, REDIS_TIMEOUT},
    config::Config,
    proxy::{
        path::{is_ambiguous_path, upstream_url},
        ProxyClient,
    },
    ratelimit::{
        check_public_rate_limit, check_rate_limit, class_bucket, client_ip, diner_bucket,
        key_bucket, limit_for_tier, parse_trusted_ips, public_bucket, staff_bucket, PublicClass,
    },
    registry::{McpRegistry, seed_platform_servers},
};

#[derive(Clone)]
pub struct AppState {
    pub proxy:    Arc<ProxyClient>,
    pub redis:    Arc<redis::Client>,
    pub jwt:      Arc<JwtService>,
    pub registry: Arc<McpRegistry>,
    pub cfg:      Arc<Config>,
    pub trusted_server_ips: Arc<Vec<IpAddr>>,
    pub api_keys: Arc<ApiKeys>,
}

pub async fn run() -> anyhow::Result<()> {
    let cfg = Config::load()?;
    logisticos_tracing::init(logisticos_tracing::TracingConfig {
        service_name: "api-gateway",
        env: &cfg.app.env,
        otlp_endpoint: None,
        log_level: None,
    })?;

    let redis_client = redis::Client::open(cfg.redis.url.clone())?;
    // Routing table: built-in LogisticOS table unless GATEWAY__ROUTES_FILE is
    // set. An invalid routes file aborts boot here rather than 404ing live.
    let routes = cfg
        .gateway
        .load_routes()
        .map_err(|e| anyhow::anyhow!("invalid gateway routes configuration: {e}"))?;
    match cfg.gateway.routes_file.as_deref().filter(|p| !p.trim().is_empty()) {
        Some(path) => tracing::info!(routes_file = %path, rules = routes.rules().len(), "gateway routing loaded from file"),
        None => tracing::info!(rules = routes.rules().len(), "gateway routing: built-in LogisticOS table"),
    }
    for rule in routes.rules() {
        if rule.upstream.url(&cfg.services).is_none() {
            tracing::warn!(prefix = %rule.prefix, upstream = %rule.upstream,
                "route targets an optional upstream with no URL configured; it will 404");
        }
    }
    let proxy_client = Arc::new(ProxyClient::with_routes(cfg.services.clone(), routes));
    let jwt_service = Arc::new(JwtService::new(
        &cfg.auth.jwt_secret,
        cfg.auth.jwt_expiry_seconds,
        cfg.auth.refresh_token_expiry_seconds,
    ));

    let mut registry = McpRegistry::new();
    seed_platform_servers(&mut registry, &cfg.services);

    let trusted_server_ips = parse_trusted_ips(
        cfg.rate_limit.trusted_server_ips.as_deref().unwrap_or_default(),
    );

    let state = AppState {
        proxy:    proxy_client,
        redis:    Arc::new(redis_client),
        jwt:      jwt_service,
        registry: Arc::new(registry),
        cfg:      Arc::new(cfg.clone()),
        trusted_server_ips: Arc::new(trusted_server_ips),
        api_keys: Arc::new(ApiKeys::new(&cfg.services.identity_url)),
    };

    // Build CORS layer from config.
    // APP__CORS_ALLOWED_ORIGINS=* (dev) or comma-separated origins (prod).
    let cors = build_cors_layer(&cfg.app.cors_allowed_origins);

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/mcp/servers", get(list_mcp_servers))
        .route("/mcp/tools", get(list_mcp_tools))
        .fallback(axum::routing::any(proxy_handler))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr: SocketAddr = format!("{}:{}", cfg.app.host, cfg.app.port).parse()?;
    tracing::info!(addr = %addr, "api-gateway listening");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Proxy handler — JWT auth + rate limiting + forwarding
// ---------------------------------------------------------------------------

async fn proxy_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    req: Request<Body>,
) -> Response {
    // CORS preflight — OPTIONS must never hit auth or proxy logic.
    // CorsLayer adds the Access-Control-* headers; we just need to
    // short-circuit here so the handler doesn't return 401.
    if req.method() == Method::OPTIONS {
        return StatusCode::NO_CONTENT.into_response();
    }

    // Every check below reads the raw path, so refuse one that could be
    // forwarded as something else.
    if is_ambiguous_path(req.uri().path()) {
        return invalid_path();
    }

    // 1. Extract JWT from Authorization: Bearer <token>
    let auth_header = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned);

    // Public paths that skip authentication entirely.
    let path = req.uri().path();
    let is_public = path.starts_with("/v1/tracking/public/")
        // Tenant branding, fetched before sign-in so the login screen can carry
        // the tenant's colours. Requiring a token here would mean a white-label
        // app can only look like itself *after* you are already inside it.
        || path.starts_with("/v1/public/")
        // Product photos. An <img> tag cannot send an Authorization header, so
        // gating these would mean no pictures anywhere in the storefront or the
        // customer app. The path carries only UUIDs and the response is image
        // bytes — no other item data is exposed.
        || path.starts_with("/v1/omnideliv/public/")
        // Scanning a table QR. A diner has no account and never will, so this
        // one write is reachable by anyone who can photograph a sticker -- the
        // token in the path IS the credential, and the service bounds it with
        // `orderable_now`, a live-session cap and a per-token/per-IP rate limit.
        //
        // Without this the whole feature is unreachable through the public
        // entry point: `diner_may_reach` allowlists this same path, but it runs
        // AFTER token validation, so a request carrying no token 401s here and
        // never gets that far.
        || (path.starts_with("/v1/omnideliv/tables/") && path.ends_with("/session"))
        || path == "/v1/auth/login"
        || path == "/v1/auth/refresh"
        // Ends the sign-in the refresh token in the body belongs to.
        || path == "/v1/auth/logout"
        || path == "/v1/auth/signup"
        || path == "/v1/auth/otp/send"
        || path == "/v1/auth/otp/verify"
        || path == "/v1/auth/forgot-password"
        || path == "/v1/auth/reset-password"
        // Connector webhook endpoints — HMAC is the auth mechanism; no JWT expected.
        || path.starts_with("/v1/connectors/shopify/")
        || path.starts_with("/v1/connectors/woocommerce/")
        // Network International payment webhook — NI's servers cannot hold a
        // LogisticOS session; authenticated by NI's own webhook signature,
        // verified inside the payments service handler.
        || path.starts_with("/v1/payments/webhooks/");

    let key_session = match key_in(req.headers()) {
        Some(key) if !is_public => match key_session(&state, key, peer_addr.ip(), req.headers()).await {
            Ok(session) if key_may_reach(req.method().as_str(), path) => Some(session),
            Ok(_) => {
                return refusal(
                    StatusCode::FORBIDDEN,
                    "API_KEY_NOT_ALLOWED",
                    "An API key cannot be used here. It books, reads and cancels shipments.",
                );
            }
            Err(refused) => return *refused,
        },
        _ => None,
    };
    let auth_header = key_session.as_ref().map(|k| k.access_token.clone()).or(auth_header);

    // `tenant_id` is what upstreams are told; platform staff have no company.
    // `company` is the one whose state is looked up.
    let (tenant_id, subscription_tier, diner_session, staff_id, company) = if is_public {
        (Some(String::from("public")), String::from("starter"), None, None, None)
    } else {
        let token = match auth_header {
            Some(t) => t,
            None => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "Missing Authorization header"})),
                )
                    .into_response();
            }
        };
        match state.jwt.validate_any_access_token(&token) {
            Ok(token_data) if token_data.claims.platform => {
                if !platform_may_reach(path) {
                    return refusal(
                        StatusCode::FORBIDDEN,
                        "PLATFORM_SESSION",
                        "You are signed in to the platform. Sign in to your company instead.",
                    );
                }
                let claims = token_data.claims;
                (None, claims.subscription_tier, None, Some(claims.user_id), None)
            }
            Ok(token_data) => {
                let claims = token_data.claims;

                if platform_may_reach(path) {
                    return refusal(
                        StatusCode::FORBIDDEN,
                        "COMPANY_SESSION",
                        "You are signed in to a company. Sign in to the platform instead.",
                    );
                }

                // An anonymous diner is bounded here, at the one place that sees
                // every request before it is routed. The token is minted from a
                // code printed on vinyl in a public room, and it is signed with
                // the shared platform secret — so it is structurally valid at
                // EVERY service, not just the one that minted it.
                //
                // It carries no permissions, but that alone is not a control:
                // most handlers on this platform are gated by `require_auth`
                // only, so "no permissions" still reaches every route that never
                // checks one. Deny by default, allowlist the dine-in path.
                if claims.table_session
                    && !crate::proxy::diner_may_reach(req.method().as_str(), path)
                {
                    tracing::warn!(
                        %path, method = %req.method(),
                        tenant_id = %claims.tenant_id,
                        "table-session principal refused a path outside the dine-in allowlist",
                    );
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error": "This session cannot access that resource"})),
                    )
                        .into_response();
                }

                if claims.onboarding && !applicant_may_reach(req.method().as_str(), path) {
                    return refusal(
                        StatusCode::FORBIDDEN,
                        "COMPANY_UNDER_REVIEW",
                        "This company is not approved yet.",
                    );
                }

                // A diner's `user_id` is its table session.
                let diner_session = claims.table_session.then_some(claims.user_id);
                (
                    Some(claims.tenant_id.to_string()),
                    claims.subscription_tier,
                    diner_session,
                    None,
                    Some(claims.tenant_id),
                )
            }
            Err(_) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "Invalid or expired token"})),
                )
                    .into_response();
            }
        }
    };

    // 2. Rate limiting via Redis. Public, diner and platform requests share no
    // tenant counter.
    let bucket = if is_public {
        let client = client_ip(peer_addr.ip(), req.headers());
        Some(public_bucket(path, client, &state.trusted_server_ips))
    } else if let Some(staff_id) = staff_id {
        Some(staff_bucket(staff_id))
    } else if let (Some(key), Some(company)) = (&key_session, company) {
        Some(key_bucket(&company.to_string(), key.key_id, &subscription_tier))
    } else {
        diner_session
            .zip(company)
            .map(|(session, company)| diner_bucket(&company.to_string(), session))
    };
    let limit = bucket
        .as_ref()
        .map_or_else(|| limit_for_tier(&subscription_tier), |b| b.limit);

    // One connection for the counters and the company's state.
    let mut redis = bounded(state.redis.get_multiplexed_async_connection())
        .await
        .map_err(|e| tracing::warn!(err = %e, "Redis unreachable — allowing request"))
        .ok();

    let mut rate = (true, 0, 60);
    if let Some(conn) = redis.as_mut() {
        let counted = bounded(async {
            match &bucket {
                Some(b) => check_public_rate_limit(conn, b).await,
                None => {
                    let tenant = tenant_id.as_deref().unwrap_or_default();
                    check_rate_limit(conn, tenant, &subscription_tier).await
                }
            }
        })
        .await;
        match counted {
            Ok(r) => rate = r,
            Err(e) => tracing::warn!(err = %e, "Rate limit Redis error — allowing request"),
        }
    }
    let (allowed, remaining, reset_in) = rate;

    if !allowed {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "Rate limit exceeded",
                "retry_after_seconds": reset_in
            })),
        )
            .into_response();
        // Tenant refusals have always reported a limit of 0.
        let reported = if bucket.is_some() { limit } else { 0 };
        insert_rate_limit_headers(resp.headers_mut(), reported, remaining, reset_in, &subscription_tier);
        return resp;
    }

    if let (Some(conn), Some(company)) = (redis.as_mut(), company) {
        let looked_up = bounded(company_gate::company_refusal(
            conn,
            company,
            req.method().as_str(),
            path,
        ))
        .await;
        match looked_up {
            Ok(Some(refused)) => return refused,
            Ok(None) => {}
            Err(e) => tracing::warn!(err = %e, "Company state Redis error — allowing request"),
        }
    }

    // 3. Resolve upstream.
    let upstream_base = match state.proxy.resolve_upstream(path) {
        Some(u) => u.to_owned(),
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "No upstream service found for this path"})),
            )
                .into_response();
        }
    };

    // 4. Forward request to upstream service.
    let Some(upstream_url) = upstream_url(&upstream_base, req.uri()) else {
        return invalid_path();
    };
    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            // Was silent: a too-large or cut-off upload left no trace anywhere.
            tracing::warn!(err = %e, upstream = %upstream_url, "request body could not be read");
            return (StatusCode::BAD_REQUEST, Json(json!({"error": "Failed to read request body"}))).into_response();
        }
    };

    let mut upstream_req: reqwest::RequestBuilder = state
        .proxy
        .client
        .request(map_method(&method), upstream_url.clone())
        .body(body_bytes);

    // Forward safe headers; inject X-Tenant-Id for downstream services.
    // x-forwarded-for is skipped here and rebuilt explicitly below (appending
    // the connecting peer) rather than passed through as-is.
    for (name, value) in headers.iter() {
        // x-tenant-id is also skipped: `.header()` appends, so a client-supplied
        // value would reach upstreams ahead of the one injected below.
        if is_hop_by_hop(name)
            || name.as_str() == "x-forwarded-for"
            || name.as_str() == "x-tenant-id"
            || carries_key(name, value)
        {
            continue;
        }
        if let Ok(v) = value.to_str() {
            upstream_req = upstream_req.header(name.as_str(), v);
        }
    }
    if let Some(key) = &key_session {
        upstream_req = upstream_req.bearer_auth(&key.access_token);
    }
    if let Some(tenant_id) = &tenant_id {
        upstream_req = upstream_req.header("X-Tenant-Id", tenant_id);
    }

    // Append the connecting peer to X-Forwarded-For (standard proxy chain
    // semantics) so downstream services — e.g. the remote MCP audit trail
    // in ai-layer — can attribute a request to a real client IP. Note this
    // is the gateway's own peer address; if a CDN/LB sits in front of the
    // gateway in a given environment, that hop's address is what lands here
    // unless it already stamped its own X-Forwarded-For (in which case we
    // append rather than overwrite).
    let forwarded_for = match headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        Some(existing) => format!("{existing}, {}", peer_addr.ip()),
        None => peer_addr.ip().to_string(),
    };
    upstream_req = upstream_req.header("X-Forwarded-For", forwarded_for);

    let upstream_resp = match upstream_req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(err = %e, upstream = %upstream_url, "Upstream request failed");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": "Upstream service unavailable"})),
            )
                .into_response();
        }
    };

    // 5. Stream upstream response back to client.
    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let upstream_headers = upstream_resp.headers().clone();
    let resp_bytes = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(err = %e, "Failed to read upstream response body");
            return (StatusCode::BAD_GATEWAY, Json(json!({"error": "Failed to read upstream response"}))).into_response();
        }
    };

    // Build response with status
    let mut response = Response::builder().status(status);

    // Copy safe headers from upstream response
    for (name, value) in upstream_headers.iter() {
        // Use is_hop_by_hop_str instead of is_hop_by_hop because name is reqwest::HeaderName,
        // not axum::http::HeaderName
        if !is_hop_by_hop_str(name.as_str()) {
            // Convert reqwest header values to axum-compatible types
            match value.to_str() {
                Ok(value_str) => {
                    match HeaderName::from_bytes(name.as_ref()) {
                        Ok(axum_name) => {
                            match HeaderValue::from_str(value_str) {
                                Ok(axum_value) => {
                                    response = response.header(axum_name, axum_value);
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        header_name = %name,
                                        header_value = %value_str,
                                        err = %e,
                                        "Failed to convert header value to axum HeaderValue"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                header_name = %name,
                                err = %e,
                                "Failed to convert header name to axum HeaderName"
                            );
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        header_name = %name,
                        err = %e,
                        "Failed to convert header value to string"
                    );
                }
            }
        }
    }

    // Add rate limit headers
    if let Ok(v) = HeaderValue::from_str(&limit.to_string()) {
        response = response.header("X-RateLimit-Limit", v);
    }
    if let Ok(v) = HeaderValue::from_str(&remaining.to_string()) {
        response = response.header("X-RateLimit-Remaining", v);
    }
    if let Ok(v) = HeaderValue::from_str(&reset_in.to_string()) {
        response = response.header("X-RateLimit-Reset", v);
    }

    // Build the final response
    let resp_bytes_len = resp_bytes.len();
    tracing::debug!(
        status = %status,
        resp_bytes_len = %resp_bytes_len,
        "Building response with body"
    );
    match response.body(Body::from(resp_bytes)) {
        Ok(r) => {
            tracing::debug!(status = %status, "Response built successfully");
            r.into_response()
        }
        Err(e) => {
            tracing::error!(
                err = %e,
                status = %status,
                resp_bytes_len = %resp_bytes_len,
                "Failed to build response body"
            );
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "Response build error"}))).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// MCP registry endpoints
// ---------------------------------------------------------------------------

async fn list_mcp_servers(State(state): State<AppState>) -> impl IntoResponse {
    let servers: Vec<_> = state
        .registry
        .all_tools()
        .into_iter()
        .map(|(svc, tool)| json!({"service": svc, "tool": tool.name, "description": tool.description}))
        .collect();
    Json(json!({"servers": servers}))
}

async fn list_mcp_tools(State(state): State<AppState>) -> impl IntoResponse {
    let tools: Vec<_> = state
        .registry
        .all_tools()
        .into_iter()
        .map(|(svc, tool)| json!({
            "service": svc,
            "name": tool.name,
            "description": tool.description,
            "input_schema": tool.input_schema,
        }))
        .collect();
    Json(json!({"tools": tools, "count": tools.len()}))
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    let redis_ok = state
        .redis
        .get_multiplexed_async_connection()
        .await
        .map(|_| true)
        .unwrap_or(false);
    let status = if redis_ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(json!({"status": if redis_ok {"ok"} else {"degraded"}, "redis": redis_ok})))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A Redis call that does not answer in time counts as failed.
async fn bounded<T, E: Into<anyhow::Error>>(
    call: impl Future<Output = Result<T, E>>,
) -> anyhow::Result<T> {
    tokio::time::timeout(REDIS_TIMEOUT, call)
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
        .map_err(Into::into)
}

/// What an API key stands for, or the answer to send instead.
async fn key_session(
    state: &AppState,
    key: &str,
    peer: IpAddr,
    headers: &HeaderMap,
) -> Result<KeySession, Box<Response>> {
    if let Some(session) = state.api_keys.recent(key) {
        return Ok(session);
    }
    let bucket = class_bucket(PublicClass::ApiKey, client_ip(peer, headers), &state.trusted_server_ips);
    let counted = bounded(async {
        let mut redis = state.redis.get_multiplexed_async_connection().await?;
        check_public_rate_limit(&mut redis, &bucket).await
    })
    .await;
    match counted {
        Ok((false, _, _)) => {
            return Err(Box::new(refusal(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "Too many API keys tried from this address. Wait a minute.",
            )));
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(err = %e, "Rate limit Redis error — allowing request"),
    }
    state.api_keys.exchange(key).await.map_err(|e| {
        Box::new(match e {
            KeyError::Invalid => refusal(
                StatusCode::UNAUTHORIZED,
                "API_KEY_INVALID",
                "This API key does not exist, has ended or was revoked.",
            ),
            KeyError::Unavailable => refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "API_KEY_UNCHECKED",
                "The API key could not be checked. Try again shortly.",
            ),
        })
    })
}

fn invalid_path() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": "Invalid request path"}))).into_response()
}

fn map_method(m: &Method) -> reqwest::Method {
    reqwest::Method::from_bytes(m.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET)
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    is_hop_by_hop_str(name.as_str())
}

fn is_hop_by_hop_str(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "proxy-authenticate" | "proxy-authorization"
        | "te" | "trailers" | "transfer-encoding" | "upgrade"
    )
}

fn insert_rate_limit_headers(
    headers: &mut HeaderMap,
    limit: u64,
    remaining: u64,
    reset_in: u64,
    _tier: &str,
) {
    if let Ok(v) = HeaderValue::from_str(&limit.to_string()) {
        headers.insert("X-RateLimit-Limit", v);
    }
    if let Ok(v) = HeaderValue::from_str(&remaining.to_string()) {
        headers.insert("X-RateLimit-Remaining", v);
    }
    if let Ok(v) = HeaderValue::from_str(&reset_in.to_string()) {
        headers.insert("X-RateLimit-Reset", v);
    }
}

/// Build a CorsLayer from a comma-separated allowed-origins string.
///
/// - `"*"` → permissive (any origin); suitable for dev/staging.
/// - Anything else → exact match list; ONLY those origins are allowed.
///
/// All common methods and headers used by the portals and the mobile apps
/// are explicitly permitted so preflight requests succeed.
fn build_cors_layer(origins_cfg: &str) -> CorsLayer {
    let methods = AllowMethods::list([
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
    ]);

    let headers = AllowHeaders::list([
        axum::http::header::AUTHORIZATION,
        axum::http::header::CONTENT_TYPE,
        axum::http::header::ACCEPT,
        axum::http::header::ORIGIN,
        axum::http::HeaderName::from_static("x-logisticos-client"),
        axum::http::HeaderName::from_static("x-tenant-id"),
        axum::http::HeaderName::from_static("x-request-id"),
    ]);

    let trimmed = origins_cfg.trim();

    if trimmed == "*" {
        return CorsLayer::permissive()
            .allow_methods(methods)
            .allow_headers(headers);
    }

    let allowed: Vec<axum::http::HeaderValue> = trimmed
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|origin| axum::http::HeaderValue::from_str(origin).ok())
        .collect();

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed))
        .allow_methods(methods)
        .allow_headers(headers)
        .allow_credentials(true)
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
    tracing::info!("shutdown signal received");
}
