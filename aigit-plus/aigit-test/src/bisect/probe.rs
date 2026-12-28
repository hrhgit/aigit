//! Probe abstraction and result types for per-item blame search.

use crate::Result;
use crate::bisect::EvalCtx;
use crate::config::TestUnit;
use crate::git::Repo;
use crate::item::{Item, Verdict};
use crate::runner::RunOutcome;

/// Maximum number of failing items investigated per block in a single round.
pub const MAX_ITEMS_PER_ROUND: usize = 10;
/// Safety bound when walking backwards along first-parents for an unseeded good commit.
pub const DEFAULT_WALK_LIMIT: usize = 64;

/// Result of tracing one [`Item`] to its introducing landing.
pub enum BisectResult {
    Culprit {
        commit: String,
        last_good: String,
        outcome: Option<Box<RunOutcome>>,
    },
    Candidates {
        commits: Vec<String>,
        last_good: String,
    },
    Flaky,
    HistoryRewritten,
    /// Trunk advanced before bisect started and this item is already `Good` on latest main.
    FixedOnLatest,
}

/// Options controlling starting-point discovery and latest-main check.
pub struct BisectOpts<'a> {
    /// Starting commit expected to be `Good` (e.g. item's last good or block's last tested/passed).
    pub hint_good: Option<&'a str>,
    /// True when `hint_good` is already known to be `Good` for this item (no probe needed).
    pub hint_confirmed_good: bool,
    /// Fallback known-good floor commit (e.g. block's `last_passed_commit`) when `hint_good`
    /// is newer (e.g. `last_tested_commit`) and turns out `Unknown` or `Bad`.
    pub floor_good: Option<&'a str>,
    /// If true and both `hint_good` and `floor_good` are `None`, return `HistoryRewritten`
    /// instead of walking back arbitrarily (prevents blaming a landing for a brand-new block).
    pub require_baseline: bool,
    /// Step 1: check current `refs/aigit/main` before bisecting; stop if already `Good`.
    pub check_latest_main: bool,
    /// Maximum number of first-parent commits to walk back if searching for `Good`.
    pub max_walk_back: usize,
}

impl Default for BisectOpts<'_> {
    fn default() -> Self {
        Self {
            hint_good: None,
            hint_confirmed_good: false,
            floor_good: None,
            require_baseline: false,
            check_latest_main: true,
            max_walk_back: DEFAULT_WALK_LIMIT,
        }
    }
}

pub struct ProbeOutcome {
    pub verdict: Verdict,
    pub cached: bool,
    pub outcome: Option<RunOutcome>,
}

/// Evaluation backend shared by ordinary suite, fast compile, and `_review`.
pub trait ItemProbe {
    fn repo(&self) -> &Repo;
    fn eval(
        &mut self,
        item: &Item,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<ProbeOutcome>;
    fn cache_id(&mut self, item: &Item, commit: &str) -> Result<Option<String>>;
    fn purge_cache(&mut self, item: &Item, commit: &str, cache_id: &str);
    fn remember_confirmed(&mut self, _cache_id: &str, _outcome: &RunOutcome) {}
}

/// Standard probe backed by [`EvalCtx`] and [`TestUnit`]:
/// - `Item::Compile` uses `fast::observe_commit` when `fastCmd` is configured, else `ctx.eval`.
/// - `Item::Test` uses `ctx.eval_rerun` when `unit.rerun` is configured, else `ctx.eval`.
/// - `Item::Block` uses `ctx.eval`.
pub struct UnitProbe<'a, 'b> {
    pub ctx: &'a mut EvalCtx<'b>,
    pub unit: &'a TestUnit,
}

impl UnitProbe<'_, '_> {
    pub(crate) fn observe_compile(
        repo: &Repo,
        block: &str,
        commit: &str,
    ) -> Result<Option<RunOutcome>> {
        Ok(crate::fast::observe_commit(repo, block, commit)?.map(|obs| obs.into_run_outcome()))
    }
}

impl ItemProbe for UnitProbe<'_, '_> {
    fn repo(&self) -> &Repo {
        self.ctx.repo
    }

    fn eval(
        &mut self,
        item: &Item,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<ProbeOutcome> {
        if item.is_compile()
            && self.ctx.fast_environment.is_none()
            && self.ctx.config.has_fast_command(&self.unit.key)
            && let Some(outcome) = Self::observe_compile(self.ctx.repo, &self.unit.key, commit)?
        {
            let verdict = item.judge(&outcome);
            return Ok(ProbeOutcome {
                verdict,
                cached: true,
                outcome: Some(outcome),
            });
        }
        let res = if matches!(item, Item::Test { .. }) && self.unit.rerun.is_some() {
            self.ctx
                .eval_rerun(self.unit, item, commit, phase, use_cache)?
        } else {
            self.ctx.eval(self.unit, commit, phase, use_cache)?
        };
        let verdict = item.judge(&res.outcome);
        Ok(ProbeOutcome {
            verdict,
            cached: res.cached,
            outcome: Some(res.outcome),
        })
    }

    fn cache_id(&mut self, item: &Item, commit: &str) -> Result<Option<String>> {
        if item.is_compile()
            && self.ctx.fast_environment.is_none()
            && self.ctx.config.has_fast_command(&self.unit.key)
        {
            return Ok(None);
        }
        if matches!(item, Item::Test { .. }) && self.unit.rerun.is_some() {
            return Ok(Some(format!("rerun:{commit}:{}", item.key())));
        }
        Ok(Some(self.ctx.cache_key(self.unit, commit)?))
    }

    fn purge_cache(&mut self, item: &Item, commit: &str, cache_id: &str) {
        if matches!(item, Item::Test { .. }) && self.unit.rerun.is_some() {
            self.ctx.purge_rerun_cache(commit, &item.key());
        } else {
            let _ = self.ctx.db.delete_cache(cache_id);
        }
    }

    fn remember_confirmed(&mut self, cache_id: &str, outcome: &RunOutcome) {
        if !cache_id.starts_with("rerun:") {
            let _ = self.ctx.remember(cache_id, self.unit, outcome);
        }
    }
}
