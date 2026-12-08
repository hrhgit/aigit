//! Evaluation context (content-addressed cache lookup & command execution)
//! and first-parent bisect with 2x confirmation on both sides of the boundary.

use crate::config::{Config, TestUnit};
use crate::git::{Repo, TreeEntry};
use crate::hash::{push_field, sha256_hex};
use crate::junit::{self, CaseStatus};
use crate::readset::{self, ReadFs, Recorded};
use crate::runner::{self, RunOutcome};
use crate::state::{RunningInfo, StateDb};
use crate::{Result, glob, platform};
use std::collections::HashMap;

/// How results are made, in the cache key: a result cached by an
/// aigit-test that ran tests differently is not reused. Add one to the
/// number whenever the way a command is run changes (its environment, its
/// directory, what counts as passing); the package version is in it too.
/// `v2`: up to `v1`, `AIGIT_DIR` reached test commands and made them fail.
pub const CACHE_VERSION: &str = concat!("v2/", env!("CARGO_PKG_VERSION"));

pub struct EvalCtx<'a> {
    pub repo: &'a Repo,
    pub db: &'a StateDb,
    pub config: &'a Config,
    /// The main commit this test cycle is evaluating (preserved across bisect
    /// and confirmation probes so `status` computes `untested` accurately).
    pub target_commit: String,
    /// `run --fresh`: no outcome is taken from the cache this time (what
    /// runs is still remembered).
    pub fresh: bool,
    root_trees: HashMap<String, String>,
    ls_trees: HashMap<String, Vec<TreeEntry>>,
    /// `aigit-readfs`, once looked for: `Some(None)` when it is off, not
    /// installed or cannot mount here.
    readfs: Option<Option<ReadFs>>,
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
    pub fn new(repo: &'a Repo, db: &'a StateDb, config: &'a Config, target_commit: &str) -> Self {
        let (root_trees, ls_trees) = (HashMap::new(), HashMap::new());
        Self {
            repo,
            db,
            config,
            target_commit: target_commit.to_string(),
            fresh: false,
            root_trees,
            ls_trees,
            readfs: None,
        }
    }

    /// What the outcome of `unit` on `commit` depends on: its command and
    /// either the whole tree or the files its paths and the globals match.
    pub fn cache_key(&mut self, unit: &TestUnit, commit: &str) -> Result<String> {
        let mut buf = Vec::new();
        for field in [CACHE_VERSION, &unit.key, &unit.cmd] {
            push_field(&mut buf, field);
        }
        if !unit.report.is_empty() {
            push_field(&mut buf, "report");
            for pat in &unit.report {
                push_field(&mut buf, pat);
            }
        }
        if unit.whole_tree {
            push_field(&mut buf, "whole");
            if !self.root_trees.contains_key(commit) {
                let tree = self.repo.tree_of(commit)?;
                self.root_trees.insert(commit.to_string(), tree);
            }
            push_field(&mut buf, &self.root_trees[commit]);
        } else {
            push_field(&mut buf, "part");
            if !self.ls_trees.contains_key(commit) {
                let entries = self.repo.ls_tree(commit)?;
                self.ls_trees.insert(commit.to_string(), entries);
            }
            for e in &self.ls_trees[commit] {
                if glob::matches_any(&unit.paths, &e.path)
                    || glob::matches_any(&self.config.globals, &e.path)
                {
                    for field in [&e.mode, &e.oid, &e.path] {
                        push_field(&mut buf, field);
                    }
                }
            }
        }
        Ok(sha256_hex(&buf))
    }

    /// The paths of `commit`'s tree.
    pub fn tree_paths(&mut self, commit: &str) -> Result<Vec<String>> {
        if !self.ls_trees.contains_key(commit) {
            let entries = self.repo.ls_tree(commit)?;
            self.ls_trees.insert(commit.to_string(), entries);
        }
        Ok(self.ls_trees[commit]
            .iter()
            .map(|e| e.path.clone())
            .collect())
    }

    fn readfs(&mut self) -> Option<ReadFs> {
        let on = self.config.read_set;
        self.readfs
            .get_or_insert_with(|| on.then(ReadFs::probe).flatten())
            .clone()
    }

    /// Run `unit`'s command on `commit` (checked out in the test directory),
    /// under `aigit-readfs` when it can mount here, adding what it read to
    /// the block's read set. Could it not mount after all, the command runs
    /// again as it is, and `aigit-readfs` is not tried again this time.
    fn run_recording(&mut self, unit: &TestUnit, commit: &str) -> Result<RunOutcome> {
        let (dir, state) = (&self.config.dir, &self.repo.state_dir);
        let run = |cmd| {
            runner::execute_command(
                cmd,
                dir,
                state,
                commit,
                &unit.name,
                self.config.jobs,
                self.config.timeout_secs,
            )
        };
        let plain = || platform::shell_command(&unit.cmd);
        let Some(readfs) = self.readfs() else {
            return run(plain());
        };
        let out = state.join(format!("readfs-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let outcome = run(readfs.wrap(&unit.cmd, dir, &out))?;
        let recorded = readset::read_out(&out);
        let _ = std::fs::remove_file(&out);
        match recorded {
            Recorded::Touched(touched) => {
                let tree = self.tree_paths(commit)?;
                self.db
                    .add_reads(&unit.key, &readset::in_tree(&touched, &tree))?;
                Ok(outcome)
            }
            Recorded::NotRun(why) => {
                eprintln!("aigit-test：aigit-readfs 挂不上（{why}），这次不记读集");
                self.readfs = Some(None);
                run(plain())
            }
            // Ran but said nothing (killed at the time-out, or it could not
            // unmount): a pass or a time-out stands; a failure may be its
            // own, so the command runs again as it is.
            Recorded::Lost(why) => {
                eprintln!("aigit-test：aigit-readfs 没给出记录（{why}）");
                if outcome.passed || outcome.timed_out {
                    Ok(outcome)
                } else {
                    run(plain())
                }
            }
        }
    }

    /// Remember `outcome` under `key`, with the timeout it ran under.
    /// Transient JUnit report errors are never cached so they do not stick for 30 days.
    fn remember(&self, key: &str, unit: &TestUnit, outcome: &RunOutcome) -> Result<()> {
        if outcome.report_error.is_some() {
            return Ok(());
        }
        self.db
            .put_cache(key, &unit.key, outcome, self.config.timeout_secs)
    }

    pub fn eval(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<EvalResult> {
        let cache_key = self.cache_key(unit, commit)?;
        // A time-out under a shorter limit than now, or a stale cached
        // report_error from an earlier version, is never reused.
        if use_cache
            && !self.fresh
            && let Some((outcome, timeout)) = self.db.get_cache(&cache_key)?
            && outcome.report_error.is_none()
            && !(outcome.timed_out && timeout < self.config.timeout_secs)
        {
            return Ok(EvalResult {
                outcome,
                cached: true,
            });
        }

        self.db.set_running(&RunningInfo {
            pid: std::process::id(),
            commit: commit.to_string(),
            phase: phase.to_string(),
            block: unit.name.clone(),
            started_at: crate::now(),
            target_commit: Some(self.target_commit.clone()),
        })?;
        junit::clean_reports(&self.config.dir, &unit.report);
        self.repo.checkout_into(&self.config.dir, commit)?;
        let mut outcome = self.run_recording(unit, commit)?;
        if !unit.report.is_empty() && !outcome.timed_out {
            match junit::read_reports(&self.config.dir, &unit.report) {
                Ok(cases) => {
                    if cases.iter().any(|c| c.status == CaseStatus::Fail) {
                        outcome.passed = false;
                    }
                    outcome.test_cases = Some(cases);
                    outcome.report_error = None;
                }
                Err(reason) => {
                    outcome.test_cases = None;
                    outcome.report_error = Some(reason);
                }
            }
        }
        if use_cache {
            self.remember(&cache_key, unit, &outcome)?;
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
    let after = ctx.repo.first_parent_chain(last_good, bad_commit)?;
    let Some(after) = after.filter(|after| !after.is_empty()) else {
        return Ok(BisectResult::HistoryRewritten);
    };
    let chain: Vec<String> = std::iter::once(last_good.to_string())
        .chain(after)
        .collect();
    let (mut lo, mut hi) = (0, chain.len() - 1);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if ctx
            .eval(unit, &chain[mid], "bisecting", true)?
            .outcome
            .passed
        {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    // Each side twice more, fresh: one run that disagrees makes it flaky,
    // and neither side's cached outcome is to be trusted any more.
    let sides = [(&chain[lo], true), (&chain[hi], false)];
    let keys = [
        ctx.cache_key(unit, sides[0].0)?,
        ctx.cache_key(unit, sides[1].0)?,
    ];
    let mut seen = Vec::new();
    for (commit, passes) in sides {
        for _ in 0..2 {
            let outcome = ctx.eval(unit, commit, "confirming", false)?.outcome;
            if outcome.passed != passes {
                for key in &keys {
                    let _ = ctx.db.delete_cache(key);
                }
                return Ok(BisectResult::Flaky);
            }
            seen.push(outcome);
        }
    }
    let _ = ctx.remember(&keys[0], unit, &seen[1]);
    let _ = ctx.remember(&keys[1], unit, &seen[3]);
    let outcome = seen.swap_remove(3);
    Ok(BisectResult::Culprit {
        commit: chain[hi].clone(),
        outcome,
    })
}
