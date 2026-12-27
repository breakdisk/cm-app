//! Redis-backed cache for the identity service.
//! Tracks ended sign-ins, login attempts and one-time codes.

pub mod company_blocks;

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

    /// End one sign-in: none of its refresh tokens work from now on. The TTL
    /// outlives them all, so the list prunes itself.
    pub async fn revoke_session(&self, sid: &str, ttl_seconds: u64) -> Result<()> {
        let mut conn = self.conn().await?;
        conn.set_ex::<_, _, ()>(&session_key(sid), 1u8, ttl_seconds).await?;
        Ok(())
    }

    /// Has this sign-in been ended?
    pub async fn is_session_revoked(&self, sid: &str) -> Result<bool> {
        let mut conn = self.conn().await?;
        Ok(conn.exists(session_key(sid)).await?)
    }

    /// Login attempts per (tenant_slug, email) in a fixed 15-minute window.
    /// Returns the count after incrementing. Atomic, so a counter can never be
    /// left without an expiry and lock the address for good.
    pub async fn increment_login_attempts(&self, tenant_slug: &str, email: &str) -> Result<u32> {
        let key = format!("identity:login_attempts:{tenant_slug}:{email}");
        let mut conn = self.conn().await?;
        let (count,): (u32,) = redis::pipe()
            .atomic()
            .cmd("SET").arg(&key).arg(0).arg("EX").arg(900).arg("NX").ignore()
            .incr(&key, 1u32)
            .query_async(&mut conn)
            .await?;
        Ok(count)
    }

    /// Clear the attempt counter on successful login.
    pub async fn reset_login_attempts(&self, tenant_slug: &str, email: &str) -> Result<()> {
        let key = format!("identity:login_attempts:{tenant_slug}:{email}");
        let mut conn = self.conn().await?;
        conn.del::<_, ()>(&key).await?;
        Ok(())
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

    /// Store the code that lets one account save one phone number. `false` when
    /// the account, or the number, has used its sends for the window; the
    /// number's count is the one sign-in codes use.
    pub async fn store_phone_code(&self, user: uuid::Uuid, phone: &str, code: &str) -> Result<bool> {
        if !self.store_otp(&phone_change_id(user), &format!("{phone}:{code}")).await? {
            return Ok(false);
        }
        let key = format!("identity:otp_sends:{phone}");
        let mut conn = self.conn().await?;
        let (sends,): (u32,) = redis::pipe()
            .atomic()
            .cmd("SET").arg(&key).arg(0).arg("EX").arg(OTP_SEND_WINDOW_SECONDS).arg("NX").ignore()
            .incr(&key, 1u32)
            .query_async(&mut conn)
            .await?;
        Ok(sends <= OTP_MAX_SENDS)
    }

    /// Verify a code from `store_phone_code`: same account, same number.
    pub async fn verify_phone_code(&self, user: uuid::Uuid, phone: &str, code: &str) -> Result<bool> {
        self.verify_otp(&phone_change_id(user), &format!("{phone}:{code}")).await
    }
}

/// Upper case, so no sign-in code shares the entry: those are kept under a
/// lowercased email or a number.
fn phone_change_id(user: uuid::Uuid) -> String {
    format!("PHONE-CHANGE:{user}")
}

fn session_key(sid: &str) -> String {
    format!("identity:revoked_session:{sid}")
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

    fn number() -> String {
        format!("+639{:09}", uuid::Uuid::new_v4().as_u128() % 1_000_000_000)
    }

    #[tokio::test]
    async fn a_phone_change_code_is_for_one_account_and_one_number() {
        let Some(c) = cache() else { return };
        let (user, other) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let (phone, another) = (number(), number());
        assert!(c.store_phone_code(user, &phone, "111111").await.expect("store"));
        assert!(!c.verify_phone_code(other, &phone, "111111").await.expect("verify"));
        assert!(!c.verify_phone_code(user, &another, "111111").await.expect("verify"));
        assert!(!verify(&c, &phone, "111111").await, "it does not sign anyone in");
        assert!(c.verify_phone_code(user, &phone, "111111").await.expect("verify"));
        assert!(!c.verify_phone_code(user, &phone, "111111").await.expect("verify"));

        assert!(send(&c, &phone, "222222").await);
        assert!(!c.verify_phone_code(user, &phone, "222222").await.expect("verify"), "nor the other way round");
    }

    #[tokio::test]
    async fn phone_change_codes_are_capped_per_account_and_per_number() {
        let Some(c) = cache() else { return };
        let user = uuid::Uuid::new_v4();
        for _ in 0..5 {
            assert!(c.store_phone_code(user, &number(), "111111").await.expect("store"));
        }
        assert!(!c.store_phone_code(user, &number(), "111111").await.expect("store"));

        let phone = number();
        assert!(send(&c, &phone, "111111").await);
        for _ in 0..4 {
            assert!(c.store_phone_code(uuid::Uuid::new_v4(), &phone, "111111").await.expect("store"));
        }
        assert!(!c.store_phone_code(uuid::Uuid::new_v4(), &phone, "111111").await.expect("store"));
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
