//! Commit testing orchestration: picks the units a round runs (selected by
//! the changes plus what lacks evidence, see `evidence`), runs them in turn,
//! tracks per-block pass/fail/flaky state, commits each round atomically to
//! `state.db`, flushes durable agent notifications, and appends git notes.

use crate::Result;
use crate::auto;
use crate::bisect::{EvalCtx, EvalResult, ReadsOutcome};
use crate::config::{Config, TestUnit};
use crate::coverage;
use crate::evidence::Evidence;
use crate::failed;
use crate::git::Repo;
pub use crate::notify::describe_problem;
use crate::problems;
use crate::regression;
use crate::round_commit::{
    ReadUpdate, RoundPlan, commit_round, finalize_round, flush_pending_note, mark_passed_record,
};
use crate::state::{BlockRecord, FailureRow, StateDb, derive_block_summary};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
pub struct UnitSummary {
    pub block: String,
    pub state: String,
    pub cached: bool,
    pub timed_out: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_run: bool,
    pub culprit: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_tests: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_error: Option<String>,
    /// A recheck of a known failure that concluded nothing (timed out).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub ok: bool,
    pub skipped: bool,
    pub notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<crate::shared::SharedStatus>,
    pub commit: Option<String>,
    pub passed: bool,
    pub units: Vec<UnitSummary>,
    pub note: Option<String>,
}

impl RunReport {
    /// 本机命令和跨机回执都要区分通过、实际失败和没测成。
    pub fn exit_code(&self) -> i32 {
        if self.skipped {
            return 2;
        }
        if self.passed {
            return 0;
        }
        let mut failed = self
            .units
            .iter()
            .filter(|unit| unit.state != "pass")
            .peekable();
        if failed.peek().is_some() && failed.all(|unit| unit.timed_out || unit.not_run) {
            2
        } else {
            1
        }
    }
}

/// How one test of main goes (`aigit test run`'s options).
#[derive(Debug, Clone, Copy, Default)]
pub struct RunOpts {
    /// `--all`: the whole suite, whatever `aigit-test.mode` says.
    pub force_all: bool,
    /// `--fresh`: every block, no outcome taken from cache, rebuilds read sets.
    pub fresh: bool,
    /// One automatic supplement of an inconclusive round.
    pub automatic_retry: bool,
}

/// What one round starts from: the records before it and the main it tests.
pub(crate) struct RoundBase {
    pub existing: BTreeMap<String, BlockRecord>,
    pub existing_failures: BTreeMap<String, Vec<FailureRow>>,
    /// Records of units no longer configured.
    pub pruned_keys: BTreeSet<String>,
    pub main: String,
    pub is_new_commit: bool,
    /// True when `main` has not yet been settled by a `part` round.
    pub is_new_part_commit: bool,
    /// `--all` / `mode=all` with named blocks: only the suite command is verified.
    pub suite_only: bool,
    /// One-off `--all` under `mode=part` while named blocks remain unsettled on `main`.
    pub part_unsettled: bool,
}

/// Evaluate `main_commit` according to `config` (or full suite when `force_all`),
/// commit test evidence atomically, report the current failures,
/// check block coverage, and append a git note.
pub fn test_commit(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main_commit: &str,
    opts: RunOpts,
) -> Result<RunReport> {
    crate::shared::publish(repo, db)?;
    flush_pending_note(repo, db)?;
    let last_tested = db.get_meta("last_tested")?;
    let existing: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let mut existing_failures: BTreeMap<String, Vec<FailureRow>> = BTreeMap::new();
    for row in db.list_failures()? {
        existing_failures
            .entry(row.block_key.clone())
            .or_default()
            .push(row);
    }
    let pruned_keys = existing
        .keys()
        .filter(|k| !config.has_unit_key(k))
        .cloned()
        .collect();
    let mut ev = Evidence::load(db, config)?;
    // A suite-only run cannot establish the baseline of the named blocks.
    let part_base = ev.part_tested().map(str::to_string);
    let part_unsettled = ev.part_unsettled(config, main_commit, opts.force_all);
    let base = RoundBase {
        existing,
        existing_failures,
        pruned_keys,
        main: main_commit.to_string(),
        is_new_commit: last_tested.as_deref() != Some(main_commit),
        is_new_part_commit: part_base.as_deref() != Some(main_commit),
        suite_only: config.suite_only(opts.force_all),
        part_unsettled,
    };

    let mut ctx = EvalCtx::new(repo, db, config, main_commit);
    ctx.fresh = opts.fresh;
    let (mut units, clean_refresh, cold_start) = auto::select_units(
        &mut ctx,
        &base.existing,
        part_base.as_deref(),
        main_commit,
        opts,
    )?;
    ev.plan(
        repo,
        config,
        &base.existing,
        &mut units,
        main_commit,
        opts,
        cold_start,
    )?;
    if clean_refresh {
        repo.clean_test_dir(&config.dir)?;
        ctx.fresh = true;
        ctx.clean = true;
    }
    ctx.sequence = crate::shared::begin(repo, db, config, main_commit)?;
    if base.is_new_commit {
        problems::checking(repo, db, config)?;
    }
    let mut round = match run_units(&mut ctx, &mut ev, &base, &mut units, cold_start) {
        Ok(res) => res,
        Err(e) => {
            if base.is_new_commit {
                // 回到上次完整的判断，不能把这轮中断当作确认仍在失败。
                let previous = db.list_blocks()?.into_iter().map(|b| b.block_key).collect();
                let _ = problems::sync(repo, db, config, main_commit, &previous);
            }
            crate::shared::finish_interrupted(repo, db, config)?;
            crate::shared::publish(repo, db)?;
            return Err(e);
        }
    };
    finalize_round(repo, config, &ev, &base, &units, &mut round);
    round.sequence = ctx.sequence;
    round.attempts = std::mem::take(&mut ctx.attempts);
    round.config_def = ev.config_def();
    round.automatic_retry = opts.automatic_retry;
    round.refresh_update = plan_refresh(
        &mut ctx,
        &base,
        &round,
        clean_refresh,
        opts.fresh,
        cold_start,
    )?;
    let gone_cutoff = crate::now() - i64::from(config.gone_days) * 86400;
    commit_round(repo, db, config, &round, main_commit, gone_cutoff)?;
    let path = repo.state_dir.join("results.json");
    if !ctx.confirmed.is_empty() || path.exists() {
        let results = aigit_diagnostics_kit::Results {
            main: main_commit.into(),
            definition: config.fingerprint.clone(),
            checks: std::mem::take(&mut ctx.confirmed),
        };
        aigit_plugin_kit::fsutil::write_private_atomic(
            &path,
            &serde_json::to_vec(&results)?,
            false,
            false,
        )?;
    }
    crate::shared::publish(repo, db)?;
    let note = flush_pending_note(repo, db)?;
    problems::sync(repo, db, config, main_commit, &round.unverified)?;

    finish_report(
        &mut ctx,
        last_tested.as_deref(),
        main_commit,
        round.passed,
        round.notice,
        round.summaries,
        note,
    )
}

fn finish_report(
    ctx: &mut EvalCtx<'_>,
    last_tested: Option<&str>,
    main_commit: &str,
    passed: bool,
    notice: Option<String>,
    summaries: Vec<UnitSummary>,
    note: Option<String>,
) -> Result<RunReport> {
    let ran: Vec<&str> = summaries
        .iter()
        .filter(|s| !s.cached)
        .map(|s| s.block.as_str())
        .collect();
    if let Err(e) = coverage::check_ran(ctx, &ran, last_tested, main_commit) {
        aigit_plugin_kit::warn!(
            code = e.code,
            "aigit-test：核对块的配置没做成：{}",
            e.message
        );
    }

    Ok(RunReport {
        ok: true,
        skipped: false,
        shared: None,
        notice,
        commit: Some(main_commit.to_string()),
        passed,
        units: summaries,
        note,
    })
}

fn plan_refresh(
    ctx: &mut EvalCtx<'_>,
    base: &RoundBase,
    round: &RoundPlan,
    clean_refresh: bool,
    manual_fresh: bool,
    cold_start: bool,
) -> Result<auto::RefreshUpdate> {
    let recorded_keys: BTreeSet<String> = round
        .read_updates
        .iter()
        .filter_map(|ru| match ru {
            ReadUpdate::Replace(k, _) | ReadUpdate::Add(k, _, true) => Some(k.clone()),
            _ => None,
        })
        .collect();
    let readfs_ok = !ctx.readfs_had_transient_err() && ctx.has_readfs();
    auto::plan_refresh_update(
        ctx.db,
        ctx.config,
        &base.existing,
        &round.upserts,
        &recorded_keys,
        clean_refresh,
        manual_fresh,
        cold_start,
        base.is_new_commit,
        readfs_ok,
    )
}

/// Evaluate `units` (and in `part` mode, after a passing `@all`, the named
/// failures it did not test) on main without writing `block_state`,
/// `test_cases` or `gone_alarms`; everything is staged in the returned plan.
fn run_units(
    ctx: &mut EvalCtx<'_>,
    ev: &mut Evidence,
    base: &RoundBase,
    units: &mut Vec<TestUnit>,
    cold_start: bool,
) -> Result<RoundPlan> {
    let mut round = RoundPlan::default();
    crate::merge::run_batch(ctx, ev, base, units, &mut round)?;
    if round.full_cmd_passed && !base.suite_only {
        let extra = ev.after_suite_pass(ctx.config, &base.existing, units, cold_start);
        crate::merge::run_batch(ctx, ev, base, &extra, &mut round)?;
        units.extend(extra);
    }
    Ok(round)
}

pub(crate) enum FastPrecheck {
    NotConfigured,
    Passed,
    Failed(Box<EvalResult>),
}

/// Check the block's configured fast compile command on `commit` before
/// running the full suite command.
pub(crate) fn precheck_fast_compile(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    commit: &str,
) -> Result<FastPrecheck> {
    if !ctx.config.has_fast_command(&unit.key) {
        return Ok(FastPrecheck::NotConfigured);
    }
    let Some(obs) = crate::fast::observe_commit_with_sharing(
        ctx.repo,
        &unit.key,
        commit,
        !ctx.fresh && !ctx.clean,
    )?
    else {
        return Ok(FastPrecheck::NotConfigured);
    };
    if obs.check.passed && !obs.not_run && !obs.timed_out {
        return Ok(FastPrecheck::Passed);
    }
    let outcome = obs.into_run_outcome();
    if let Some(attempt) = &outcome.attempt {
        let src_dir = ctx
            .repo
            .state_dir
            .join("fast")
            .join("attempts")
            .join(&attempt.id);
        let dst_dir = ctx.repo.state_dir.join("attempts").join(&attempt.id);
        if src_dir.is_dir() && !dst_dir.exists() {
            std::fs::create_dir_all(&dst_dir)?;
            for name in ["output.log", "record.json"] {
                let src = src_dir.join(name);
                if src.is_file() {
                    std::fs::copy(&src, dst_dir.join(name))?;
                }
            }
        }
        ctx.attempts.push(attempt.clone());
    }
    Ok(FastPrecheck::Failed(Box::new(EvalResult {
        outcome,
        cached: false,
        reads: ReadsOutcome::Unavailable,
    })))
}

/// Evaluate one unit and stage its record, reads, report and delivery.
pub(crate) fn eval_unit(
    ctx: &mut EvalCtx<'_>,
    ev: &Evidence,
    base: &RoundBase,
    unit: &TestUnit,
    round: &mut RoundPlan,
) -> Result<()> {
    let is_recheck = ev.rechecks.contains(&unit.key);
    match precheck_fast_compile(ctx, unit, &base.main)? {
        FastPrecheck::Failed(fast_eval) => {
            return settle_eval(ctx, ev, base, unit, *fast_eval, is_recheck, round);
        }
        FastPrecheck::Passed => {
            round.clear_fast_failures.insert(unit.key.clone());
        }
        FastPrecheck::NotConfigured => {}
    }
    let eval = ctx.eval_checked(unit, &base.main, "testing", true, is_recheck)?;
    settle_eval(ctx, ev, base, unit, eval, is_recheck, round)
}

/// Stage the result of an evaluated (or merged-passing) unit into `round`.
pub(crate) fn settle_eval(
    ctx: &mut EvalCtx<'_>,
    ev: &Evidence,
    base: &RoundBase,
    unit: &TestUnit,
    eval: EvalResult,
    is_recheck: bool,
    round: &mut RoundPlan,
) -> Result<()> {
    let mut prev = base
        .existing
        .get(&unit.key)
        .cloned()
        .unwrap_or_else(|| BlockRecord::new_ok(unit.key.clone(), unit.name.clone()));
    let report_error = eval.outcome.report_error.clone();
    let mut item = crate::shared::Item::evaluated(ctx.config, unit, &eval);
    if eval.outcome.not_run {
        // Command failed to start (missing tool / exit 126/127): preserve existing
        // block record untouched, do not bisect or notify, record `not_run` alarm.
        round.unverified.insert(unit.key.clone());
        round.not_run.insert(
            unit.key.clone(),
            crate::state::NotRunRecord {
                block_key: unit.key.clone(),
                block: unit.name.clone(),
                command: unit.cmd.clone(),
                reason: eval.outcome.output_tail.clone(),
                since: crate::now(),
            },
        );
        round.items.insert(unit.key.clone(), item);
        round.summaries.push(UnitSummary {
            block: unit.name.clone(),
            state: "not_run".to_string(),
            cached: false,
            timed_out: false,
            not_run: true,
            culprit: None,
            failed_tests: Vec::new(),
            report_error: None,
            unverified: true,
        });
        return Ok(());
    }
    round.cleared_not_run.insert(unit.key.clone());
    if is_recheck && eval.outcome.timed_out {
        // A recheck that timed out concludes nothing: the record stays as it
        // was, and the time-out is not kept, so the next round runs it again.
        let _ = ctx.db.delete_cache(&ctx.cache_key(unit, &base.main)?);
        round.unverified.insert(unit.key.clone());
        let prev_rows = base
            .existing_failures
            .get(&unit.key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let derived = derive_block_summary(Some(ctx.repo), prev_rows);
        let mut summary = failed::summary_from(&prev, &derived, eval.cached, report_error);
        round.items.insert(unit.key.clone(), item);
        (summary.timed_out, summary.unverified) = (true, true);
        round.summaries.push(summary);
        return Ok(());
    }
    let passed = eval.outcome.passed;
    let (auto_blocks, fresh) = (ctx.config.auto_blocks, ctx.fresh);
    stage_read_update(
        &mut round.read_updates,
        unit,
        auto_blocks,
        passed,
        fresh,
        eval.reads,
    );
    if let Some(def) = ev.def(&unit.key) {
        round.defs.insert(unit.key.clone(), def.clone());
    }
    // Both bisect and JUnit need a baseline from this exact definition.
    let same_definition = !ev.missing(&unit.key);
    if !same_definition {
        (prev.last_passed_commit, prev.cases_commit) = (None, None);
    }
    if !passed {
        let failed = failed::eval_failed_unit(
            ctx,
            base,
            unit,
            prev,
            eval.cached,
            same_definition,
            eval.outcome,
        )?;
        item.failure(&failed.summary, &ctx.confirmed);
        round.items.insert(unit.key.clone(), item);
        if !failed.skip_upsert {
            round.upserts.insert(unit.key.clone(), failed.rec);
            round
                .failure_updates
                .insert(unit.key.clone(), failed.failures);
        }
        round.summaries.push(failed.summary);
        return Ok(());
    }
    round.full_cmd_passed |= unit.key == "@all";
    round.items.insert(unit.key.clone(), item);
    let prev_cases = prev
        .cases_commit
        .clone()
        .or_else(|| prev.last_passed_commit.clone());
    let fresh_rec = mark_passed_record(prev, &base.main, Some(report_error.clone()));
    round.upserts.insert(unit.key.clone(), fresh_rec);
    round.failure_updates.insert(unit.key.clone(), Vec::new());
    if let Some(cases) = eval.outcome.test_cases {
        let rp = regression::plan_passing_report(
            ctx,
            unit,
            prev_cases.as_deref(),
            &base.main,
            cases,
            same_definition,
        )?;
        round.passing_reports.push(rp);
    }
    round.summaries.push(UnitSummary {
        block: unit.name.clone(),
        state: "pass".to_string(),
        cached: eval.cached,
        timed_out: false,
        not_run: false,
        culprit: None,
        failed_tests: Vec::new(),
        report_error,
        unverified: false,
    });
    Ok(())
}

fn stage_read_update(
    updates: &mut Vec<ReadUpdate>,
    unit: &TestUnit,
    auto_blocks: bool,
    passed: bool,
    fresh: bool,
    reads: ReadsOutcome,
) {
    let tracks_reads = !unit.paths.is_empty() || (auto_blocks && unit.key != "@all");
    match reads {
        ReadsOutcome::Touched(t) if fresh && passed => {
            updates.push(ReadUpdate::Replace(unit.key.clone(), t));
        }
        ReadsOutcome::Touched(t) => updates.push(ReadUpdate::Add(unit.key.clone(), t, passed)),
        ReadsOutcome::Disabled if fresh && passed && tracks_reads => {
            updates.push(ReadUpdate::Clear(unit.key.clone()));
        }
        _ => {}
    }
}
