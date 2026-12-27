//! Which counter a request is charged to, through the real gateway.
//!
//! Its own test binary because `bootstrap::run()` reads process-global env vars
//! and the `integration` binary deliberately runs with Redis down. Here Redis is
//! a stand-in that knows the three commands the limiter sends. It drops the
//! window number off each key, so a test cannot straddle a minute boundary.

use std::{
    collections::HashMap,
    net::TcpListener,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use logisticos_auth::{claims::Claims, jwt::JwtService};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

const SECRET: &str = "diner-limit-test-secret-diner-limit-test-secret";

type Counters = Arc<Mutex<HashMap<String, u64>>>;

struct Harness {
    gateway: String,
    jwt: JwtService,
    counters: Counters,
}

static HARNESS: OnceLock<Harness> = OnceLock::new();

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port()
}

async fn serve_redis(socket: tokio::net::TcpStream, counters: Counters) {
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
        let reply = match args[0].to_ascii_uppercase().as_str() {
            "INCRBY" => {
                let key = args[1].rsplit_once(':').expect("windowed key").0.to_owned();
                let mut counters = counters.lock().expect("lock");
                let n = counters.entry(key).or_default();
                *n += 1;
                format!(":{n}\r\n")
            }
            "EXPIRE" => ":1\r\n".to_owned(),
            "TTL" => ":42\r\n".to_owned(),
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

    // One stub answers for every service: an admitted request is a 200.
    let up = format!("http://{}", upstream.local_addr().expect("addr"));
    for s in [
        "identity", "cdp", "engagement", "order_intake", "dispatch", "driver_ops",
        "delivery_experience", "fleet", "hub_ops", "carrier", "pod", "payments",
        "analytics", "marketing", "business_logic", "ai_layer", "omnideliv",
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

    let counters = Counters::default();
    let served = counters.clone();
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
                axum::serve(upstream, axum::Router::new().fallback(|| async { "ok" })).await.ok();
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
                counters,
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("gateway never started listening");
}

fn h() -> &'static Harness {
    HARNESS.get_or_init(start)
}

fn diner(tenant: Uuid) -> (Uuid, String) {
    let session = Uuid::new_v4();
    let claims = Claims::for_table_session(session, tenant, String::new(), String::new(), 600);
    (session, h().jwt.issue_access_token(claims).expect("token"))
}

fn console(tenant: Uuid) -> String {
    let claims = Claims::new(
        Uuid::new_v4(), tenant, "demo".into(), "starter".into(),
        "ops@example.test".into(), vec![], vec![], 600,
    );
    h().jwt.issue_access_token(claims).expect("token")
}

async fn get(client: &reqwest::Client, path: &str, token: &str) -> reqwest::Response {
    client
        .get(format!("{}{path}", h().gateway))
        .bearer_auth(token)
        .send()
        .await
        .expect("send")
}

async fn status(token: &str) -> u16 {
    get(&reqwest::Client::new(), "/v1/omnideliv/orders", token).await.status().as_u16()
}

/// Returns how many of `n` requests were refused.
async fn flood(token: &str, n: usize) -> usize {
    let client = reqwest::Client::new();
    let mut refused = 0;
    for _ in 0..n {
        if get(&client, "/v1/omnideliv/orders", token).await.status() == 429 {
            refused += 1;
        }
    }
    refused
}

fn count(key: &str) -> u64 {
    h().counters.lock().expect("lock").get(key).copied().unwrap_or(0)
}

fn set(key: String, value: u64) {
    h().counters.lock().expect("lock").insert(key, value);
}

#[tokio::test]
async fn a_diner_flood_leaves_the_tenants_consoles_and_other_diners_alone() {
    let tenant = Uuid::new_v4();
    let (_, noisy) = diner(tenant);
    let (_, quiet) = diner(tenant);

    let refused = flood(&noisy, 150).await;
    assert_eq!(status(&console(tenant)).await, 200, "the tenant's console is unaffected");
    assert_eq!(status(&quiet).await, 200, "so is another diner");
    assert_eq!(refused, 90, "one session gets 60 a minute");
    assert_eq!(count(&format!("ratelimit:tenant:{tenant}")), 1, "only the console's request");
    assert_eq!(
        count(&format!("ratelimit:diner:tenant:{tenant}")),
        61,
        "refused requests do not use up the diners' shared ceiling",
    );
}

#[tokio::test]
async fn the_diners_of_a_tenant_share_a_ceiling() {
    let tenant = Uuid::new_v4();
    set(format!("ratelimit:diner:tenant:{tenant}"), 5_999);
    let (_, first) = diner(tenant);
    let (_, second) = diner(tenant);

    assert_eq!(status(&first).await, 200, "the 6000th request");
    assert_eq!(status(&second).await, 429, "a fresh session does not get past it");
    assert_eq!(status(&console(tenant)).await, 200);
    assert_eq!(status(&diner(Uuid::new_v4()).1).await, 200, "another tenant's diners");
}

#[tokio::test]
async fn a_user_token_is_counted_against_its_tenant_as_before() {
    let tenant = Uuid::new_v4();
    let user = console(tenant);
    let client = reqwest::Client::new();

    get(&client, "/v1/shipments", &user).await;
    assert_eq!(flood(&user, 120).await, 21, "starter is still 100 a minute");
    assert_eq!(count(&format!("ratelimit:tenant:{tenant}")), 121);
    assert_eq!(count(&format!("ratelimit:diner:tenant:{tenant}")), 0);
}
