//! Which companies are restricted or closed, kept in Redis for the gateway.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::infrastructure::db::PlatformRepo;

/// Company id to `restricted` or `closed`. The gateway reads this name too.
pub const BLOCKED_COMPANIES: &str = "platform:blocked_companies";

/// How often the hash is written again, in case Redis lost it.
pub const REPUBLISH_EVERY: Duration = Duration::from_secs(60);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// Held over read and write, so an older read is never written after a newer one.
static PUBLISHING: Mutex<()> = Mutex::const_new(());

pub struct CompanyBlocks {
    repo: Arc<PlatformRepo>,
    client: redis::Client,
}

impl CompanyBlocks {
    pub fn new(repo: Arc<PlatformRepo>, redis_url: &str) -> Result<Self> {
        Ok(Self { repo, client: redis::Client::open(redis_url)? })
    }

    /// Replace the whole hash with what the database holds now.
    pub async fn publish(&self) -> Result<()> {
        let _held = PUBLISHING.lock().await;
        let blocked = tokio::time::timeout(READ_TIMEOUT, self.repo.blocked_companies())
            .await
            .context("reading blocked companies timed out")??;
        write(&self.client, &blocked).await
    }

    /// Publish now and then at each interval, for as long as the service runs.
    pub async fn keep_published(self: Arc<Self>, interval: Duration) {
        let mut every = tokio::time::interval(interval);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if let Err(e) = self.publish().await {
                tracing::error!(error = %e, "Failed to publish blocked companies");
            }
        }
    }
}

async fn write(client: &redis::Client, blocked: &[(Uuid, String)]) -> Result<()> {
    let mut pipe = redis::pipe();
    pipe.atomic().del(BLOCKED_COMPANIES).ignore();
    if !blocked.is_empty() {
        pipe.cmd("HSET").arg(BLOCKED_COMPANIES);
        for (company, word) in blocked {
            pipe.arg(company.to_string()).arg(word);
        }
        pipe.ignore();
    }
    tokio::time::timeout(WRITE_TIMEOUT, async {
        let mut conn = client.get_multiplexed_async_connection().await?;
        pipe.query_async::<_, ()>(&mut conn).await
    })
    .await
    .context("writing blocked companies timed out")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use uuid::Uuid;

    use super::*;

    type Seen = Arc<Mutex<Vec<Vec<String>>>>;

    /// A Redis that records each command. A silent one answers nothing.
    async fn redis(silent: bool) -> (redis::Client, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("redis://{}/", listener.local_addr().expect("addr"));
        let seen = Seen::default();
        let record = seen.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let record = record.clone();
                tokio::spawn(async move {
                    let (read, mut write) = socket.into_split();
                    let mut read = BufReader::new(read);
                    let mut queued = None;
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
                        if silent {
                            std::future::pending::<()>().await;
                        }
                        let reply = match (args[0].as_str(), queued) {
                            ("CLIENT", _) => "+OK\r\n".to_owned(),
                            ("MULTI", _) => {
                                queued = Some(0);
                                "+OK\r\n".to_owned()
                            }
                            ("EXEC", Some(n)) => {
                                queued = None;
                                format!("*{n}\r\n{}", ":1\r\n".repeat(n))
                            }
                            (_, Some(n)) => {
                                queued = Some(n + 1);
                                "+QUEUED\r\n".to_owned()
                            }
                            (_, None) => ":1\r\n".to_owned(),
                        };
                        if args[0] != "CLIENT" {
                            record.lock().expect("lock").push(args);
                        }
                        if write.write_all(reply.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (redis::Client::open(url).expect("redis url"), seen)
    }

    fn commands(seen: &Seen) -> Vec<String> {
        seen.lock().expect("lock").iter().map(|args| args.join(" ")).collect()
    }

    #[tokio::test]
    async fn the_hash_is_replaced_in_one_transaction() {
        let (client, seen) = redis(false).await;
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let blocked = [(a, "restricted".to_owned()), (b, "closed".to_owned())];
        write(&client, &blocked).await.expect("write");
        assert_eq!(commands(&seen), [
            "MULTI".to_owned(),
            format!("DEL {BLOCKED_COMPANIES}"),
            format!("HSET {BLOCKED_COMPANIES} {a} restricted {b} closed"),
            "EXEC".to_owned(),
        ]);
    }

    #[tokio::test]
    async fn with_nobody_blocked_the_hash_is_removed() {
        let (client, seen) = redis(false).await;
        write(&client, &[]).await.expect("write");
        assert_eq!(commands(&seen), [
            "MULTI".to_owned(),
            format!("DEL {BLOCKED_COMPANIES}"),
            "EXEC".to_owned(),
        ]);
    }

    #[tokio::test]
    async fn a_silent_redis_fails_the_write_in_time() {
        let (client, _) = redis(true).await;
        let written = tokio::time::timeout(std::time::Duration::from_secs(10), write(&client, &[]))
            .await
            .expect("did not return");
        assert!(written.is_err());
    }
}
