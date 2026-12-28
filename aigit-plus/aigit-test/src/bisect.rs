//! Evaluation context (content-addressed cache lookup & command execution)
//! and first-parent bisect with 2x confirmation on both sides of the boundary.

use crate::auto::GraphCache;
use crate::config::{Config, TestUnit};
use crate::git::{Repo, TreeEntry};
use crate::hash::{push_field, sha256_hex};
use crate::junit::{self, CaseStatus};
use crate::readset::{self, ReadFs, Recorded, Touched};
use crate::records::{Attempt, Invocation};
use crate::runner::{self, RunEnv, RunOutcome};
use crate::state::{RunningInfo, StateDb};
use crate::{Result, glob, platform};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// How results are made, in the cache key: a result cached by an
/// aigit-test that ran tests differently is not reused. Add one to the
/// number whenever the way a command is run changes (its environment, its
/// directory, what counts as passing); the package version is in it too.
/// `v2`: up to `v1`, `AIGIT_DIR` reached test commands and made them fail.
/// `v3`: auto-block dependency sets and missing-file presence enter cache keys.
/// `v4`: the unit's definition (`evidence::unit_def`) enters the key, so a
/// result is reused only under the definition it was made with.
/// `v5`: each command owns its temporary directory and background processes.
/// v6: cache entries identify the original execution and its diagnostics.
pub const CACHE_VERSION: &str = concat!("v6/", env!("CARGO_PKG_VERSION"));

pub(crate) fn compiler_command(command: &str, shared: bool) -> &str {
    if shared && command == "cargo test" {
        "cargo test --message-format=json"
    } else {
        command
    }
}

pub struct EvalCtx<'a> {
    pub repo: &'a Repo,
    pub db: &'a StateDb,
    pub config: &'a Config,
    /// The main commit this test cycle is evaluating (preserved across bisect
    /// and confirmation probes so `status` computes `untested` accurately).
    pub target_commit: String,
    /// `run --fresh` or periodic clean rebuild: skip cache reads this round.
    pub fresh: bool,
    /// Periodic clean rebuild: pass `AIGIT_TEST_CLEAN=1` to commands.
    pub clean: bool,
    pub(crate) fast_environment: Option<String>,
    pub(crate) review_retry: bool,
    pub(crate) confirmed: Vec<aigit_plugin_kit::diagnostics::Check>,
    pub(crate) attempts: Vec<Arc<Attempt>>,
    pub(crate) sequence: u64,
    root_trees: HashMap<String, String>,
    ls_trees: HashMap<String, Vec<TreeEntry>>,
    /// Snapshot of stored `read_sets` per block key, stable for the whole round.
    reads_cache: HashMap<String, Touched>,
    /// Whether each named block lacks a recorded passing read set (cold start).
    cold_blocks: HashMap<String, bool>,
    /// Per-commit dependency graphs shared by selection, cache keys, and coverage.
    graphs: GraphCache<'a>,
    /// `aigit-readfs`, once looked for: `Some(None)` when it is off, not
    /// installed or cannot mount here.
    readfs: Option<Option<ReadFs>>,
    /// True if `aigit-readfs` was present and probed OK, then transiently failed
    /// to mount during this cycle (so `--fresh` must not wipe existing `read_sets`).
    readfs_transient_err: bool,
}

/// What happened to runtime read-set recording during an evaluation.
#[derive(Debug, Clone)]
pub enum ReadsOutcome {
    /// Recorded cleanly under `aigit-readfs`, filtered to files in the commit tree.
    Touched(Touched),
    /// Read-set recording is off, not applicable (`paths` empty), or `aigit-readfs` is absent.
    Disabled,
    /// Cached result, or `aigit-readfs` transiently failed (`mount`/`lost`): keep existing `read_sets`.
    Unavailable,
}

pub struct EvalResult {
    pub outcome: RunOutcome,
    pub cached: bool,
    pub reads: ReadsOutcome,
}

pub enum BisectResult {
    Culprit {
        commit: String,
        outcome: Box<RunOutcome>,
    },
    Flaky,
    HistoryRewritten,
}

impl<'a> EvalCtx<'a> {
    pub fn new(repo: &'a Repo, db: &'a StateDb, config: &'a Config, target_commit: &str) -> Self {
        Self {
            repo,
            db,
            config,
            target_commit: target_commit.to_string(),
            fresh: false,
            clean: false,
            fast_environment: None,
            review_retry: false,
            confirmed: Vec::new(),
            attempts: Vec::new(),
            sequence: 0,
            root_trees: HashMap::new(),
            ls_trees: HashMap::new(),
            reads_cache: HashMap::new(),
            cold_blocks: HashMap::new(),
            graphs: GraphCache::new(repo),
            readfs: None,
            readfs_transient_err: false,
        }
    }

    pub fn readfs_had_transient_err(&self) -> bool {
        self.readfs_transient_err
    }

    pub fn has_readfs(&mut self) -> bool {
        self.readfs().is_some()
    }

    /// Snapshot of `block_key`'s stored read set, cached for the duration of this round
    /// so `cache_key` stays stable across bisect/confirm probes.
    pub fn block_reads(&mut self, block_key: &str) -> Result<&Touched> {
        if !self.reads_cache.contains_key(block_key) {
            let reads = self.db.reads(block_key)?;
            self.reads_cache.insert(block_key.to_string(), reads);
        }
        Ok(&self.reads_cache[block_key])
    }

    pub fn graph_of(&mut self, commit: &str) -> Result<&aigit_graph::Graph> {
        self.graphs.get(commit)
    }

    pub fn reached_in_package(
        &mut self,
        commit: &str,
        seeds: &[String],
    ) -> Result<BTreeSet<String>> {
        self.graphs.reached_in_package(commit, seeds)
    }

    /// Whether `block_key` lacks a recorded read set (auto-blocks cold start).
    fn is_cold_block(&mut self, block_key: &str) -> Result<bool> {
        if let Some(&cold) = self.cold_blocks.get(block_key) {
            return Ok(cold);
        }
        let block = self.db.get_block(block_key)?;
        let cold = crate::auto::block_is_cold(block.as_ref(), || self.block_reads(block_key))?;
        self.cold_blocks.insert(block_key.to_string(), cold);
        Ok(cold)
    }

    /// What the outcome of `unit` on `commit` depends on: its command and
    /// either the whole tree, manual `paths + globals`, or auto-block
    /// dependencies (`paths ∪ globals ∪ read_sets ∪ graph`) plus `missing` presence.
    pub fn cache_key(&mut self, unit: &TestUnit, commit: &str) -> Result<String> {
        let mut buf = Vec::new();
        let def = crate::evidence::unit_def(self.config, unit);
        // Fast commands see AIGIT_TEST_COMMIT and can read outside block paths.
        // Even a bisect probe must never borrow a different commit's outcome.
        if let Some(environment) = &self.fast_environment {
            for field in [
                CACHE_VERSION,
                &def,
                &self.config.fingerprint,
                environment,
                commit,
            ] {
                push_field(&mut buf, field);
            }
            return Ok(sha256_hex(&buf));
        }
        for field in [CACHE_VERSION, &def, &unit.key, &unit.cmd] {
            push_field(&mut buf, field);
        }
        if !unit.report.is_empty() {
            push_field(&mut buf, "report");
            for pat in &unit.report {
                push_field(&mut buf, pat);
            }
        }
        let whole_tree = unit.whole_tree
            || (self.config.auto_blocks && unit.key != "@all" && self.is_cold_block(&unit.key)?);
        if whole_tree {
            push_field(&mut buf, "whole");
            if !self.root_trees.contains_key(commit) {
                let tree = self.repo.tree_of(commit)?;
                self.root_trees.insert(commit.to_string(), tree);
            }
            push_field(&mut buf, &self.root_trees[commit]);
        } else if self.config.auto_blocks {
            let extra_deps = crate::auto::cache_deps(self, unit, commit)?;
            push_field(&mut buf, "auto");
            if !self.ls_trees.contains_key(commit) {
                let entries = self.repo.ls_tree(commit)?;
                self.ls_trees.insert(commit.to_string(), entries);
            }
            let entries = &self.ls_trees[commit];
            let mut present: HashSet<&str> = HashSet::new();
            for e in entries {
                if glob::matches_any(&unit.paths, &e.path)
                    || glob::matches_any(&self.config.globals, &e.path)
                    || extra_deps.contains(&e.path)
                {
                    present.insert(e.path.as_str());
                    for field in [&e.mode, &e.oid, &e.path] {
                        push_field(&mut buf, field);
                    }
                }
            }
            push_field(&mut buf, "absent");
            for path in &extra_deps {
                if !present.contains(path.as_str()) {
                    push_field(&mut buf, path);
                }
            }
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

    pub(crate) fn tracks_reads(&self, unit: &TestUnit) -> bool {
        !unit.paths.is_empty() || (self.config.auto_blocks && unit.key != "@all")
    }

    pub(crate) fn run_merged(
        &mut self,
        block_label: &str,
        blocks: &[&str],
        cmd: &str,
        commit: &str,
    ) -> Result<RunOutcome> {
        self.db.set_running(&RunningInfo {
            pid: std::process::id(),
            commit: commit.to_string(),
            phase: "testing".to_string(),
            block: block_label.to_string(),
            started_at: crate::now(),
            target_commit: Some(self.target_commit.clone()),
            child_pgid: None,
        })?;
        self.repo.checkout_into(&self.config.dir, commit)?;
        let run_env = RunEnv {
            command: Some(cmd),
            invocation: self.fast_environment.is_none().then_some(Invocation {
                sequence: self.sequence,
                main: &self.target_commit,
                phase: "testing",
                command: cmd,
                blocks,
            }),
            commit,
            block_name: block_label,
            jobs: self.config.jobs,
            vars: &self.config.env,
            timeout_secs: self.config.timeout_secs,
            clean: self.clean,
            fast: self.fast_environment.is_some(),
            diagnostics: false,
        };
        let (dir, state, db) = (&self.config.dir, &self.repo.state_dir, self.db);
        let outcome =
            runner::execute_command(platform::shell_command(cmd), dir, state, &run_env, |pgid| {
                db.set_running_child_pgid(pgid)
            })?;
        self.attempts.extend(outcome.attempt.iter().cloned());
        let status = outcome_label(&outcome);
        self.db.record_run(
            &format!("merged:{block_label}"),
            commit,
            "testing",
            true,
            status,
            outcome.duration_ms,
            outcome.cpu_user_ms,
            outcome.cpu_sys_ms,
        )?;
        Ok(outcome)
    }

    /// Run `unit`'s command on `commit` (checked out in the test directory),
    /// under `aigit-readfs` when it can mount here. In Step 1 (`autoBlocks = false`),
    /// only named blocks with `paths` run under `aigit-readfs`; when `autoBlocks = true`,
    /// all named blocks (even pathless ones) record read sets while `@all` still runs directly.
    fn run_recording(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
    ) -> Result<(RunOutcome, ReadsOutcome)> {
        let (dir, state, db) = (&self.config.dir, &self.repo.state_dir, self.db);
        let main = self.target_commit.clone();
        let fast = self.fast_environment.is_some();
        let command = compiler_command(
            &unit.cmd,
            !fast && self.config.runner.as_deref() == Some("self"),
        );
        let blocks = [unit.key.as_str()];
        let run_env = RunEnv {
            command: Some(command),
            invocation: (!fast || self.review_retry).then_some(Invocation {
                sequence: self.sequence,
                main: &main,
                phase,
                command,
                blocks: &blocks,
            }),
            commit,
            block_name: &unit.name,
            jobs: self.config.jobs,
            vars: &self.config.env,
            timeout_secs: self.config.timeout_secs,
            clean: self.clean,
            fast,
            diagnostics: fast || command.contains("--message-format"),
        };
        let run = |cmd| {
            runner::execute_command(cmd, dir, state, &run_env, |pgid| {
                db.set_running_child_pgid(pgid)
            })
        };
        let plain = || platform::shell_command(command);
        if !self.tracks_reads(unit) {
            return Ok((run(plain())?, ReadsOutcome::Disabled));
        }
        let Some(readfs) = self.readfs() else {
            let status = if self.readfs_transient_err {
                ReadsOutcome::Unavailable
            } else {
                ReadsOutcome::Disabled
            };
            return Ok((run(plain())?, status));
        };
        let out = state.join(format!("readfs-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&out);
        let outcome = run(readfs.wrap(command, dir, &out))?;
        let recorded = readset::read_out(&out);
        let _ = std::fs::remove_file(&out);
        match recorded {
            Recorded::Touched(touched) => {
                let tree = self.tree_paths(commit)?;
                Ok((
                    outcome,
                    ReadsOutcome::Touched(readset::in_tree(&touched, &tree)),
                ))
            }
            Recorded::NotRun(why) => {
                self.attempts.extend(outcome.attempt.iter().cloned());
                eprintln!("aigit-test：aigit-readfs 挂不上（{why}），这次不记读集");
                self.readfs = Some(None);
                self.readfs_transient_err = true;
                Ok((run(plain())?, ReadsOutcome::Unavailable))
            }
            // Ran but said nothing (killed at the time-out, or it could not
            // unmount): a pass or a time-out stands; a failure may be its
            // own, so the command runs again as it is.
            Recorded::Lost(why) => {
                eprintln!("aigit-test：aigit-readfs 没给出记录（{why}）");
                let out = if outcome.passed || outcome.timed_out {
                    outcome
                } else {
                    self.attempts.extend(outcome.attempt.iter().cloned());
                    run(plain())?
                };
                Ok((out, ReadsOutcome::Unavailable))
            }
        }
    }

    /// Remember `outcome` under `key`, with the timeout it ran under.
    /// Transient JUnit report errors and `not_run` outcomes are never cached.
    pub(crate) fn remember(&self, key: &str, unit: &TestUnit, outcome: &RunOutcome) -> Result<()> {
        if outcome.report_error.is_some() || outcome.not_run {
            return Ok(());
        }
        self.db
            .put_cache(key, &unit.key, outcome, self.config.timeout_secs)
    }

    /// Compute `unit`'s cache key and return a reusable cached outcome if one exists.
    pub(crate) fn cached_result(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
        use_cache: bool,
        recheck: bool,
    ) -> Result<(String, Option<RunOutcome>)> {
        let cache_key = self.cache_key(unit, commit)?;
        let needs_cold_reads = self.config.auto_blocks
            && unit.key != "@all"
            && phase == "testing"
            && self.is_cold_block(&unit.key)?
            && self.has_readfs();
        // A time-out under a shorter limit than now, a recheck time-out, or a
        // stale cached report_error from an earlier version is never reused.
        if use_cache
            && !self.fresh
            && !needs_cold_reads
            && let Some((outcome, timeout)) = self.db.get_cache(&cache_key)?
            && outcome.report_error.is_none()
            && !(outcome.timed_out && (recheck || timeout < self.config.timeout_secs))
        {
            return Ok((cache_key, Some(outcome)));
        }
        Ok((cache_key, None))
    }

    pub fn eval(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<EvalResult> {
        self.eval_checked(unit, commit, phase, use_cache, false)
    }

    /// Evaluate `unit` on `commit`; when `recheck` is true, cached time-outs
    /// are ignored and a new time-out is never written to the cache.
    pub fn eval_checked(
        &mut self,
        unit: &TestUnit,
        commit: &str,
        phase: &str,
        use_cache: bool,
        recheck: bool,
    ) -> Result<EvalResult> {
        let (cache_key, hit) = self.cached_result(unit, commit, phase, use_cache, recheck)?;
        if let Some(outcome) = hit {
            self.attempts.extend(outcome.attempt.iter().cloned());
            self.db
                .record_run(&unit.key, commit, phase, false, "cached", 0, None, None)?;
            return Ok(EvalResult {
                outcome,
                cached: true,
                reads: ReadsOutcome::Unavailable,
            });
        }

        self.db.set_running(&RunningInfo {
            pid: std::process::id(),
            commit: commit.to_string(),
            phase: phase.to_string(),
            block: unit.name.clone(),
            started_at: crate::now(),
            target_commit: Some(self.target_commit.clone()),
            child_pgid: None,
        })?;
        if self.fast_environment.is_some() {
            self.repo.clean_test_dir(&self.config.dir)?;
        } else {
            junit::clean_reports(&self.config.dir, &unit.report);
        }
        self.repo.checkout_into(&self.config.dir, commit)?;
        let (mut outcome, reads) = self.run_recording(unit, commit, phase)?;
        if !unit.report.is_empty() && !outcome.timed_out && !outcome.not_run {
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
        if let Some(attempt) = &mut outcome.attempt {
            if !unit.report.is_empty() {
                let record = Arc::make_mut(attempt);
                record.report(
                    outcome.test_cases.as_deref(),
                    outcome.report_error.as_deref(),
                );
                record.save(&self.repo.state_dir)?;
            }
            self.attempts.push(attempt.clone());
        }
        if use_cache && !(recheck && outcome.timed_out) {
            self.remember(&cache_key, unit, &outcome)?;
        }
        self.db.record_run(
            &unit.key,
            commit,
            phase,
            false,
            outcome_label(&outcome),
            outcome.duration_ms,
            outcome.cpu_user_ms,
            outcome.cpu_sys_ms,
        )?;
        // Bisect/confirm probes merge reads immediately (never replacing the main read set).
        if phase != "testing"
            && let ReadsOutcome::Touched(ref touched) = reads
        {
            self.db.add_reads(&unit.key, touched)?;
        }
        Ok(EvalResult {
            outcome,
            cached: false,
            reads,
        })
    }
}

/// Binary search between `last_good` and `bad_commit` along `bad_commit`'s
/// first-parent steps, running only `unit`. Confirms `bad_commit` once before
/// bisecting a multi-commit batch (catching transient flakes in 1 run instead
/// of `log2(N)+2`), confirms both sides of the boundary twice without cache,
/// and drills into a merge commit's side-branch commits when the culprit step
/// is a merge commit.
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
    let tip_key = ctx.cache_key(unit, bad_commit)?;
    let mut pre_confirmed_tip = None;
    if chain.len() > 2 {
        let outcome = ctx.eval(unit, bad_commit, "confirming", false)?.outcome;
        if outcome.passed {
            let _ = ctx.db.delete_cache(&tip_key);
            return Ok(BisectResult::Flaky);
        }
        pre_confirmed_tip = Some(outcome);
    }

    let (good, bad) = binary_search_pass_fail(ctx, unit, &chain)?;
    let (mut cur_good, mut cur_bad, mut cur_outcome) =
        match confirm_boundary(ctx, unit, &good, &bad, &tip_key, pre_confirmed_tip)? {
            BisectResult::Culprit { commit, outcome } => (good, commit, outcome),
            other => return Ok(other),
        };

    while let Some(step) = drill_merge_culprit(ctx, unit, &cur_good, &cur_bad)? {
        match step {
            DrillStep::Culprit { good, bad, outcome } => {
                cur_good = good;
                cur_bad = bad;
                cur_outcome = outcome;
            }
            DrillStep::Flaky => return Ok(BisectResult::Flaky),
        }
    }
    Ok(BisectResult::Culprit {
        commit: cur_bad,
        outcome: cur_outcome,
    })
}

enum DrillStep {
    Culprit {
        good: String,
        bad: String,
        outcome: Box<RunOutcome>,
    },
    Flaky,
}

fn outcome_label(outcome: &RunOutcome) -> &'static str {
    if outcome.not_run {
        "not_run"
    } else if outcome.timed_out {
        "timeout"
    } else if outcome.passed {
        "pass"
    } else {
        "fail"
    }
}

fn binary_search_pass_fail(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    chain: &[String],
) -> Result<(String, String)> {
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
    Ok((chain[lo].clone(), chain[hi].clone()))
}

fn drill_merge_culprit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    good: &str,
    bad: &str,
) -> Result<Option<DrillStep>> {
    for (branch_good, after) in ctx.repo.merge_drill_chains(good, bad)? {
        let Some(branch_tip) = after.last() else {
            continue;
        };
        let tip_eval = ctx.eval(unit, branch_tip, "bisecting", true)?;
        if tip_eval.outcome.passed {
            continue;
        }
        if branch_good != good
            && !ctx
                .eval(unit, &branch_good, "bisecting", true)?
                .outcome
                .passed
        {
            continue;
        }
        let branch_tip_key = ctx.cache_key(unit, branch_tip)?;
        let pre = (!tip_eval.cached).then_some(tip_eval.outcome);
        let chain: Vec<String> = std::iter::once(branch_good).chain(after).collect();
        let (sub_good, sub_bad) = binary_search_pass_fail(ctx, unit, &chain)?;
        return Ok(Some(
            match confirm_boundary(ctx, unit, &sub_good, &sub_bad, &branch_tip_key, pre)? {
                BisectResult::Culprit { commit, outcome } => DrillStep::Culprit {
                    good: sub_good,
                    bad: commit,
                    outcome,
                },
                BisectResult::Flaky => DrillStep::Flaky,
                BisectResult::HistoryRewritten => unreachable!(),
            },
        ));
    }
    Ok(None)
}

/// Confirm the bad side (`bad`) first, then the good side (`good`), twice each
/// without cache. Reuses `pre_confirmed_tip` when `bad` shares `tip_key`.
fn confirm_boundary(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    good: &str,
    bad: &str,
    tip_key: &str,
    pre_confirmed_tip: Option<RunOutcome>,
) -> Result<BisectResult> {
    let good_key = ctx.cache_key(unit, good)?;
    let bad_key = ctx.cache_key(unit, bad)?;
    let purge = |db: &StateDb| {
        for key in [&good_key, &bad_key, tip_key] {
            let _ = db.delete_cache(key);
        }
    };
    let mut bad_runs = Vec::with_capacity(2);
    if bad_key == tip_key
        && let Some(prev) = pre_confirmed_tip
    {
        bad_runs.push(prev);
    }
    while bad_runs.len() < 2 {
        let outcome = ctx.eval(unit, bad, "confirming", false)?.outcome;
        if outcome.passed {
            purge(ctx.db);
            return Ok(BisectResult::Flaky);
        }
        bad_runs.push(outcome);
    }
    let mut good_runs = Vec::with_capacity(2);
    while good_runs.len() < 2 {
        let outcome = ctx.eval(unit, good, "confirming", false)?.outcome;
        if !outcome.passed {
            purge(ctx.db);
            return Ok(BisectResult::Flaky);
        }
        good_runs.push(outcome);
    }
    // Two failures at this boundary can still be different compiler errors.
    if bad_runs[0].diagnostics != bad_runs[1].diagnostics || bad_runs[0].timed_out {
        bad_runs[1].diagnostics.clear();
    }
    let _ = ctx.remember(&good_key, unit, &good_runs[1]);
    let _ = ctx.remember(&bad_key, unit, &bad_runs[1]);
    Ok(BisectResult::Culprit {
        commit: bad.to_string(),
        outcome: Box::new(bad_runs.swap_remove(1)),
    })
}
