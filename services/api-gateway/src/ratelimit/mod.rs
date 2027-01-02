//! Token-bucket rate limiting per tenant + per API key.
//! Limits stored in Redis with TTL-based sliding windows.
//!
//! Limits by subscription tier:
//!   Starter:    100  req/min
//!   Growth:     500  req/min
//!   Business:   2000 req/min
//!   Enterprise: 10000 req/min (or custom contract)
//!
//! Public (unauthenticated) requests have no tenant; they are counted per
//! caller address and route class instead -- see [`PublicClass`].
//!
//! Table diners carry a tenant id but are not counted against it -- see
//! [`diner_bucket`].
//!
//! Platform staff have no company; each is counted on their own.

use std::{
    future::Future,
    net::{IpAddr, Ipv6Addr},
};

use axum::{
    extract::Request,
    http::HeaderMap,
    middleware::Next,
    response::Response,
};
use redis::AsyncCommands;
use uuid::Uuid;

const WINDOW_SECONDS: u64 = 60;

pub struct RateLimitConfig {
    pub redis: redis::Client,
}

/// Returns the request limit per minute for a given subscription tier.
pub fn limit_for_tier(tier: &str) -> u64 {
    match tier {
        "starter"    => 100,
        "growth"     => 500,
        "business"   => 2_000,
        "enterprise" => 10_000,
        _            => 100,
    }
}

/// Check and increment the request counter for a tenant.
/// Returns (allowed: bool, remaining: u64, reset_in_seconds: u64).
pub async fn check_rate_limit(
    redis: &mut impl AsyncCommands,
    tenant_id: &str,
    tier: &str,
) -> anyhow::Result<(bool, u64, u64)> {
    let key = format!("ratelimit:tenant:{}:{}", tenant_id, current_window());
    let limit = limit_for_tier(tier);

    let (count, reset_in) = increment(redis, &key).await?;
    let remaining = limit.saturating_sub(count);

    Ok((count <= limit, remaining, reset_in))
}

/// Bump a window counter. Returns (count, seconds until the key expires).
async fn increment(redis: &mut impl AsyncCommands, key: &str) -> anyhow::Result<(u64, u64)> {
    // One transaction, so a caller that stops waiting cannot leave a counter
    // without an expiry. NX: only the first hit of a window starts its clock.
    let (count, ttl): (u64, i64) = redis::pipe()
        .atomic()
        .cmd("SET").arg(key).arg(0).arg("EX").arg(WINDOW_SECONDS).arg("NX").ignore()
        .incr(key, 1u64)
        .ttl(key)
        .query_async(redis)
        .await?;
    Ok((count, ttl.max(0) as u64))
}

fn current_window() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / WINDOW_SECONDS
}

/// Axum middleware factory. Must be composed with the JWT auth middleware
/// so that claims.tenant_id and claims.subscription_tier are available.
pub async fn rate_limit_middleware(
    req: Request,
    next: Next,
) -> Response {
    // In production: extract claims from extensions, hit Redis, add X-RateLimit headers
    // For now forward — full implementation wires in Redis pool via State
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Public traffic
// ---------------------------------------------------------------------------

// A table page makes two calls on load (orders, menu), one per stall tab, one
// per basket change and checkout, then polls each unfinished order every 10 s
// (6 a minute). 60 leaves one phone room for several open orders while ordering.
const DINER_SESSION_LIMIT: u64 = 60;
// One token does not name its venue, so this is all of a tenant's diners. 200
// active diners at about 15 calls a minute is 3000; twice that for a rush.
const DINER_TENANT_LIMIT: u64 = 6_000;

const STAFF_LIMIT: u64 = 500;

/// Server-side callers put many users behind one address.
const SERVER_CALLER_FACTOR: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicClass {
    OtpSend,
    OtpVerify,
    Auth,
    /// Keys identity has to be asked about, so that guesses stay slow.
    ApiKey,
    /// Signature-checked downstream; never shares a counter with other traffic.
    Webhook,
    Browse,
}

impl PublicClass {
    pub fn of(path: &str) -> PublicClass {
        const WEBHOOKS: [&str; 3] = [
            "/v1/payments/webhooks/",
            "/v1/connectors/shopify/",
            "/v1/connectors/woocommerce/",
        ];
        if path == "/v1/auth/otp/send" {
            PublicClass::OtpSend
        } else if path == "/v1/auth/otp/verify" {
            PublicClass::OtpVerify
        } else if path.starts_with("/v1/auth/") {
            PublicClass::Auth
        } else if WEBHOOKS.iter().any(|p| path.starts_with(p)) {
            PublicClass::Webhook
        } else {
            PublicClass::Browse
        }
    }

    fn name(self) -> &'static str {
        match self {
            PublicClass::OtpSend => "otp_send",
            PublicClass::OtpVerify => "otp_verify",
            PublicClass::Auth => "auth",
            PublicClass::ApiKey => "api_key",
            PublicClass::Webhook => "webhook",
            PublicClass::Browse => "browse",
        }
    }

    pub fn per_ip_limit(self) -> u64 {
        match self {
            PublicClass::OtpSend => 10,
            PublicClass::OtpVerify => 10,
            PublicClass::Auth | PublicClass::ApiKey => 60,
            PublicClass::Webhook => 1_000,
            PublicClass::Browse => 600,
        }
    }

    /// Ceiling across all callers, for the OTP routes only. Each send can cost
    /// a paid SMS.
    pub fn platform_limit(self) -> Option<u64> {
        match self {
            PublicClass::OtpSend | PublicClass::OtpVerify => Some(100),
            PublicClass::Auth | PublicClass::ApiKey | PublicClass::Webhook | PublicClass::Browse => None,
        }
    }
}

/// The address a public request is counted against.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    let peer = peer.to_canonical();
    if !is_internal(peer) {
        return peer;
    }
    // Only the rightmost entry is written by our own proxy. Split on bytes so
    // an unreadable entry cannot hide the rest of its line.
    headers
        .get_all("x-forwarded-for")
        .iter()
        .flat_map(|line| line.as_bytes().split(|b| *b == b','))
        .filter_map(|entry| std::str::from_utf8(entry).ok()?.trim().parse::<IpAddr>().ok())
        .next_back()
        .map_or(peer, |ip| ip.to_canonical())
}

fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        // fc00::/7 is the unique local range.
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Comma-separated addresses; bad entries are logged and skipped.
pub fn parse_trusted_ips(raw: &str) -> Vec<IpAddr> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match entry.parse::<IpAddr>() {
            Ok(ip) => Some(ip.to_canonical()),
            Err(_) => {
                tracing::warn!("RATE_LIMIT__TRUSTED_SERVER_IPS: skipping an unreadable entry");
                None
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicBucket {
    pub key: String,
    pub limit: u64,
    pub platform: Option<(String, u64)>,
}

pub fn public_bucket(path: &str, client: IpAddr, trusted: &[IpAddr]) -> PublicBucket {
    class_bucket(PublicClass::of(path), client, trusted)
}

pub fn class_bucket(class: PublicClass, client: IpAddr, trusted: &[IpAddr]) -> PublicBucket {
    let name = class.name();
    let window = current_window();

    let (caller, factor) = if is_internal(client) {
        ("internal".to_owned(), SERVER_CALLER_FACTOR)
    } else if trusted.contains(&client) {
        (format!("ip:{client}"), SERVER_CALLER_FACTOR)
    } else {
        let subject = match client {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => {
                let prefix = Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64));
                format!("{prefix}/64")
            }
        };
        (format!("ip:{subject}"), 1)
    };

    PublicBucket {
        key: format!("ratelimit:public:{name}:{caller}:{window}"),
        limit: class.per_ip_limit() * factor,
        platform: class
            .platform_limit()
            .map(|limit| (format!("ratelimit:public:{name}:platform:{window}"), limit)),
    }
}

/// The counters for a table-session principal: its own session, then all of the
/// tenant's diners, so that opening more sessions does not buy more capacity.
/// Both arguments must come from a verified token.
pub fn diner_bucket(tenant_id: &str, session_id: Uuid) -> PublicBucket {
    let window = current_window();
    PublicBucket {
        key: format!("ratelimit:diner:session:{tenant_id}:{session_id}:{window}"),
        limit: DINER_SESSION_LIMIT,
        platform: Some((
            format!("ratelimit:diner:tenant:{tenant_id}:{window}"),
            DINER_TENANT_LIMIT,
        )),
    }
}

/// The counters for an API key: its own, then all of the company's keys. They
/// are apart from the company's people, so a script that runs wild does not
/// lock them out.
pub fn key_bucket(tenant_id: &str, key_id: Uuid, tier: &str) -> PublicBucket {
    let window = current_window();
    let limit = limit_for_tier(tier);
    PublicBucket {
        key: format!("ratelimit:api_key:{key_id}:{window}"),
        limit,
        platform: Some((format!("ratelimit:api_keys:{tenant_id}:{window}"), limit * 2)),
    }
}

/// The counter for one platform staff member, from a verified token.
pub fn staff_bucket(staff_id: Uuid) -> PublicBucket {
    PublicBucket {
        key: format!("ratelimit:platform:{staff_id}:{}", current_window()),
        limit: STAFF_LIMIT,
        platform: None,
    }
}

/// The counter store, so the ordering of the two checks is testable without Redis.
pub trait Counter {
    /// Returns (count after this hit, seconds until the window resets).
    fn hit(&mut self, key: &str) -> impl Future<Output = anyhow::Result<(u64, u64)>> + Send;
}

impl Counter for redis::aio::MultiplexedConnection {
    async fn hit(&mut self, key: &str) -> anyhow::Result<(u64, u64)> {
        increment(self, key).await
    }
}

/// Returns (allowed, remaining, reset_in_seconds).
pub async fn check_public_rate_limit(
    counter: &mut impl Counter,
    bucket: &PublicBucket,
) -> anyhow::Result<(bool, u64, u64)> {
    let (count, reset_in) = counter.hit(&bucket.key).await?;
    if count > bucket.limit {
        return Ok((false, 0, reset_in));
    }
    if let Some((key, limit)) = &bucket.platform {
        let (total, platform_reset_in) = counter.hit(key).await?;
        if total > *limit {
            return Ok((false, 0, platform_reset_in));
        }
    }
    Ok((true, bucket.limit - count, reset_in))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::collections::HashMap;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn xff(lines: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for line in lines {
            h.append("x-forwarded-for", HeaderValue::from_bytes(line.as_bytes()).unwrap());
        }
        h
    }

    #[test]
    fn public_paths_map_to_their_class_and_limit() {
        let cases = [
            ("/v1/auth/otp/send", PublicClass::OtpSend, 10, Some(100)),
            ("/v1/auth/otp/verify", PublicClass::OtpVerify, 10, Some(100)),
            ("/v1/auth/login", PublicClass::Auth, 60, None),
            ("/v1/auth/refresh", PublicClass::Auth, 60, None),
            ("/v1/auth/logout", PublicClass::Auth, 60, None),
            ("/v1/payments/webhooks/ni", PublicClass::Webhook, 1000, None),
            ("/v1/connectors/shopify/orders", PublicClass::Webhook, 1000, None),
            ("/v1/connectors/woocommerce/orders", PublicClass::Webhook, 1000, None),
            ("/v1/tracking/public/CM-1", PublicClass::Browse, 600, None),
            ("/v1/public/branding", PublicClass::Browse, 600, None),
            ("/v1/omnideliv/public/photos/x", PublicClass::Browse, 600, None),
            ("/v1/omnideliv/tables/abc/session", PublicClass::Browse, 600, None),
        ];
        for (path, class, per_ip, platform) in cases {
            assert_eq!(PublicClass::of(path), class, "{path}");
            assert_eq!(class.per_ip_limit(), per_ip, "{path}");
            assert_eq!(class.platform_limit(), platform, "{path}");
        }
    }

    #[test]
    fn behind_our_proxy_the_rightmost_forwarded_address_counts() {
        for peer in ["127.0.0.1", "10.0.0.2", "172.18.0.5", "192.168.1.1", "::1", "fd00::2", "::ffff:172.18.0.5"] {
            assert_eq!(client_ip(ip(peer), &xff(&["1.1.1.1, 203.0.113.7"])), ip("203.0.113.7"), "{peer}");
        }
    }

    #[test]
    fn all_forwarded_header_lines_count() {
        let h = xff(&["1.1.1.1", "2.2.2.2", "203.0.113.7"]);
        assert_eq!(client_ip(ip("10.0.0.2"), &h), ip("203.0.113.7"));
    }

    #[test]
    fn unreadable_entries_are_skipped() {
        let peer = ip("10.0.0.2");
        assert_eq!(client_ip(peer, &xff(&["203.0.113.7, unknown, "])), ip("203.0.113.7"));
        let mut h = xff(&["1.1.1.1"]);
        h.append("x-forwarded-for", HeaderValue::from_bytes(b"\xff, 203.0.113.7").unwrap());
        assert_eq!(client_ip(peer, &h), ip("203.0.113.7"));
        assert_eq!(client_ip(peer, &xff(&["garbage"])), peer);
        assert_eq!(client_ip(peer, &HeaderMap::new()), peer);
    }

    #[test]
    fn a_direct_public_peer_ignores_the_header() {
        for peer in ["198.51.100.9", "2001:db8::9"] {
            assert_eq!(client_ip(ip(peer), &xff(&["203.0.113.7"])), ip(peer), "{peer}");
        }
    }

    #[test]
    fn ipv6_and_mapped_addresses_are_read() {
        let peer = ip("10.0.0.2");
        assert_eq!(client_ip(peer, &xff(&["2001:db8::1"])), ip("2001:db8::1"));
        assert_eq!(client_ip(peer, &xff(&["::ffff:203.0.113.7"])), ip("203.0.113.7"));
        assert_eq!(client_ip(ip("::ffff:198.51.100.9"), &HeaderMap::new()), ip("198.51.100.9"));
    }

    #[test]
    fn public_callers_are_keyed_per_address_and_class() {
        let a = public_bucket("/v1/auth/login", ip("203.0.113.7"), &[]);
        let b = public_bucket("/v1/auth/login", ip("203.0.113.8"), &[]);
        let c = public_bucket("/v1/public/branding", ip("203.0.113.7"), &[]);
        assert_ne!(a.key, b.key);
        assert_ne!(a.key, c.key);
        assert_eq!((a.limit, a.platform), (60, None));
    }

    #[test]
    fn ipv6_callers_are_keyed_by_their_64_prefix() {
        let path = "/v1/auth/login";
        let a = public_bucket(path, ip("2001:db8:1:2::1"), &[]);
        let b = public_bucket(path, ip("2001:db8:1:2:ffff::9"), &[]);
        let c = public_bucket(path, ip("2001:db8:1:3::1"), &[]);
        assert_eq!(a.key, b.key);
        assert_ne!(a.key, c.key);
    }

    #[test]
    fn server_side_callers_get_ten_times_the_limit() {
        let path = "/v1/auth/login";
        let a = public_bucket(path, ip("10.0.0.2"), &[]);
        let b = public_bucket(path, ip("127.0.0.1"), &[]);
        assert_eq!(a.key, b.key);
        assert!(a.key.contains(":internal:"), "{}", a.key);
        assert_eq!(a.limit, 600);

        let trusted = [ip("203.0.113.7"), ip("203.0.113.8")];
        let c = public_bucket(path, ip("203.0.113.7"), &trusted);
        let d = public_bucket(path, ip("203.0.113.8"), &trusted);
        assert_eq!((c.limit, d.limit), (600, 600));
        assert_ne!(c.key, d.key);

        let otp = public_bucket("/v1/auth/otp/send", ip("10.0.0.2"), &[]);
        assert_eq!(otp.limit, 100);
        assert_eq!(otp.platform.map(|p| p.1), Some(100));

        let verify = public_bucket("/v1/auth/otp/verify", ip("10.0.0.2"), &[]);
        assert_eq!(verify.limit, 100);
        assert_eq!(verify.platform.map(|p| p.1), Some(100));
    }

    #[test]
    fn trusted_list_skips_bad_entries() {
        assert_eq!(
            parse_trusted_ips(" 203.0.113.7, nonsense,,::ffff:203.0.113.8 "),
            vec![ip("203.0.113.7"), ip("203.0.113.8")]
        );
        assert!(parse_trusted_ips("").is_empty());
    }

    #[derive(Default)]
    struct Fake(HashMap<String, u64>);

    impl Counter for Fake {
        async fn hit(&mut self, key: &str) -> anyhow::Result<(u64, u64)> {
            let n = self.0.entry(key.to_owned()).or_default();
            *n += 1;
            Ok((*n, 42))
        }
    }

    /// What one counted hit sends, from a stand-in that answers a transaction.
    async fn sent_for_one_hit() -> (Vec<String>, (u64, u64)) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("redis://{}/", listener.local_addr().expect("addr"));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            let (read, mut write) = socket.into_split();
            let mut read = BufReader::new(read);
            loop {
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
                let reply = match args[0].as_str() {
                    "CLIENT" | "MULTI" => "+OK\r\n",
                    "EXEC" => "*3\r\n+OK\r\n:7\r\n:42\r\n",
                    _ => "+QUEUED\r\n",
                };
                if args[0] != "CLIENT" {
                    record.lock().expect("lock").push(args.join(" "));
                }
                if write.write_all(reply.as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        let client = redis::Client::open(url).expect("redis url");
        let mut conn = client.get_multiplexed_async_connection().await.expect("connect");
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), increment(&mut conn, "k"))
            .await
            .expect("did not return")
            .expect("increment");
        let seen = seen.lock().expect("lock").clone();
        (seen, answer)
    }

    #[tokio::test]
    async fn a_counter_gets_its_expiry_in_the_same_transaction_as_the_hit() {
        let (sent, answer) = sent_for_one_hit().await;
        assert_eq!(sent, ["MULTI", "SET k 0 EX 60 NX", "INCRBY k 1", "TTL k", "EXEC"]);
        assert_eq!(answer, (7, 42));
    }

    #[tokio::test]
    async fn a_refused_caller_does_not_use_up_the_platform_ceiling() {
        let mut store = Fake::default();
        let bucket = public_bucket("/v1/auth/otp/send", ip("203.0.113.7"), &[]);
        for n in 1..=10 {
            let got = check_public_rate_limit(&mut store, &bucket).await.unwrap();
            assert_eq!(got, (true, 10 - n, 42));
        }
        for _ in 0..50 {
            let got = check_public_rate_limit(&mut store, &bucket).await.unwrap();
            assert_eq!(got, (false, 0, 42));
        }
        let platform = bucket.platform.unwrap().0;
        assert_eq!(store.0[&platform], 10);
    }

    #[tokio::test]
    async fn otp_verify_has_its_own_counters_and_ceiling() {
        let mut store = Fake::default();
        let caller = ip("203.0.113.7");
        let send = public_bucket("/v1/auth/otp/send", caller, &[]);
        let verify = public_bucket("/v1/auth/otp/verify", caller, &[]);
        assert_ne!(send.key, verify.key);
        for _ in 0..25 {
            check_public_rate_limit(&mut store, &verify).await.unwrap();
        }
        let platform = verify.platform.unwrap().0;
        assert_ne!(send.platform.unwrap().0, platform);
        assert_eq!(store.0[&platform], 10);
    }

    #[tokio::test]
    async fn the_platform_ceiling_applies_across_callers() {
        let mut store = Fake::default();
        let mut allowed = 0;
        for host in 1..=120u8 {
            let caller = IpAddr::from([203, 0, 113, host]);
            let bucket = public_bucket("/v1/auth/otp/send", caller, &[]);
            if check_public_rate_limit(&mut store, &bucket).await.unwrap().0 {
                allowed += 1;
            }
        }
        assert_eq!(allowed, 100);
    }
}
