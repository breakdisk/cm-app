use redis::AsyncCommands;
use uuid::Uuid;

const KEY_PREFIX: &str = "compliance:status:";
const TTL_SECONDS: u64 = 300; // 5 min — refreshed on every compliance.status_changed event
const APPLIED_AT_PREFIX: &str = "compliance:applied_at:";
const APPLIED_AT_TTL_SECONDS: u64 = 30 * 24 * 3600;
const SET_IF_NEWER: &str = r"
local at = tonumber(redis.call('GET', KEYS[2]))
if at and at >= tonumber(ARGV[2]) then return 0 end
redis.call('SET', KEYS[1], ARGV[1], 'EX', ARGV[3])
redis.call('SET', KEYS[2], ARGV[2], 'EX', ARGV[4])
return 1
";

pub struct ComplianceCache {
    redis: redis::aio::ConnectionManager,
}

impl ComplianceCache {
    pub fn new(redis: redis::aio::ConnectionManager) -> Self {
        Self { redis }
    }

    /// Caches a verdict unless one at least as new has been applied, in one
    /// script so the comparison and the write cannot be split. The time is kept
    /// past the dead-letter retention, so a replay cannot restore an old verdict.
    pub async fn set_status_if_newer(
        &mut self,
        entity_id: Uuid,
        status: &str,
        is_assignable: bool,
        at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<bool> {
        let val = serde_json::json!({
            "status": status,
            "is_assignable": is_assignable,
        })
        .to_string();
        let written: i64 = redis::cmd("EVAL")
            .arg(SET_IF_NEWER)
            .arg(2)
            .arg(format!("{KEY_PREFIX}{entity_id}"))
            .arg(format!("{APPLIED_AT_PREFIX}{entity_id}"))
            .arg(val)
            .arg(at.timestamp_micros())
            .arg(TTL_SECONDS)
            .arg(APPLIED_AT_TTL_SECONDS)
            .query_async(&mut self.redis)
            .await?;
        Ok(written == 1)
    }

    /// Returns `(status, is_assignable)`, or `None` if not cached.
    pub async fn get_status(
        &mut self,
        entity_id: Uuid,
    ) -> anyhow::Result<Option<(String, bool)>> {
        let key = format!("{KEY_PREFIX}{entity_id}");
        let val: Option<String> = self.redis.get(&key).await?;
        let Some(raw) = val else {
            return Ok(None);
        };
        let j: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(key = %key, "Compliance cache entry is not valid JSON: {e}");
                return Ok(None);
            }
        };
        let Some(status) = j["status"].as_str().map(|s| s.to_owned()) else {
            tracing::warn!(key = %key, "Compliance cache entry missing 'status' field");
            return Ok(None);
        };
        let is_assignable = match j["is_assignable"].as_bool() {
            Some(v) => v,
            None => {
                tracing::warn!(
                    key = %key,
                    "Compliance cache entry has malformed 'is_assignable' field — defaulting to false"
                );
                false
            }
        };
        Ok(Some((status, is_assignable)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore] // Integration test — requires Redis at REDIS_URL
    async fn an_older_verdict_is_refused() {
        // Run: cargo test -p logisticos-dispatch compliance_cache -- --ignored
        let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
        let client = redis::Client::open(url).expect("redis url");
        let mut cache = ComplianceCache::new(client.get_connection_manager().await.expect("redis"));
        let (driver, now) = (Uuid::new_v4(), chrono::Utc::now());
        let older = now - chrono::Duration::seconds(1);

        assert!(cache.set_status_if_newer(driver, "suspended", false, now).await.expect("first"));
        assert!(!cache.set_status_if_newer(driver, "suspended", false, now).await.expect("again"));
        assert!(!cache.set_status_if_newer(driver, "compliant", true, older).await.expect("older"));
        assert_eq!(cache.get_status(driver).await.expect("get"), Some(("suspended".into(), false)));
    }
}
