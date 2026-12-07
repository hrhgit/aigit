//! Evaluation context (content-addressed cache lookup & command execution)
//! and first-parent bisect with 2x confirmation on both sides of the boundary.

use crate::config::{Config, TestUnit};
use crate::git::{Repo, TreeEntry};
use crate::hash::Sha256;
use crate::runner::{self, RunOutcome};
use crate::state::{CacheEntry, RunningInfo, StateDb};
use crate::{Result, glob, platform};
use std::collections::HashMap;

pub struct EvalCtx<'a> {
    pub repo: &'a Repo,
    pub db: &'a StateDb,
    pub config: &'a Config,
    root_trees: HashMap<String, String>,
    ls_trees: HashMap<String, Vec<TreeEntry>>,
}

pub struct EvalResult {
    pub outcome: RunOutcome,
    pub cached: bool,
}

pub enum BisectResult {
    Culprit { commit: String, outcome: RunOutcome },
    Flaky,
    HistoryRewritten,
}

impl<'a> EvalCtx<'a> {
    pub fn new(repo: &'a Repo, db: &'a StateDb, config: &'a Config) -> Self {
        Self {
            repo,
            db,
            config,
            root_trees: HashMap::new(),
            ls_trees: HashMap::new(),
        }
    }

    pub fn cache_key(&mut self, unit: &TestUnit, commit: &str) -> Result<String> {
        let mut h = Sha256::new();
        h.update_field("v1");
        h.update_field(&unit.key);
        h.update_field(&unit.cmd);
        if unit.whole_tree {
            h.update_field("whole");
            let tree = if let Some(t) = self.root_trees.get(commit) {
                t.clone()
            } else {
                let t = self.repo.tree_of(commit)?;
                self.root_trees.insert(commit.to_string(), t.clone());
                t
            };
            h.update_field(&tree);
        } else {
            h.update_field("part");
            if !self.ls_trees.contains_key(commit) {
                let entries = self.repo.ls_tree(commit)?;
                self.ls_trees.insert(commit.to_string(), entries);
            }
            for e in &self.ls_trees[commit] {
                if glob::matches_any(&unit.paths, &e.path)
                    || glob::matches_any(&self.config.globals, &e.path)
                {
                    h.update_field(&e.mode);
                    h.update_field(&e.oid);
                    h.update_field(&e.path);
                }
            }
        }
        Ok(h.finish_hex())
    }

    pub fn eval(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<EvalResult> {
        let cache_key = self.cache_key(unit, commit)?;
        if use_cache
            && let Some(hit) = self.db.get_cache(&cache_key)?
            && !(hit.timed_out && hit.timeout_secs < self.config.timeout_secs)
        {
            return Ok(EvalResult {
                outcome: RunOutcome {
                    passed: hit.passed,
                    timed_out: hit.timed_out,
                    output_tail: hit.output_tail,
                },
                cached: true,
            });
        }

        self.db.set_running(&RunningInfo {
            pid: std::process::id(),
            commit: commit.to_string(),
            phase: phase.to_string(),
            block: unit.name.clone(),
            started_at: platform::now_secs(),
        })?;

        self.repo.checkout_into(&self.config.dir, commit)?;
        let outcome = runner::execute_command(
            &unit.cmd,
            &self.config.dir,
            &self.repo.state_dir,
            commit,
            &unit.name,
            self.config.jobs,
            self.config.timeout_secs,
        )?;

        if use_cache {
            self.db.put_cache(
                &cache_key,
                &unit.key,
                &CacheEntry {
                    passed: outcome.passed,
                    timed_out: outcome.timed_out,
                    timeout_secs: self.config.timeout_secs,
                    output_tail: outcome.output_tail.clone(),
                    tested_at: platform::now_secs(),
                },
            )?;
        }

        Ok(EvalResult {
            outcome,
            cached: false,
        })
    }
}

/// Binary search between `last_good` and `bad_commit` along `bad_commit`'s
/// first-parent line, running only `unit`. Confirms both sides of the boundary
/// twice without cache to detect flaky tests.
pub fn bisect_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    last_good: &str,
    bad_commit: &str,
) -> Result<BisectResult> {
    let Some(after) = ctx.repo.first_parent_chain(last_good, bad_commit)? else {
        return Ok(BisectResult::HistoryRewritten);
    };
    if after.is_empty() {
        return Ok(BisectResult::HistoryRewritten);
    }
    let mut chain = Vec::with_capacity(after.len() + 1);
    chain.push(last_good.to_string());
    chain.extend(after);

    let (good, bad) = narrow_boundary(ctx, unit, &chain)?;
    confirm_boundary(ctx, unit, &good, &bad)
}

fn narrow_boundary(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    chain: &[String],
) -> Result<(String, String)> {
    let mut lo = 0usize;
    let mut hi = chain.len() - 1;
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let res = ctx.eval(unit, &chain[mid], "bisecting", true)?;
        if res.outcome.passed {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok((chain[lo].clone(), chain[hi].clone()))
}

fn confirm_boundary(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    good: &str,
    bad: &str,
) -> Result<BisectResult> {
    let good_key = ctx.cache_key(unit, good)?;
    let bad_key = ctx.cache_key(unit, bad)?;

    // Confirm good side twice (fresh, bypassing cache).
    let mut good_outcome = None;
    for _ in 0..2 {
        let res = ctx.eval(unit, good, "confirming", false)?;
        if !res.outcome.passed {
            let _ = ctx.db.delete_cache(&good_key);
            let _ = ctx.db.delete_cache(&bad_key);
            return Ok(BisectResult::Flaky);
        }
        good_outcome = Some(res.outcome);
    }

    // Confirm bad side twice (fresh, bypassing cache).
    let mut bad_outcome = None;
    for _ in 0..2 {
        let res = ctx.eval(unit, bad, "confirming", false)?;
        if res.outcome.passed {
            let _ = ctx.db.delete_cache(&good_key);
            let _ = ctx.db.delete_cache(&bad_key);
            return Ok(BisectResult::Flaky);
        }
        bad_outcome = Some(res.outcome);
    }

    if let Some(go) = good_outcome {
        let _ = ctx.db.put_cache(
            &good_key,
            &unit.key,
            &CacheEntry {
                passed: true,
                timed_out: false,
                timeout_secs: ctx.config.timeout_secs,
                output_tail: go.output_tail,
                tested_at: platform::now_secs(),
            },
        );
    }
    let bo = bad_outcome.expect("two confirmation runs produced an outcome");
    let _ = ctx.db.put_cache(
        &bad_key,
        &unit.key,
        &CacheEntry {
            passed: false,
            timed_out: bo.timed_out,
            timeout_secs: ctx.config.timeout_secs,
            output_tail: bo.output_tail.clone(),
            tested_at: platform::now_secs(),
        },
    );

    Ok(BisectResult::Culprit {
        commit: bad.to_string(),
        outcome: bo,
    })
}
