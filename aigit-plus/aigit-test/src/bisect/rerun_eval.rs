//! Single-test `rerun` execution, detached three-way merges, and evaluation
//! metadata shared by bisect and compiler review.

use crate::Result;
use crate::bisect::eval::{EvalCtx, EvalResult, ReadsOutcome};
use crate::config::TestUnit;
use crate::git::Repo;
use crate::item::Item;
use crate::junit::{self, CaseStatus, ReportErr};
use crate::platform;
use crate::records::Invocation;
use crate::runner::{self, RunEnv, RunOutcome};
use crate::state::RunningInfo;
use serde_json::json;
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

pub(crate) fn outcome_label(outcome: &RunOutcome) -> &'static str {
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

/// Merge `theirs` onto `ours_tree` with `base` as common ancestor via kernel
/// `merge`, and create an isolated detached commit with `parent`.
/// Returns `Ok(None)` when the three-way merge has conflicts.
pub fn merge_detached(
    repo: &Repo,
    base: &str,
    ours_tree: &str,
    theirs: &str,
    parent: &str,
    message: &str,
) -> Result<Option<String>> {
    let merged = aigit_plugin_kit::center::request(
        &repo.common_dir,
        &json!({"op": "merge", "base": base, "tree": ours_tree, "theirs": theirs}),
    )?;
    if !merged["conflicts"].as_array().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    let Some(tree) = merged["tree"].as_str() else {
        return crate::err("merge", "没有读到合并后的树");
    };
    let candidate = repo.ok(&[
        "-c",
        "user.name=aigit-test",
        "-c",
        "user.email=aigit-test@local",
        "commit-tree",
        tree,
        "-p",
        parent,
        "-m",
        message,
    ])?;
    Ok(Some(candidate))
}

impl EvalCtx<'_> {
    /// Run a block's configured single-test `rerun` command for `item` on `commit`.
    /// Does not write to the whole-block cache; empty or missing report with exit 0
    /// is treated as an empty test list (judged `Good` by [`Item::Test::judge`]).
    pub fn eval_rerun(
        &mut self,
        unit: &TestUnit,
        item: &Item,
        commit: &str,
        phase: &str,
        use_cache: bool,
    ) -> Result<EvalResult> {
        let Some(template) = unit.rerun.as_deref() else {
            return self.eval(unit, commit, phase, use_cache);
        };
        let Item::Test { class, name, file } = item else {
            return self.eval(unit, commit, phase, use_cache);
        };
        let cache_id = (commit.to_string(), item.key());
        if use_cache && let Some(outcome) = self.rerun_cache.get(&cache_id) {
            return Ok(EvalResult {
                outcome: outcome.clone(),
                cached: true,
                reads: ReadsOutcome::Unavailable,
            });
        }
        let script = crate::rerun::expand(template, class, name, file.as_deref());
        self.db.set_running(&RunningInfo {
            pid: std::process::id(),
            commit: commit.to_string(),
            phase: phase.to_string(),
            block: unit.name.clone(),
            started_at: crate::now(),
            target_commit: Some(self.target_commit.clone()),
            child_pgid: None,
        })?;
        junit::clean_reports(&self.config.dir, &unit.report);
        self.repo.checkout_into(&self.config.dir, commit)?;
        let (dir, state, db) = (&self.config.dir, &self.repo.state_dir, self.db);
        let main = self.target_commit.clone();
        let blocks = [unit.key.as_str()];
        let run_env = RunEnv {
            command: Some(&script),
            invocation: self.fast_environment.is_none().then_some(Invocation {
                sequence: self.sequence,
                main: &main,
                phase,
                command: &script,
                blocks: &blocks,
            }),
            commit,
            block_name: &unit.name,
            jobs: self.config.jobs,
            vars: &self.config.env,
            build_env: None,
            timeout_secs: self.config.timeout_secs,
            clean: false,
            fast: false,
            diagnostics: script.contains("--message-format"),
        };
        let mut outcome = runner::execute_command(
            platform::shell_command(&script),
            dir,
            state,
            &run_env,
            |pgid| db.set_running_child_pgid(pgid),
        )?;
        if !unit.report.is_empty() && !outcome.timed_out && !outcome.not_run {
            match junit::read_reports_detail(&self.config.dir, &unit.report) {
                Ok(cases) => {
                    if cases.iter().any(|c| c.status == CaseStatus::Fail) {
                        outcome.passed = false;
                    }
                    outcome.test_cases = Some(cases);
                    outcome.report_error = None;
                }
                Err(ReportErr::Missing(_)) if outcome.passed => {
                    outcome.test_cases = Some(Vec::new());
                    outcome.report_error = None;
                }
                Err(err) => {
                    outcome.test_cases = None;
                    outcome.report_error = Some(err.into_message());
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
        if use_cache && !outcome.not_run && !outcome.timed_out && outcome.report_error.is_none() {
            self.rerun_cache.insert(cache_id, outcome.clone());
        }
        Ok(EvalResult {
            outcome,
            cached: false,
            reads: ReadsOutcome::Disabled,
        })
    }

    pub(crate) fn purge_rerun_cache(&mut self, commit: &str, item_key: &str) {
        self.rerun_cache
            .remove(&(commit.to_string(), item_key.to_string()));
    }
}
