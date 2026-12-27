//! Asks identity whether a company may take new work, for orders that arrive
//! without a token.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use reqwest::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

const KEEP: Duration = Duration::from_secs(60);
/// After a failed ask, so that each following webhook does not wait it out too.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// A shop is waiting for its webhook to be answered.
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
struct Standing {
    takes_new_work: bool,
}

#[derive(Clone, Copy)]
struct Known {
    /// `None` when identity has not yet answered for this company.
    answer: Option<bool>,
    ask_after: Instant,
}

pub struct CompanyCheck {
    client: reqwest::Client,
    base_url: String,
    keep: Duration,
    retry_after: Duration,
    known: Mutex<HashMap<Uuid, Known>>,
}

impl CompanyCheck {
    pub fn new(base_url: String) -> Self {
        Self::with_timings(base_url, KEEP, RETRY_AFTER)
    }

    pub fn with_timings(base_url: String, keep: Duration, retry_after: Duration) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
            keep,
            retry_after,
            known: Mutex::new(HashMap::new()),
        }
    }

    /// When identity cannot say, the last known answer stands; with none, yes.
    pub async fn takes_new_work(&self, tenant_id: Uuid) -> bool {
        let before = self.known().get(&tenant_id).copied();
        if let Some(known) = before.filter(|k| Instant::now() < k.ask_after) {
            return known.answer.unwrap_or(true);
        }

        match self.ask(tenant_id).await {
            Ok(answer) => {
                let ask_after = Instant::now() + self.keep;
                self.known().insert(tenant_id, Known { answer: Some(answer), ask_after });
                answer
            }
            Err(error) => {
                let answer = self.after_a_failure(tenant_id);
                tracing::warn!(
                    company_id = %tenant_id,
                    error = %format!("{error:#}"),
                    takes_new_work = answer,
                    "could not ask identity about the company"
                );
                answer
            }
        }
    }

    /// Reads the entry again: another order may have had an answer while this
    /// one was waiting.
    fn after_a_failure(&self, tenant_id: Uuid) -> bool {
        let ask_after = Instant::now() + self.retry_after;
        let mut known = self.known();
        let entry = known.entry(tenant_id).or_insert(Known { answer: None, ask_after });
        entry.ask_after = entry.ask_after.max(ask_after);
        entry.answer.unwrap_or(true)
    }

    fn known(&self) -> MutexGuard<'_, HashMap<Uuid, Known>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn ask(&self, tenant_id: Uuid) -> anyhow::Result<bool> {
        let url = format!(
            "{}/v1/internal/companies/{tenant_id}/standing",
            self.base_url.trim_end_matches('/')
        );
        let response = self
            .client
            .get(url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .timeout(TIMEOUT)
            .send()
            .await?;

        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            // Only identity's own "no such company" counts. A bare 404 is a
            // missing route or a wrong address.
            let body: serde_json::Value = response.json().await.context("HTTP 404")?;
            anyhow::ensure!(body["error"]["code"] == "NOT_FOUND", "HTTP 404");
            return Ok(false);
        }
        anyhow::ensure!(status.is_success(), "HTTP {status}");
        Ok(response.json::<Standing>().await?.takes_new_work)
    }
}
