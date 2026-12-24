//! The hourly `CustomerInactive` check finds the same customer every time. A
//! rule runs once for that spell of inactivity, and a failed action is retried.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{extract::Query, routing::get, Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;

use super::check_inactive_customers;
use crate::application::inactivity::InMemorySpellStore;
use crate::application::services::{ActionExecutor, SegmentChecker};
use crate::domain::entities::rule::{AutomationRule, RuleAction, RuleContext, RuleTrigger};

/// Records each action it is asked for, and fails the ones named in `failing`.
#[derive(Default)]
struct Recorder {
    calls:   Mutex<Vec<String>>,
    failing: Mutex<Vec<&'static str>>,
    /// Customers whose webhooks always fail.
    unreachable: Mutex<Vec<Uuid>>,
    /// Customers a webhook ran for.
    reached: Mutex<Vec<Uuid>>,
    /// How long a webhook takes to answer.
    delay: Mutex<Duration>,
}

impl Recorder {
    fn record(&self, call: &str) -> anyhow::Result<()> {
        self.calls.lock().expect("lock").push(call.to_owned());
        if self.failing.lock().expect("lock").contains(&call) {
            anyhow::bail!("{call} is down");
        }
        Ok(())
    }

    fn count(&self, call: &str) -> usize {
        self.calls.lock().expect("lock").iter().filter(|c| *c == call).count()
    }
}

#[async_trait::async_trait]
impl ActionExecutor for Recorder {
    async fn notify_customer(&self, _: Uuid, _: Uuid, _: Uuid, _: &str, _: &str, _: &RuleContext) -> anyhow::Result<()> {
        self.record("notify")
    }
    async fn reschedule_delivery(&self, _: Uuid, _: u32) -> anyhow::Result<()> {
        self.record("reschedule")
    }
    async fn alert_dispatcher(&self, _: Uuid, message: &str, _: &str) -> anyhow::Result<()> {
        self.record(if message.starts_with("Escalation") { "escalate" } else { "alert" })
    }
    async fn emit_event(&self, _: &str, _: &str, _: &[u8]) -> anyhow::Result<()> {
        self.record("ai_dispatch")
    }
    async fn trigger_campaign(&self, _: Uuid, _: &str, _: Uuid, _: &RuleContext) -> anyhow::Result<()> {
        self.record("campaign")
    }
    async fn assign_new_driver(&self, _: Uuid, _: Uuid) -> anyhow::Result<()> {
        self.record("assign")
    }
    async fn update_shipment_status(&self, _: Uuid, _: Uuid, _: &str) -> anyhow::Result<()> {
        self.record("status")
    }
    async fn webhook_call(&self, url: &str, _: &str, ctx: &RuleContext) -> anyhow::Result<()> {
        let delay = *self.delay.lock().expect("lock");
        tokio::time::sleep(delay).await;
        self.record(url)?;
        let customer = ctx.customer_id.expect("customer");
        if self.unreachable.lock().expect("lock").contains(&customer) {
            anyhow::bail!("{customer} cannot be reached");
        }
        self.reached.lock().expect("lock").push(customer);
        Ok(())
    }
}

#[async_trait::async_trait]
impl SegmentChecker for Recorder {
    async fn segment_ids_for_customer(&self, _: Uuid, _: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(Vec::new())
    }
}

/// A stand-in for CDP, whose inactive customers the test can change.
struct Harness {
    executor:  Recorder,
    spells:    InMemorySpellStore,
    customers: Arc<Mutex<Vec<Value>>>,
    cdp_url:   String,
    /// What the checker carries from one cycle to the next.
    resume:    Mutex<HashMap<(Uuid, u32), usize>>,
    time_per_tenant: Duration,
    /// Pages CDP was asked for, and how long it takes over each.
    listings:  Arc<Mutex<(usize, Duration)>>,
}

impl Harness {
    async fn new() -> Self {
        let customers = Arc::new(Mutex::new(Vec::new()));
        let listed = Arc::clone(&customers);
        let listings = Arc::new(Mutex::new((0, Duration::ZERO)));
        let asked = Arc::clone(&listings);
        // Pages as CDP does: 50 unless asked, never more than 200.
        let app = Router::new().route(
            "/v1/internal/customers",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let number = |name: &str| q.get(name).and_then(|v| v.parse::<usize>().ok());
                let page: Vec<Value> = listed
                    .lock()
                    .expect("lock")
                    .iter()
                    .skip(number("offset").unwrap_or(0))
                    .take(number("limit").unwrap_or(50).min(200))
                    .cloned()
                    .collect();
                let delay = {
                    let mut asked = asked.lock().expect("lock");
                    asked.0 += 1;
                    asked.1
                };
                async move {
                    tokio::time::sleep(delay).await;
                    Json(json!({ "profiles": page }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let cdp_url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            executor: Recorder::default(),
            spells: InMemorySpellStore::default(),
            customers,
            cdp_url,
            resume: Mutex::default(),
            time_per_tenant: Duration::from_secs(60),
            listings,
        }
    }

    fn cdp_lists(&self, customers: &[(Uuid, &str)]) {
        *self.customers.lock().expect("lock") = customers
            .iter()
            .map(|(id, last)| json!({ "external_customer_id": id, "last_shipment_at": last }))
            .collect();
    }

    /// One hourly cycle.
    async fn check(&self, rules: &[AutomationRule]) {
        let mut sweep = super::Sweep {
            resume: std::mem::take(&mut *self.resume.lock().expect("lock")),
            time_per_tenant: self.time_per_tenant,
        };
        check_inactive_customers(
            rules.to_vec(),
            &self.executor,
            &self.executor,
            &self.spells,
            &reqwest::Client::new(),
            &self.cdp_url,
            &mut sweep,
        )
        .await
        .expect("cycle");
        *self.resume.lock().expect("lock") = sweep.resume;
    }
}

fn rule(tenant_id: Uuid, actions: Vec<RuleAction>) -> AutomationRule {
    AutomationRule {
        id: Uuid::new_v4(),
        tenant_id,
        name: "win back".into(),
        description: String::new(),
        is_active: true,
        trigger: RuleTrigger::CustomerInactive { days: 30 },
        conditions: vec![],
        actions,
        priority: 1,
        created_at: chrono::Utc::now(),
    }
}

fn webhook(url: &str) -> RuleAction {
    RuleAction::WebhookCall { url: url.into(), method: "POST".into() }
}

const SEPTEMBER: &str = "2026-09-01T00:00:00Z";
const NOVEMBER: &str = "2026-11-15T00:00:00Z";

#[tokio::test]
async fn a_rule_runs_once_however_often_the_check_finds_the_customer() {
    let h = Harness::new().await;
    h.cdp_lists(&[(Uuid::new_v4(), SEPTEMBER)]);
    let rules = [rule(Uuid::new_v4(), vec![
        webhook("hook"),
        RuleAction::AlertDispatcher { message: "gone quiet".into(), priority: "low".into() },
        RuleAction::EscalateToSupport { tier: 1 },
        RuleAction::RunAiDispatch,
    ])];

    for _ in 0..3 {
        h.check(&rules).await;
    }

    for action in ["hook", "alert", "escalate", "ai_dispatch"] {
        assert_eq!(h.executor.count(action), 1, "{action}");
    }
}

#[tokio::test]
async fn shipping_again_and_going_quiet_is_a_new_spell() {
    let h = Harness::new().await;
    let customer = Uuid::new_v4();
    let rules = [rule(Uuid::new_v4(), vec![webhook("hook")])];

    for last_shipment in [SEPTEMBER, SEPTEMBER, NOVEMBER, NOVEMBER] {
        h.cdp_lists(&[(customer, last_shipment)]);
        h.check(&rules).await;
    }

    assert_eq!(h.executor.count("hook"), 2);
}

#[tokio::test]
async fn a_failed_action_is_retried_without_repeating_those_before_it() {
    let h = Harness::new().await;
    h.cdp_lists(&[(Uuid::new_v4(), SEPTEMBER)]);
    let rules = [rule(Uuid::new_v4(), vec![webhook("first"), webhook("second"), webhook("third")])];
    let counts = || ["first", "second", "third"].map(|a| h.executor.count(a));

    *h.executor.failing.lock().expect("lock") = vec!["second"];
    h.check(&rules).await;
    h.check(&rules).await;
    assert_eq!(counts(), [1, 2, 0], "while the second is down");

    h.executor.failing.lock().expect("lock").clear();
    h.check(&rules).await;
    h.check(&rules).await;
    assert_eq!(counts(), [1, 3, 1], "after it recovers");
}

#[tokio::test]
async fn each_rule_runs_for_each_customer() {
    let h = Harness::new().await;
    h.cdp_lists(&[(Uuid::new_v4(), SEPTEMBER), (Uuid::new_v4(), SEPTEMBER)]);
    let tenant = Uuid::new_v4();
    let rules = [rule(tenant, vec![webhook("a")]), rule(tenant, vec![webhook("b")])];

    h.check(&rules).await;
    h.check(&rules).await;

    assert_eq!(["a", "b"].map(|a| h.executor.count(a)), [2, 2]);
}

fn backlog(size: usize) -> Vec<(Uuid, &'static str)> {
    (0..size).map(|_| (Uuid::new_v4(), SEPTEMBER)).collect()
}

fn reached(h: &Harness) -> HashSet<Uuid> {
    h.executor.reached.lock().expect("lock").iter().copied().collect()
}

#[tokio::test]
async fn a_backlog_is_worked_off_50_customers_a_cycle() {
    let h = Harness::new().await;
    let customers = backlog(450);
    h.cdp_lists(&customers);
    let rules = [rule(Uuid::new_v4(), vec![webhook("hook")])];

    for cycle in 1..=10 {
        h.check(&rules).await;
        assert_eq!(h.executor.count("hook"), (cycle * 50).min(450), "cycle {cycle}");
    }

    assert_eq!(reached(&h), customers.iter().map(|(id, _)| *id).collect());
}

/// One tenant's endpoint being down must not turn a cycle into a walk through
/// its whole backlog while every other tenant waits.
#[tokio::test]
async fn a_cycle_gives_up_after_50_failures() {
    let h = Harness::new().await;
    h.cdp_lists(&backlog(450));
    *h.executor.failing.lock().expect("lock") = vec!["hook"];
    let rules = [rule(Uuid::new_v4(), vec![webhook("hook")])];

    h.check(&rules).await;

    assert_eq!(h.executor.count("hook"), 50);
}

/// Giving up must not mean trying the same few for ever.
#[tokio::test]
async fn customers_who_keep_failing_do_not_hold_back_the_rest() {
    let h = Harness::new().await;
    let customers = backlog(130);
    h.cdp_lists(&customers);
    *h.executor.unreachable.lock().expect("lock") = customers[..100].iter().map(|(id, _)| *id).collect();
    let rules = [rule(Uuid::new_v4(), vec![webhook("hook")])];

    for _ in 0..3 {
        h.check(&rules).await;
    }

    assert_eq!(reached(&h), customers[100..].iter().map(|(id, _)| *id).collect());

    // Having reached the end, it starts again at the top.
    let tried = h.executor.count("hook");
    let newly_lapsed = (Uuid::new_v4(), NOVEMBER);
    h.cdp_lists(&[&[newly_lapsed], &customers[..]].concat());
    h.check(&rules).await;

    assert!(reached(&h).contains(&newly_lapsed.0));
    assert_eq!(h.executor.count("hook"), tried + 1 + 50);
}

/// Slow endpoints take one tenant's time, not every tenant's. The allowance
/// covers all of that tenant's thresholds together.
#[tokio::test]
async fn a_tenant_has_only_so_much_of_a_cycle() {
    let mut h = Harness::new().await;
    let customers = backlog(12);
    h.cdp_lists(&customers);
    *h.executor.delay.lock().expect("lock") = Duration::from_millis(40);
    h.time_per_tenant = Duration::from_millis(100);
    let (slow, other) = (Uuid::new_v4(), Uuid::new_v4());
    let after = |tenant, days, url| AutomationRule {
        trigger: RuleTrigger::CustomerInactive { days },
        ..rule(tenant, vec![webhook(url)])
    };
    let rules = [after(slow, 30, "slow"), after(slow, 60, "slow"), after(other, 30, "other")];

    h.check(&rules).await;

    // 100 ms at 40 ms a call is three calls; the second threshold gets no more.
    assert!((1..=4).contains(&h.executor.count("slow")), "{}", h.executor.count("slow"));
    assert!(h.executor.count("other") >= 1, "the other tenant was not served");

    // And what was left is reached in later cycles.
    for _ in 0..20 {
        h.check(&rules).await;
    }
    assert_eq!(h.executor.count("slow"), 24);
    assert_eq!(h.executor.count("other"), 12);
}

#[tokio::test]
async fn a_tenant_out_of_time_is_not_looked_up_again() {
    let mut h = Harness::new().await;
    h.listings.lock().expect("lock").1 = Duration::from_millis(60);
    h.time_per_tenant = Duration::from_millis(100);
    let tenant = Uuid::new_v4();
    let rules: Vec<_> = (1..=10)
        .map(|days| AutomationRule {
            trigger: RuleTrigger::CustomerInactive { days },
            ..rule(tenant, vec![webhook("hook")])
        })
        .collect();

    h.check(&rules).await;

    // Two answers use up 100 ms; the other thresholds wait for a later cycle.
    let asked = h.listings.lock().expect("lock").0;
    assert!((1..=2).contains(&asked), "{asked}");
}
