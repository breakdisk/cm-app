//! How many times a consumer runs a failing handler, and for how long.
//!
//! See ADR-0020. The default is **no retries**: a retry runs the handler again
//! from the top, and only a handler that is safe to run twice may opt in.

use std::time::Duration;

/// `max.poll.interval.ms` for every [`KafkaConsumer`](crate::consumer::KafkaConsumer).
///
/// A consumer that does not poll for this long is expelled from its group, and
/// the message it is still working on goes to another member, so the handler
/// runs twice at the same time.
pub const MAX_POLL_INTERVAL: Duration = Duration::from_secs(300);

/// The longest one message may hold the poll loop: every attempt plus every
/// backoff. The 60s left over covers publishing the dead letter and rewinding.
pub const MAX_PROCESSING: Duration = Duration::from_secs(240);

/// Bounded retry with exponential backoff, under one time budget.
///
/// The budget covers all attempts together rather than each one. A slow attempt
/// is usually a slow gateway call, and cutting it off early to leave room for a
/// retry would abandon it mid-flight and then repeat it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    max_retries:    u32,
    first_backoff:  Duration,
    backoff_factor: u32,
    budget:         Duration,
}

impl RetryPolicy {
    /// One attempt, then the dead-letter topic. For a handler that is not safe
    /// to run twice.
    #[must_use]
    pub const fn no_retry() -> Self {
        Self {
            max_retries:    0,
            first_backoff:  Duration::ZERO,
            backoff_factor: 1,
            budget:         MAX_PROCESSING,
        }
    }

    /// ADR-0006 section 6: three retries, after 500ms, 2s and 8s.
    ///
    /// **Only for a handler that is safe to run again after failing at any
    /// point**, which means two things: a second run must not repeat an effect
    /// (a credit, a receipt, a message), and it must finish what the first run
    /// left undone rather than report "already done" and drop it.
    #[must_use]
    pub const fn idempotent() -> Self {
        Self {
            max_retries:    3,
            first_backoff:  Duration::from_millis(500),
            backoff_factor: 4,
            budget:         MAX_PROCESSING,
        }
    }

    /// A custom policy. `budget` is cut to [`MAX_PROCESSING`] if longer.
    #[must_use]
    pub fn new(
        max_retries: u32,
        first_backoff: Duration,
        backoff_factor: u32,
        budget: Duration,
    ) -> Self {
        Self { max_retries, first_backoff, backoff_factor, budget: budget.min(MAX_PROCESSING) }
    }

    /// The most time one message may take, retries and backoff included.
    #[must_use]
    pub const fn budget(&self) -> Duration {
        self.budget
    }

    /// The wait before retry number `retry` (the first is 1), given how much of
    /// the budget is spent. `None` when no retries are left, or when the wait
    /// alone would use the rest of the budget.
    #[must_use]
    pub fn next_wait(&self, retry: u32, spent: Duration) -> Option<Duration> {
        if retry > self.max_retries {
            return None;
        }
        let factor = self.backoff_factor.checked_pow(retry.saturating_sub(1))?;
        let wait = self.first_backoff.checked_mul(factor)?;
        (spent.checked_add(wait)? < self.budget).then_some(wait)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::no_retry()
    }
}

/// Marks an error no retry can fix: a payload of the wrong shape, a missing
/// field. The consumer dead-letters it at once.
///
/// Return it as the handler's error: `Err(Permanent(e).into())`.
#[derive(Debug)]
pub struct Permanent(pub anyhow::Error);

impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

// No `source()`: Display already prints the whole chain, and reporting it in
// both places would print it twice.
impl std::error::Error for Permanent {}

impl Permanent {
    /// Was `err`, or anything it wraps, marked permanent?
    #[must_use]
    pub fn is(err: &anyhow::Error) -> bool {
        err.chain().any(|c| c.is::<Permanent>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(p: RetryPolicy) -> Vec<u128> {
        (1..10).map_while(|r| p.next_wait(r, Duration::ZERO)).map(|d| d.as_millis()).collect()
    }

    #[test]
    fn backoff_follows_adr_0006() {
        assert_eq!(waits(RetryPolicy::idempotent()), [500, 2_000, 8_000]);
    }

    #[test]
    fn the_default_never_runs_a_handler_twice() {
        assert!(waits(RetryPolicy::default()).is_empty());
    }

    #[test]
    fn no_policy_can_outlast_the_poll_interval() {
        let long = RetryPolicy::new(9, Duration::from_secs(1), 2, Duration::from_secs(3_600));
        for p in [RetryPolicy::no_retry(), RetryPolicy::idempotent(), long] {
            assert!(p.budget() <= MAX_PROCESSING, "{p:?}");
        }
        // Room for a dead-letter publish (about 10s) and a seek.
        assert!(MAX_PROCESSING + Duration::from_secs(30) < MAX_POLL_INTERVAL);
    }

    #[test]
    fn a_retry_that_would_overrun_the_budget_is_not_taken() {
        let p = RetryPolicy::idempotent();
        assert!(p.next_wait(1, MAX_PROCESSING - Duration::from_secs(1)).is_some());
        assert!(p.next_wait(1, MAX_PROCESSING - Duration::from_millis(500)).is_none());
        assert!(p.next_wait(1, MAX_PROCESSING).is_none());
    }

    #[test]
    fn an_absurd_backoff_stops_retrying_instead_of_overflowing() {
        let p = RetryPolicy::new(u32::MAX, Duration::from_secs(1), 10, MAX_PROCESSING);
        assert!(p.next_wait(40, Duration::ZERO).is_none());
    }

    #[test]
    fn permanent_is_found_through_added_context() {
        let e = anyhow::Error::from(Permanent(anyhow::anyhow!("no shipment_id"))).context("handling");
        assert!(Permanent::is(&e));
        assert!(!Permanent::is(&anyhow::anyhow!("db down")));
        assert!(format!("{e:#}").contains("no shipment_id"));
    }
}
