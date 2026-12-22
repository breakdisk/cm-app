//! Redis-backed cache for the identity service.
//! Tracks revoked refresh tokens, login attempts and one-time codes.

use redis::AsyncCommands;
use anyhow::Result;

pub struct RedisCache {
    client: redis::Client,
}

impl RedisCache {
    pub fn new(url: &str) -> Result<Self> {
        let client = redis::Client::open(url)?;
        Ok(Self { client })
    }

    async fn conn(&self) -> Result<redis::aio::MultiplexedConnection> {
        Ok(self.client.get_multiplexed_async_connection().await?)
    }

    /// Mark a refresh token JTI as revoked. TTL matches token expiry so the
    /// blocklist self-prunes without a background job.
    pub async fn revoke_refresh_token(&self, jti: &str, ttl_seconds: u64) -> Result<()> {
        let key = format!("identity:revoked_jti:{jti}");
        let mut conn = self.conn().await?;
        conn.set_ex::<_, _, ()>(&key, 1u8, ttl_seconds).await?;
        Ok(())
    }

    /// Returns true if this JTI has been explicitly revoked (logout or rotation).
    pub async fn is_refresh_token_revoked(&self, jti: &str) -> Result<bool> {
        let key = format!("identity:revoked_jti:{jti}");
        let mut conn = self.conn().await?;
        let exists: bool = conn.exists(&key).await?;
        Ok(exists)
    }

    /// Sliding-window login attempt counter per (tenant_slug, email).
    /// Returns the current attempt count after incrementing.
    pub async fn increment_login_attempts(&self, tenant_slug: &str, email: &str) -> Result<u32> {
        let key = format!("identity:login_attempts:{tenant_slug}:{email}");
        let mut conn = self.conn().await?;
        let count: u32 = conn.incr(&key, 1u32).await?;
        // Set 15-minute window on first attempt
        if count == 1 {
            conn.expire::<_, ()>(&key, 900).await?;
        }
        Ok(count)
    }

    /// Clear the attempt counter on successful login.
    pub async fn reset_login_attempts(&self, tenant_slug: &str, email: &str) -> Result<()> {
        let key = format!("identity:login_attempts:{tenant_slug}:{email}");
        let mut conn = self.conn().await?;
        conn.del::<_, ()>(&key).await?;
        Ok(())
    }

    /// Business rule: lock account after 5 failed attempts within the 15-minute window.
    pub async fn is_account_locked(&self, tenant_slug: &str, email: &str) -> Result<bool> {
        let key = format!("identity:login_attempts:{tenant_slug}:{email}");
        let mut conn = self.conn().await?;
        let count: Option<u32> = conn.get(&key).await?;
        Ok(count.unwrap_or(0) >= 5)
    }

    // ─── OTP storage ─────────────────────────────────────────────────────────

    /// Store a 6-digit OTP with a 5-minute TTL. `false` when this identifier
    /// has used its sends for the window; nothing is stored then.
    pub async fn store_otp(&self, id: &str, otp: &str) -> Result<bool> {
        let mut conn = self.conn().await?;
        let stored: bool = redis::Script::new(STORE_OTP)
            .key(format!("identity:otp:{id}"))
            .key(format!("identity:otp_code_failures:{id}"))
            .key(format!("identity:otp_sends:{id}"))
            .arg(otp)
            .arg(OTP_TTL_SECONDS)
            .arg(OTP_SEND_WINDOW_SECONDS)
            .arg(OTP_MAX_SENDS)
            .invoke_async(&mut conn)
            .await?;
        Ok(stored)
    }

    /// Verify a code. Success consumes it; failures are counted per code and
    /// per identifier. One script, so concurrent attempts are serialised.
    pub async fn verify_otp(&self, id: &str, otp: &str) -> Result<bool> {
        let mut conn = self.conn().await?;
        let ok: bool = redis::Script::new(VERIFY_OTP)
            .key(format!("identity:otp:{id}"))
            .key(format!("identity:otp_code_failures:{id}"))
            .key(format!("identity:otp_failures:{id}"))
            .arg(otp)
            .arg(OTP_TTL_SECONDS)
            .arg(OTP_MAX_FAILURES_PER_CODE)
            .arg(OTP_FAILURE_WINDOW_SECONDS)
            .arg(OTP_MAX_FAILURES_PER_WINDOW)
            .invoke_async(&mut conn)
            .await?;
        Ok(ok)
    }
}

const OTP_TTL_SECONDS: u32 = 300;
const OTP_MAX_SENDS: u32 = 5;
const OTP_SEND_WINDOW_SECONDS: u32 = 900;
const OTP_MAX_FAILURES_PER_CODE: u32 = 5;
const OTP_MAX_FAILURES_PER_WINDOW: u32 = 15;
const OTP_FAILURE_WINDOW_SECONDS: u32 = 3600;

/// KEYS: code, code failures, sends. ARGV: code, ttl, send window, max sends.
const STORE_OTP: &str = r"
local sends = redis.call('INCR', KEYS[3])
if sends == 1 then redis.call('EXPIRE', KEYS[3], ARGV[3]) end
if sends > tonumber(ARGV[4]) then return 0 end
redis.call('SET', KEYS[1], ARGV[1], 'EX', ARGV[2])
redis.call('DEL', KEYS[2])
return 1
";

/// KEYS: code, code failures, window failures.
/// ARGV: guess, ttl, max per code, window, max per window.
const VERIFY_OTP: &str = r"
if tonumber(redis.call('GET', KEYS[3]) or '0') >= tonumber(ARGV[5]) then return 0 end
local stored = redis.call('GET', KEYS[1])
if not stored then return 0 end
if stored == ARGV[1] then
  redis.call('DEL', KEYS[1], KEYS[2], KEYS[3])
  return 1
end
local tries = redis.call('INCR', KEYS[2])
if tries == 1 then redis.call('EXPIRE', KEYS[2], ARGV[2]) end
if tries >= tonumber(ARGV[3]) then redis.call('DEL', KEYS[1], KEYS[2]) end
local total = redis.call('INCR', KEYS[3])
if total == 1 then redis.call('EXPIRE', KEYS[3], ARGV[4]) end
return 0
";

#[cfg(test)]
mod otp_limits {
    use super::*;

    /// Skipped locally when REDIS_URL is unset; fatal in CI.
    fn cache() -> Option<RedisCache> {
        let Ok(url) = std::env::var("REDIS_URL") else {
            assert!(
                std::env::var("CI").is_err(),
                "REDIS_URL is unset while CI is set; these tests must not be skipped here."
            );
            eprintln!("skipping: REDIS_URL not set (this is fatal when CI is set)");
            return None;
        };
        Some(RedisCache::new(&url).expect("redis url"))
    }

    fn id() -> String {
        format!("{}@test.invalid", uuid::Uuid::new_v4())
    }

    async fn send(c: &RedisCache, id: &str, code: &str) -> bool {
        c.store_otp(id, code).await.expect("store")
    }

    async fn verify(c: &RedisCache, id: &str, code: &str) -> bool {
        c.verify_otp(id, code).await.expect("verify")
    }

    #[tokio::test]
    async fn a_correct_code_works_once() {
        let Some(c) = cache() else { return };
        let id = id();
        assert!(send(&c, &id, "111111").await);
        assert!(verify(&c, &id, "111111").await);
        assert!(!verify(&c, &id, "111111").await);
    }

    #[tokio::test]
    async fn four_wrong_attempts_leave_the_code_and_five_remove_it() {
        let Some(c) = cache() else { return };
        let (a, b) = (id(), id());
        for (who, wrong) in [(&a, 4), (&b, 5)] {
            assert!(send(&c, who, "111111").await);
            for _ in 0..wrong {
                assert!(!verify(&c, who, "000000").await);
            }
        }
        assert!(verify(&c, &a, "111111").await);
        assert!(!verify(&c, &b, "111111").await);

        assert!(send(&c, &b, "222222").await);
        assert!(verify(&c, &b, "222222").await, "a newly sent code works");
    }

    #[tokio::test]
    async fn sends_are_capped_and_a_refused_send_keeps_the_last_code() {
        let Some(c) = cache() else { return };
        let id = id();
        for n in 1..=5 {
            assert!(send(&c, &id, &format!("11111{n}")).await);
        }
        assert!(!send(&c, &id, "999999").await);
        assert!(!verify(&c, &id, "999999").await);
        assert!(verify(&c, &id, "111115").await);
    }

    #[tokio::test]
    async fn fifteen_failures_across_codes_refuse_even_the_right_code() {
        let Some(c) = cache() else { return };
        let id = id();
        for _ in 0..3 {
            assert!(send(&c, &id, "111111").await);
            for _ in 0..5 {
                assert!(!verify(&c, &id, "000000").await);
            }
        }
        assert!(send(&c, &id, "222222").await);
        assert!(!verify(&c, &id, "222222").await);
    }

    #[tokio::test]
    async fn success_clears_the_failure_counters() {
        let Some(c) = cache() else { return };
        let id = id();
        for _ in 0..4 {
            assert!(send(&c, &id, "111111").await);
            for _ in 0..4 {
                assert!(!verify(&c, &id, "000000").await);
            }
            assert!(verify(&c, &id, "111111").await);
        }
    }

    #[tokio::test]
    async fn concurrent_attempts_cannot_exceed_the_limit_or_reuse_a_code() {
        let Some(c) = cache() else { return };
        let c = std::sync::Arc::new(c);
        let run = |id: String, code: &'static str, n: usize| {
            let c = c.clone();
            async move {
                let tasks: Vec<_> = (0..n)
                    .map(|_| {
                        let (c, id) = (c.clone(), id.clone());
                        tokio::spawn(async move { verify(&c, &id, code).await })
                    })
                    .collect();
                let mut ok = 0;
                for t in tasks {
                    ok += usize::from(t.await.expect("task"));
                }
                ok
            }
        };

        let once = id();
        assert!(send(&c, &once, "111111").await);
        assert_eq!(run(once, "111111", 20).await, 1);

        let guessed = id();
        assert!(send(&c, &guessed, "111111").await);
        assert_eq!(run(guessed.clone(), "000000", 20).await, 0);
        assert!(!verify(&c, &guessed, "111111").await);
    }
}
