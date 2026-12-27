//! Company states and platform sessions, as functions and through the real
//! gateway.
//!
//! Its own test binary because `bootstrap::run()` reads process-global env vars.
//! Redis is a stand-in that knows what the gateway sends. A company can be told
//! to lose its connection or to get no answer, so that tests running side by side
//! do not disturb each other.

use std::{
    collections::{HashMap, HashSet},
    net::TcpListener,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use logisticos_api_gateway::{
    company_gate::{applicant_may_reach, platform_may_reach, starts_new_work},
    proxy::path::is_ambiguous_path,
};
use logisticos_auth::{claims::Claims, jwt::JwtService};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

// ── The three rules ──────────────────────────────────────────────────────────

const NEW_WORK: [&str; 20] = [
    "/v1/shipments",
    "/v1/shipments/bulk",
    "/v1/shipments/home",
    "/v1/shipments/home/waitlist",
    "/v1/shipments/home/waitlist/1e9f/claim",
    "/v1/box-orders",
    "/v1/marketplace/bookings",
    "/v1/marketplace/listings",
    "/v1/marketplace/admin/listings",
    "/v1/omnideliv/orders/checkout",
    "/v1/omnideliv/mesh/run",
    "/v1/omnideliv/vendors/apply",
    "/v1/invitations",
    "/v1/invitations/1e9f/renew",
    "/v1/users",
    "/v1/users/1e9f/invite-link",
    "/v1/drivers",
    "/v1/field-ops/couriers/register",
    "/v1/carriers",
    "/v1/store-partners",
];

#[test]
fn every_listed_path_starts_new_work_when_posted() {
    for path in NEW_WORK {
        assert!(starts_new_work("POST", path), "{path}");
        for method in ["GET", "PUT", "PATCH", "DELETE", "HEAD"] {
            assert!(!starts_new_work(method, path), "{method} {path}");
        }
    }
}

#[test]
fn another_spelling_of_a_listed_path_is_still_new_work() {
    for path in [
        "/v1/shipments/",
        "/v1//shipments",
        "//v1/shipments//",
        "/v1/%73hipments",
        "/v1/shipments/%62ulk",
        "/v1/users/1e9f/invite%2Dlink/",
        "/v1/users/%31e9f/invite-link",
    ] {
        assert!(starts_new_work("POST", path), "{path}");
    }
}

#[test]
fn spellings_that_resolve_to_another_path_never_get_that_far() {
    for path in [
        "/v1/./shipments",
        "/v1/x/../shipments",
        "/v1/x/%2e%2e/shipments",
        "/v1%2fshipments",
        "/v1\\shipments",
    ] {
        assert!(is_ambiguous_path(path), "{path}");
    }
}

#[test]
fn work_already_accepted_can_be_finished() {
    for (method, path) in [
        ("PUT", "/v1/tasks/x/complete"),
        ("POST", "/v1/tasks/x/arrive"),
        ("POST", "/v1/location"),
        ("POST", "/v1/shipments/x/cancel"),
        ("POST", "/v1/box-orders/x/ready"),
        ("POST", "/v1/driver-cash/x/hand-ins"),
        ("POST", "/v1/subscriptions/checkout"),
        ("GET", "/v1/shipments"),
        ("POST", "/v1/shipments/quote"),
        ("POST", "/v1/shipments/price"),
        ("POST", "/v1/shipments/home/quote"),
        ("POST", "/v1/omnideliv/tables/abc/session"),
        ("POST", "/v1/invitations/renew"),
        ("POST", "/v1/invitations/a/b/renew"),
        ("POST", "/v1/users/invite-link"),
        ("POST", "/v1/users//invite-link"),
        ("POST", "/v1/shipmentsx"),
        ("POST", "/v1/Shipments"),
    ] {
        assert!(!starts_new_work(method, path), "{method} {path}");
    }
}

#[test]
fn a_platform_session_has_one_prefix() {
    for path in ["/v1/platform", "/v1/platform/", "/v1/platform/companies/1e9f/close"] {
        assert!(platform_may_reach(path), "{path}");
    }
    for path in [
        "/v1/platformer",
        "/v1/platform-x/me",
        "/v1/Platform/me",
        "/v1/%70latform/me",
        "//v1/platform",
        "/platform",
        "/v1/users/me",
        "/mcp",
        "/",
    ] {
        assert!(!platform_may_reach(path), "{path}");
    }
}

#[test]
fn an_applicant_reaches_the_listed_paths() {
    for (method, path) in [
        ("GET", "/v1/tenants/me"),
        ("GET", "/v1/tenants/me/branding"),
        ("POST", "/v1/tenants/me/finalize"),
        ("GET", "/v1/users/me"),
        ("PUT", "/v1/users/me"),
        ("POST", "/v1/users/me/phone/code"),
        ("POST", "/v1/auth/verify-email"),
        ("POST", "/v1/auth/send-verification-email"),
    ] {
        assert!(applicant_may_reach(method, path), "{method} {path}");
    }
}

#[test]
fn an_applicant_reaches_nothing_else() {
    for (method, path) in [
        ("PUT", "/v1/tenants/me"),
        ("POST", "/v1/tenants/me"),
        ("PUT", "/v1/tenants/me/branding"),
        ("GET", "/v1/tenants/me/finalize"),
        ("GET", "/v1/tenants/me/"),
        ("GET", "/v1//tenants/me"),
        ("GET", "/v1/tenants/%6De"),
        ("GET", "/v1/tenants/me/vendor-signup"),
        ("GET", "/v1/users"),
        ("POST", "/v1/users"),
        ("GET", "/v1/users/meow"),
        ("GET", "/v1/users/me/"),
        ("GET", "/v1/users/me//x"),
        ("GET", "/v1/auth/verify-email"),
        ("GET", "/v1/auth/send-verification-email"),
        ("POST", "/v1/auth/verify-email/"),
        ("POST", "/v1/auth/verify-email/x"),
        ("POST", "/v1/auth/%76erify-email"),
        ("POST", "/v1/auth/send-verification-emails"),
        ("POST", "/v1/subscriptions/checkout"),
        ("POST", "/v1/push-tokens"),
        ("POST", "/v1/shipments"),
        ("GET", "/v1/shipments"),
    ] {
        assert!(!applicant_may_reach(method, path), "{method} {path}");
    }
}

// ── Through the gateway ──────────────────────────────────────────────────────

const SECRET: &str = "company-gate-test-secret-company-gate-test-secret";

#[derive(Default)]
struct Redis {
    counters: HashMap<String, u64>,
    /// Company id to the word stored for it.
    blocked: HashMap<String, String>,
    /// Companies whose commands close the connection.
    dropped: HashSet<Uuid>,
    /// Companies whose commands are never answered.
    silent: HashSet<Uuid>,
}

type Store = Arc<Mutex<Redis>>;

struct Harness {
    gateway: String,
    jwt: JwtService,
    redis: Store,
}

static HARNESS: OnceLock<Harness> = OnceLock::new();

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port()
}

async fn serve_redis(socket: tokio::net::TcpStream, store: Store) {
    let (read, mut write) = socket.into_split();
    let mut read = BufReader::new(read);
    // Replies held back between MULTI and EXEC.
    let mut queued: Option<Vec<String>> = None;
    loop {
        // A command is `*<n>` followed by n bulk strings, `$<len>` then bytes.
        let mut line = String::new();
        if read.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let parts: usize = line.trim().trim_start_matches('*').parse().expect("array");
        let mut args = Vec::with_capacity(parts);
        for _ in 0..parts {
            let mut len = String::new();
            read.read_line(&mut len).await.expect("length");
            let len: usize = len.trim().trim_start_matches('$').parse().expect("bulk");
            let mut bytes = vec![0; len + 2];
            read.read_exact(&mut bytes).await.expect("bytes");
            bytes.truncate(len);
            args.push(String::from_utf8(bytes).expect("utf8"));
        }
        let command = args.join(" ");
        let (drop_it, silent) = {
            let s = store.lock().expect("lock");
            let names = |set: &HashSet<Uuid>| set.iter().any(|id| command.contains(&id.to_string()));
            (names(&s.dropped), names(&s.silent))
        };
        if drop_it {
            return;
        }
        if silent {
            std::future::pending::<()>().await;
        }
        let reply = match args[0].to_ascii_uppercase().as_str() {
            "INCRBY" => {
                let key = args[1].rsplit_once(':').expect("windowed key").0.to_owned();
                let mut s = store.lock().expect("lock");
                let n = s.counters.entry(key).or_default();
                *n += 1;
                format!(":{n}\r\n")
            }
            "EXPIRE" => ":1\r\n".to_owned(),
            "TTL" => ":42\r\n".to_owned(),
            "HGET" => {
                assert_eq!(args[1], "platform:blocked_companies");
                match store.lock().expect("lock").blocked.get(&args[2]) {
                    Some(word) => format!("${}\r\n{word}\r\n", word.len()),
                    None => "$-1\r\n".to_owned(),
                }
            }
            _ => "+OK\r\n".to_owned(),
        };
        let reply = match (args[0].to_ascii_uppercase().as_str(), queued.as_mut()) {
            ("MULTI", _) => {
                queued = Some(Vec::new());
                "+OK\r\n".to_owned()
            }
            ("EXEC", _) => {
                let held = queued.take().expect("MULTI");
                format!("*{}\r\n{}", held.len(), held.concat())
            }
            (_, Some(held)) => {
                held.push(reply);
                "+QUEUED\r\n".to_owned()
            }
            (_, None) => reply,
        };
        if write.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn start() -> Harness {
    let gateway_port = free_port();
    let upstream = TcpListener::bind("127.0.0.1:0").expect("bind upstream");
    upstream.set_nonblocking(true).expect("nonblocking");
    let redis = TcpListener::bind("127.0.0.1:0").expect("bind redis");
    redis.set_nonblocking(true).expect("nonblocking");
    let redis_port = redis.local_addr().expect("addr").port();

    // One stub answers for every service with the company it was told.
    let up = format!("http://{}", upstream.local_addr().expect("addr"));
    for s in [
        "identity", "cdp", "engagement", "order_intake", "dispatch", "driver_ops",
        "delivery_experience", "fleet", "hub_ops", "carrier", "pod", "payments",
        "analytics", "marketing", "business_logic", "ai_layer", "omnideliv", "field_ops",
    ] {
        std::env::set_var(format!("SERVICES__{}_URL", s.to_uppercase()), &up);
    }
    std::env::set_var("APP__HOST", "127.0.0.1");
    std::env::set_var("APP__PORT", gateway_port.to_string());
    std::env::set_var("APP__ENV", "test");
    std::env::set_var("APP__CORS_ALLOWED_ORIGINS", "*");
    std::env::set_var("AUTH__JWT_SECRET", SECRET);
    std::env::set_var("AUTH__JWT_EXPIRY_SECONDS", "3600");
    std::env::set_var("AUTH__REFRESH_TOKEN_EXPIRY_SECONDS", "86400");
    std::env::set_var("REDIS__URL", format!("redis://127.0.0.1:{redis_port}/"));

    let store = Store::default();
    let served = store.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
        rt.block_on(async move {
            let redis = tokio::net::TcpListener::from_std(redis).expect("redis listener");
            tokio::spawn(async move {
                while let Ok((socket, _)) = redis.accept().await {
                    tokio::spawn(serve_redis(socket, served.clone()));
                }
            });
            let upstream = tokio::net::TcpListener::from_std(upstream).expect("upstream listener");
            tokio::spawn(async move {
                let echo = |headers: axum::http::HeaderMap| async move {
                    headers
                        .get("x-tenant-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("none")
                        .to_owned()
                };
                axum::serve(upstream, axum::Router::new().fallback(echo)).await.ok();
            });
            if let Err(e) = logisticos_api_gateway::bootstrap::run().await {
                panic!("gateway exited: {e:#}");
            }
        });
    });

    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", gateway_port)).is_ok() {
            return Harness {
                gateway: format!("http://127.0.0.1:{gateway_port}"),
                jwt: JwtService::new(SECRET, 3600, 86_400),
                redis: store,
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("gateway never started listening");
}

fn h() -> &'static Harness {
    HARNESS.get_or_init(start)
}

fn redis() -> std::sync::MutexGuard<'static, Redis> {
    h().redis.lock().expect("lock")
}

fn issue(claims: Claims) -> String {
    h().jwt.issue_access_token(claims).expect("token")
}

fn member(company: Uuid) -> Claims {
    Claims::new(
        Uuid::new_v4(), company, "demo".into(), "starter".into(),
        "ops@example.test".into(), vec![], vec![], 600,
    )
}

fn user(company: Uuid) -> String {
    issue(member(company))
}

fn applicant(company: Uuid) -> String {
    issue(member(company).with_onboarding(true))
}

fn diner(company: Uuid) -> String {
    issue(Claims::for_table_session(Uuid::new_v4(), company, String::new(), String::new(), 600))
}

fn staff(id: Uuid) -> String {
    issue(Claims::for_platform(id, "staff@example.test".into(), "owner", 600))
}

/// A company the platform has marked with `word`.
fn marked(word: &str) -> Uuid {
    let company = Uuid::new_v4();
    redis().blocked.insert(company.to_string(), word.to_owned());
    company
}

struct Answer {
    status: u16,
    body: String,
}

impl Answer {
    fn code(&self) -> String {
        let value: serde_json::Value = serde_json::from_str(&self.body).unwrap_or_default();
        value["error"]["code"].as_str().unwrap_or_default().to_owned()
    }

    fn message(&self) -> String {
        let value: serde_json::Value = serde_json::from_str(&self.body).unwrap_or_default();
        value["error"]["message"].as_str().unwrap_or_default().to_owned()
    }
}

async fn send(method: &str, path: &str, token: Option<&str>) -> Answer {
    let url = format!("{}{path}", h().gateway);
    let mut request = reqwest::Client::new()
        .request(method.parse().expect("method"), url)
        .header("x-tenant-id", "chosen-by-the-caller")
        .timeout(Duration::from_secs(20));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.expect("send");
    Answer {
        status: response.status().as_u16(),
        body: response.text().await.expect("body"),
    }
}

fn assert_refused(answer: &Answer, status: u16, code: &str) {
    assert_eq!((answer.status, answer.code().as_str()), (status, code), "{}", answer.body);
    assert!(!answer.message().is_empty(), "{}", answer.body);
}

#[tokio::test]
async fn a_platform_session_reaches_the_platform_and_nothing_else() {
    let id = Uuid::new_v4();
    let token = staff(id);

    let ok = send("GET", "/v1/platform/me", Some(&token)).await;
    assert_eq!((ok.status, ok.body.as_str()), (200, "none"), "no company is named upstream");

    for path in ["/v1/users/me", "/v1/shipments", "/v1/platformer", "/mcp", "/v1/nowhere"] {
        let refused = send("GET", path, Some(&token)).await;
        assert_refused(&refused, 403, "PLATFORM_SESSION");
        assert_eq!(refused.message(), "You are signed in to the platform. Sign in to your company instead.");
    }

    // Read out before asserting: a failed assertion must not poison the lock.
    let (own, nil) = {
        let store = redis();
        let nil = Uuid::nil().to_string();
        (
            store.counters.get(&format!("ratelimit:platform:{id}")).copied(),
            store.counters.keys().any(|k| k.contains(&nil)),
        )
    };
    assert_eq!(own, Some(1), "a refused request is not counted");
    assert!(!nil, "nothing is counted against a company that does not exist");
}

#[tokio::test]
async fn a_platform_token_on_a_public_path_is_forwarded_as_anyone_is() {
    let id = Uuid::new_v4();
    let token = staff(id);
    for token in [Some(token.as_str()), None] {
        let answer = send("GET", "/v1/public/branding", token).await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "public"));
    }
    let counted = redis().counters.contains_key(&format!("ratelimit:platform:{id}"));
    assert!(!counted, "public requests are counted by address");
}

#[tokio::test]
async fn each_platform_person_has_their_own_counter() {
    let (busy, other) = (Uuid::new_v4(), Uuid::new_v4());
    redis().counters.insert(format!("ratelimit:platform:{busy}"), 1_000_000);
    assert_eq!(send("GET", "/v1/platform/me", Some(&staff(busy))).await.status, 429);
    assert_eq!(send("GET", "/v1/platform/me", Some(&staff(other))).await.status, 200);
}

#[tokio::test]
async fn a_company_session_stays_off_the_platform() {
    let company = Uuid::new_v4();
    for token in [user(company), diner(company), applicant(company)] {
        for path in ["/v1/platform", "/v1/platform/me", "/v1/platform/companies"] {
            assert_refused(&send("GET", path, Some(&token)).await, 403, "COMPANY_SESSION");
        }
    }
    let ok = send("GET", "/v1/users/me", Some(&user(company))).await;
    assert_eq!((ok.status, ok.body), (200, company.to_string()));
}

#[tokio::test]
async fn an_applicant_is_held_to_the_applicant_list() {
    let token = applicant(Uuid::new_v4());
    assert_eq!(send("GET", "/v1/tenants/me", Some(&token)).await.status, 200);
    assert_eq!(send("POST", "/v1/tenants/me/finalize", Some(&token)).await.status, 200);
    for path in ["/v1/auth/verify-email", "/v1/auth/send-verification-email"] {
        assert_eq!(send("POST", path, Some(&token)).await.status, 200, "{path}");
    }
    for (method, path) in [("GET", "/v1/shipments"), ("POST", "/v1/users"), ("PUT", "/v1/tenants/me/branding")] {
        assert_refused(&send(method, path, Some(&token)).await, 403, "COMPANY_UNDER_REVIEW");
    }
}

#[tokio::test]
async fn a_closed_company_is_signed_out_everywhere() {
    let company = marked("closed");
    for token in [user(company), diner(company)] {
        for path in ["/v1/omnideliv/orders", "/v1/omnideliv/catalog/search"] {
            assert_refused(&send("GET", path, Some(&token)).await, 401, "COMPANY_CLOSED");
        }
    }
    assert_refused(&send("GET", "/v1/users/me", Some(&applicant(company))).await, 401, "COMPANY_CLOSED");
    let public = send("GET", "/v1/public/branding", Some(&user(company))).await;
    assert_eq!(public.status, 200, "public paths are not asked about a company");
}

#[tokio::test]
async fn a_restricted_company_takes_nothing_new_and_finishes_what_it_has() {
    let company = marked("restricted");
    for path in NEW_WORK {
        let refused = send("POST", path, Some(&user(company))).await;
        assert_refused(&refused, 403, "COMPANY_RESTRICTED");
        assert_eq!(
            refused.message(),
            "This company cannot take new orders right now. Work already accepted can be finished."
        );
    }
    let checkout = send("POST", "/v1/omnideliv/orders/checkout", Some(&diner(company))).await;
    assert_refused(&checkout, 403, "COMPANY_RESTRICTED");

    for (method, path) in [
        ("PUT", "/v1/tasks/x/complete"),
        ("POST", "/v1/tasks/x/arrive"),
        ("POST", "/v1/location"),
        ("POST", "/v1/driver-cash/x/hand-ins"),
        ("POST", "/v1/subscriptions/checkout"),
        ("GET", "/v1/shipments"),
    ] {
        assert_eq!(send(method, path, Some(&user(company))).await.status, 200, "{method} {path}");
    }
}

#[tokio::test]
async fn an_unknown_word_blocks_nothing() {
    for word in ["paused", "CLOSED", ""] {
        let company = marked(word);
        assert_eq!(send("POST", "/v1/shipments", Some(&user(company))).await.status, 200, "{word:?}");
    }
}

#[tokio::test]
async fn a_failing_redis_lets_requests_through() {
    let company = marked("closed");
    redis().dropped.insert(company);
    assert_eq!(send("POST", "/v1/shipments", Some(&user(company))).await.status, 200);
}

#[tokio::test]
async fn a_silent_redis_does_not_hold_requests() {
    let company = marked("closed");
    redis().silent.insert(company);
    let started = Instant::now();
    assert_eq!(send("POST", "/v1/shipments", Some(&user(company))).await.status, 200);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}
