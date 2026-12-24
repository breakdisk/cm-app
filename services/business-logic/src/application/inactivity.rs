//! Runs a `CustomerInactive` rule once per spell of inactivity per customer.
//!
//! No event starts that trigger: an hourly check finds the same inactive
//! customer again and again. Progress is kept per `(tenant, rule, spell)`,
//! where the spell is `RuleContext::occurrence`, which names the customer and
//! the last shipment before they went quiet.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use uuid::Uuid;

use crate::application::services::{execute_actions, ActionExecutor};
use crate::domain::entities::rule::{AutomationRule, RuleContext};

/// How far a rule has got for one spell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpellProgress {
    /// Leading actions of the rule that have run.
    pub actions_done: usize,
    /// All of them have. A rule edited afterwards does not run again.
    pub completed: bool,
}

#[async_trait::async_trait]
pub trait SpellStore: Send + Sync {
    /// The default (nothing done) for a spell never saved.
    async fn progress(&self, tenant_id: Uuid, rule_id: Uuid, spell: Uuid) -> anyhow::Result<SpellProgress>;

    async fn save(&self, tenant_id: Uuid, rule_id: Uuid, spell: Uuid, progress: SpellProgress) -> anyhow::Result<()>;
}

/// Run whatever `rule` still owes this spell, one action at a time, saving after
/// each. A failed action stops the run and is where the next one resumes, so
/// those before it are not repeated. `acted` is set when an action ran. Past
/// `deadline` no further action starts; the rest are owed to a later call.
pub async fn run_once_per_spell(
    rule: &AutomationRule,
    spell: Uuid,
    ctx: &RuleContext,
    executor: &dyn ActionExecutor,
    store: &dyn SpellStore,
    deadline: Instant,
    acted: &mut bool,
) -> anyhow::Result<()> {
    let progress = store.progress(ctx.tenant_id, rule.id, spell).await?;
    if progress.completed {
        return Ok(());
    }
    tracing::info!(rule_id = %rule.id, customer_id = ?ctx.customer_id, "CustomerInactive rule fired");

    let mut step = rule.clone();
    for (index, action) in rule.actions.iter().enumerate().skip(progress.actions_done) {
        if Instant::now() >= deadline {
            break;
        }
        step.actions = vec![action.clone()];
        execute_actions(&step, ctx, executor).await?;
        *acted = true;

        let actions_done = index + 1;
        let completed = actions_done == rule.actions.len();
        store.save(ctx.tenant_id, rule.id, spell, SpellProgress { actions_done, completed }).await?;
    }
    Ok(())
}

/// Process-local store. Used by tests; production uses `PgSpellStore`.
#[derive(Default)]
pub struct InMemorySpellStore {
    state: Mutex<HashMap<(Uuid, Uuid, Uuid), SpellProgress>>,
}

#[async_trait::async_trait]
impl SpellStore for InMemorySpellStore {
    async fn progress(&self, tenant_id: Uuid, rule_id: Uuid, spell: Uuid) -> anyhow::Result<SpellProgress> {
        let state = self.state.lock().map_err(|_| anyhow::anyhow!("spell store mutex poisoned"))?;
        Ok(state.get(&(tenant_id, rule_id, spell)).copied().unwrap_or_default())
    }

    async fn save(&self, tenant_id: Uuid, rule_id: Uuid, spell: Uuid, progress: SpellProgress) -> anyhow::Result<()> {
        let mut state = self.state.lock().map_err(|_| anyhow::anyhow!("spell store mutex poisoned"))?;
        state.insert((tenant_id, rule_id, spell), progress);
        Ok(())
    }
}
