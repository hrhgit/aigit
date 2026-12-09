//! Commit testing orchestration: runs selected units sequentially, tracks
//! per-block pass/fail/flaky state, triggers bisect on new failures, commits
//! each round atomically to `state.db`, flushes durable agent notifications,
//! and appends git notes.

use crate::Result;
use crate::auto;
use crate::bisect::{BisectResult, EvalCtx, ReadsOutcome, bisect_unit};
use crate::config::{Config, TestUnit};
use crate::coverage;
use crate::deliver::{self, PendingBlock};
use crate::git::Repo;
pub use crate::notify::describe_problem;
use crate::notify::{self, Target};
use crate::regression;
use crate::round_commit::{
    ReadUpdate, RoundPlan, commit_round, finalize_round, mark_passed_record, maybe_set_alarm,
};
use crate::runner::RunOutcome;
use crate::state::{BlockRecord, StateDb};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
pub struct UnitSummary {
    pub block: String,
    pub state: String,
    pub cached: bool,
    pub timed_out: bool,
    pub culprit: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_tests: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub ok: bool,
    pub skipped: bool,
    pub notice: Option<String>,
    pub commit: Option<String>,
    pub passed: bool,
    pub units: Vec<UnitSummary>,
    pub note: Option<String>,
}

/// How one test of main goes (`aigit test run`'s options).
#[derive(Debug, Clone, Copy, Default)]
pub struct RunOpts {
    /// `--all`: the whole suite, whatever `aigit-test.mode` says.
    pub force_all: bool,
    /// `--fresh`: every block, no outcome taken from cache, rebuilds read sets.
    pub fresh: bool,
}

/// Evaluate `main_commit` according to `config` (or full suite when `force_all`),
/// commit state and pending notifications atomically, deliver agent tells,
/// check block coverage, and append a git note.
pub fn test_commit(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main_commit: &str,
    opts: RunOpts,
) -> Result<RunReport> {
    deliver::flush_pending_tells(repo, db, config)?;
    let last_tested = db.get_meta("last_tested")?;
    let is_new_commit = last_tested.as_deref() != Some(main_commit);

    let existing: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let pruned_keys: BTreeSet<String> = existing
        .keys()
        .filter(|k| !config.has_unit_key(k))
        .cloned()
        .collect();

    let mut ctx = EvalCtx::new(repo, db, config, main_commit);
    ctx.fresh = opts.fresh;
    let (units, clean_refresh, cold_start) = auto::select_units(
        &mut ctx,
        &existing,
        last_tested.as_deref(),
        main_commit,
        opts,
    )?;
    if clean_refresh {
        repo.clean_test_dir(&config.dir)?;
        ctx.fresh = true;
        ctx.clean = true;
    }
    let (told, marked_checking) = mark_checking_if_new(repo, db, &existing, is_new_commit);
    let mut round = match run_units(
        &mut ctx,
        &units,
        &existing,
        &pruned_keys,
        main_commit,
        is_new_commit,
    ) {
        Ok(res) => res,
        Err(e) => {
            deliver::release_checking_on_error(
                repo,
                db,
                config,
                &marked_checking,
                last_tested.as_deref(),
            );
            return Err(e);
        }
    };
    finalize_round(
        repo,
        config,
        &existing,
        &pruned_keys,
        &units,
        &told,
        main_commit,
        is_new_commit,
        &mut round,
    );
    round.refresh_update = plan_refresh(
        &mut ctx,
        &existing,
        &round,
        clean_refresh,
        opts.fresh,
        cold_start,
        is_new_commit,
    )?;
    let gone_cutoff = crate::now() - i64::from(config.gone_days) * 86400;
    commit_round(db, &round, main_commit, gone_cutoff)?;
    deliver::flush_pending_tells(repo, db, config)?;

    finish_report(
        &mut ctx,
        last_tested.as_deref(),
        main_commit,
        is_new_commit,
        round.summaries,
    )
}

fn finish_report(
    ctx: &mut EvalCtx<'_>,
    last_tested: Option<&str>,
    main_commit: &str,
    is_new_commit: bool,
    summaries: Vec<UnitSummary>,
) -> Result<RunReport> {
    let ran: Vec<&str> = summaries
        .iter()
        .filter(|s| !s.cached)
        .map(|s| s.block.as_str())
        .collect();
    if let Err(e) = coverage::check_ran(ctx, &ran, last_tested, main_commit) {
        eprintln!("aigit-test：核对块的配置没做成：{}", e.message);
    }

    let all_blocks = ctx.db.list_blocks()?;
    let problems: Vec<&BlockRecord> = all_blocks
        .iter()
        .filter(|b| b.state == "failing" || b.state == "flaky")
        .collect();
    let passed = problems.is_empty();
    let note = write_note_if_changed(ctx.repo, main_commit, is_new_commit, &summaries, &problems)?;
    Ok(RunReport {
        ok: true,
        skipped: false,
        notice: None,
        commit: Some(main_commit.to_string()),
        passed,
        units: summaries,
        note,
    })
}

fn plan_refresh(
    ctx: &mut EvalCtx<'_>,
    existing: &BTreeMap<String, BlockRecord>,
    round: &RoundPlan,
    clean_refresh: bool,
    manual_fresh: bool,
    cold_start: bool,
    is_new_commit: bool,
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
        existing,
        &round.upserts,
        &recorded_keys,
        clean_refresh,
        manual_fresh,
        cold_start,
        is_new_commit,
        readfs_ok,
    )
}

/// Returns `(all_told_targets, targets_marked_checking)`.
/// For remote mailbox targets (`target.via.is_some()`), only sends `--checking`
/// after confirming via `mail show` that the previous letter finished `done`
/// (avoiding phantom `--checking` on `aborted`/`new`/`dir_gone` targets, M10).
fn mark_checking_if_new(
    repo: &Repo,
    db: &StateDb,
    existing: &BTreeMap<String, BlockRecord>,
    is_new_commit: bool,
) -> (BTreeSet<Target>, BTreeSet<Target>) {
    let mut told = BTreeSet::new();
    let mut checked = BTreeSet::new();
    if is_new_commit {
        told.extend(
            existing
                .values()
                .filter(|b| b.state == "failing")
                .filter_map(deliver::told_to),
        );
        for target in &told {
            let should_check = if target.via.is_some() {
                deliver::target_mail_ref(db, &target.dir)
                    .ok()
                    .flatten()
                    .is_some_and(|m| {
                        notify::check_mail(repo, target, &m) == Some(notify::MailState::Done)
                    })
            } else {
                true
            };
            if should_check {
                notify::mark_checking(repo, target);
                checked.insert(target.clone());
            }
        }
    }
    (told, checked)
}

fn write_note_if_changed(
    repo: &Repo,
    main_commit: &str,
    is_new_commit: bool,
    summaries: &[UnitSummary],
    problems: &[&BlockRecord],
) -> Result<Option<String>> {
    let text = notify::build_note(summaries, problems);
    let last = repo.note(main_commit)?;
    if is_new_commit || !notify::same_result(last.as_deref(), &text) {
        repo.append_note(main_commit, &text)?;
        Ok(Some(text))
    } else {
        Ok(None)
    }
}

struct FailedEval {
    rec: BlockRecord,
    summary: UnitSummary,
    delivery: Option<(Target, PendingBlock)>,
}

/// Evaluate `units` on `main_commit` without mutating `block_state`,
/// `test_cases`, or `gone_alarms` in SQLite.
fn run_units(
    ctx: &mut EvalCtx<'_>,
    units: &[TestUnit],
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    main_commit: &str,
    is_new_commit: bool,
) -> Result<RoundPlan> {
    let mut round = RoundPlan::default();
    for unit in units {
        let eval = ctx.eval(unit, main_commit, "testing", true)?;
        stage_read_update(
            &mut round.read_updates,
            unit,
            ctx.config.auto_blocks,
            eval.outcome.passed,
            ctx.fresh,
            eval.reads,
        );
        let prev = existing
            .get(&unit.key)
            .cloned()
            .unwrap_or_else(|| BlockRecord::new_ok(unit.key.clone(), unit.name.clone()));
        let main_report_error = eval.outcome.report_error.clone();
        if eval.outcome.passed {
            round.full_cmd_passed |= unit.key == "@all";
            let prev_cases = prev
                .cases_commit
                .clone()
                .or_else(|| prev.last_passed_commit.clone());
            let (fresh, was_told) =
                mark_passed_record(prev, main_commit, Some(main_report_error.clone()));
            round.changed_dirs.extend(was_told);
            round.upserts.insert(unit.key.clone(), fresh);
            if let Some(cases) = eval.outcome.test_cases {
                let rp = regression::plan_passing_report(
                    ctx,
                    unit,
                    prev_cases.as_deref(),
                    main_commit,
                    cases,
                )?;
                round.passing_reports.push(rp);
            }
            round.summaries.push(UnitSummary {
                block: unit.name.clone(),
                state: "pass".to_string(),
                cached: eval.cached,
                timed_out: false,
                culprit: None,
                failed_tests: Vec::new(),
                report_error: main_report_error,
            });
        } else {
            let failed = eval_failed_unit(
                ctx,
                unit,
                prev,
                existing,
                pruned_keys,
                main_commit,
                is_new_commit,
                eval.cached,
                eval.outcome,
            )?;
            if let Some((target, nb)) = failed.delivery {
                round.changed_dirs.insert(target.clone());
                round.new_blocks.entry(target).or_default().push(nb);
            }
            round.upserts.insert(unit.key.clone(), failed.rec);
            round.summaries.push(failed.summary);
        }
    }
    Ok(round)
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

/// Evaluate a failed unit: continue an existing failure, or bisect a new
/// (or previously `flaky`) failure to pinpoint its culprit and stage delivery.
#[allow(clippy::too_many_arguments)]
fn eval_failed_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    mut rec: BlockRecord,
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    main_commit: &str,
    is_new_commit: bool,
    cached: bool,
    outcome: RunOutcome,
) -> Result<FailedEval> {
    let main_report_error = outcome.report_error.clone();
    rec.last_tested_commit = Some(main_commit.to_string());
    rec.updated_at = crate::now();
    if !outcome.timed_out {
        rec.set_report_error(main_report_error.clone());
    }
    let failed_from = |o: &RunOutcome| -> Result<(Vec<String>, Vec<String>)> {
        match o.test_cases.as_deref() {
            Some(cases) => regression::failed_tests_for_run(ctx.db, &unit.key, cases),
            None => Ok((Vec::new(), Vec::new())),
        }
    };
    if rec.state == "failing" {
        let delivery = continue_failing(ctx, &mut rec, is_new_commit, outcome, failed_from)?;
        let summary = summary_from(&rec, cached, main_report_error);
        return Ok(FailedEval {
            rec,
            summary,
            delivery,
        });
    }

    // Newly failing, or previously `flaky` (re-check so a later deterministic
    // failure promotes to `failing` instead of staying hidden behind `flaky`).
    let prev_flaky_since = (rec.state == "flaky")
        .then(|| rec.first_failed_commit.clone())
        .flatten();
    let Some(last_good) = rec.last_passed_commit.clone() else {
        let (failed_tests, failed_files) = failed_from(&outcome)?;
        start_failing(
            &mut rec,
            "failing",
            main_commit,
            None,
            outcome,
            failed_tests,
            failed_files,
        );
        let summary = summary_from(&rec, cached, main_report_error);
        return Ok(FailedEval {
            rec,
            summary,
            delivery: None,
        });
    };
    let bisected = bisect_unit(ctx, unit, &last_good, main_commit)?;
    let (summary, delivery) = apply_bisect_result(
        ctx,
        unit,
        &mut rec,
        existing,
        pruned_keys,
        last_good,
        prev_flaky_since.as_deref(),
        main_commit,
        cached,
        main_report_error,
        outcome,
        bisected,
        failed_from,
    )?;
    Ok(FailedEval {
        rec,
        summary,
        delivery,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_bisect_result<F>(
    ctx: &EvalCtx<'_>,
    unit: &TestUnit,
    rec: &mut BlockRecord,
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    last_good: String,
    prev_flaky_since: Option<&str>,
    main_commit: &str,
    cached: bool,
    main_report_error: Option<String>,
    main_outcome: RunOutcome,
    bisected: BisectResult,
    failed_from: F,
) -> Result<(UnitSummary, Option<(Target, PendingBlock)>)>
where
    F: Fn(&RunOutcome) -> Result<(Vec<String>, Vec<String>)>,
{
    match bisected {
        BisectResult::Flaky => {
            let since = prev_flaky_since.unwrap_or(main_commit);
            start_failing(
                rec,
                "flaky",
                since,
                Some(last_good),
                main_outcome,
                Vec::new(),
                Vec::new(),
            );
            (rec.culprit_commit, rec.culprit_change, rec.culprit_dir) = (None, None, None);
            rec.culprit_external = false;
            (rec.alarm_text, rec.alarm_since) = (None, None);
            rec.clear_held();
            Ok((summary_from(rec, cached, main_report_error), None))
        }
        BisectResult::HistoryRewritten => {
            let (failed_tests, failed_files) = failed_from(&main_outcome)?;
            start_failing(
                rec,
                "failing",
                main_commit,
                Some(last_good),
                main_outcome,
                failed_tests,
                failed_files,
            );
            rec.culprit_commit = None;
            Ok((summary_from(rec, cached, main_report_error), None))
        }
        BisectResult::Culprit { commit, outcome } => {
            let (failed_tests, failed_files) = failed_from(&outcome)?;
            if unit.key == "@all" && tracked_by_named_block(existing, pruned_keys, &commit) {
                // Keep `@all` out of `failing` in `block_state` so it will not
                // linger in `part` mode, while still reporting `failing` for this run.
                let summary = UnitSummary {
                    block: unit.name.clone(),
                    state: "failing".to_string(),
                    cached,
                    timed_out: outcome.timed_out,
                    culprit: Some(commit),
                    failed_tests,
                    report_error: main_report_error,
                };
                return Ok((summary, None));
            }
            start_failing(
                rec,
                "failing",
                &commit,
                Some(last_good),
                outcome,
                failed_tests,
                failed_files,
            );
            rec.culprit_commit = Some(commit.clone());
            let delivery = deliver::stage_failure_delivery(ctx.repo, ctx.config, rec, &commit);
            Ok((summary_from(rec, cached, main_report_error), delivery))
        }
    }
}

fn continue_failing<F>(
    ctx: &EvalCtx<'_>,
    rec: &mut BlockRecord,
    is_new_commit: bool,
    outcome: RunOutcome,
    failed_from: F,
) -> Result<Option<(Target, PendingBlock)>>
where
    F: Fn(&RunOutcome) -> Result<(Vec<String>, Vec<String>)>,
{
    if is_new_commit {
        rec.subsequent_failures += 1;
    }
    if !outcome.timed_out {
        let (tests, files) = failed_from(&outcome)?;
        rec.failed_tests = tests;
        if outcome.test_cases.is_some() {
            rec.failed_files = files;
        }
    }
    rec.timed_out = outcome.timed_out;
    rec.output_tail = outcome.output_tail;
    maybe_set_alarm(rec, ctx.config.alarm_after);
    if deliver::is_retryable_held(rec)
        && let Some(culprit) = rec.culprit_commit.clone()
    {
        return Ok(deliver::stage_failure_delivery(
            ctx.repo, ctx.config, rec, &culprit,
        ));
    }
    Ok(None)
}

fn tracked_by_named_block(
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    commit: &str,
) -> bool {
    existing.values().any(|b| {
        !pruned_keys.contains(&b.block_key)
            && b.block_key != "@all"
            && b.state == "failing"
            && b.culprit_commit.as_deref() == Some(commit)
    })
}

fn summary_from(rec: &BlockRecord, cached: bool, report_error: Option<String>) -> UnitSummary {
    UnitSummary {
        block: rec.display_name.clone(),
        state: rec.state.clone(),
        cached,
        timed_out: rec.timed_out,
        culprit: rec.culprit_commit.clone(),
        failed_tests: rec.failed_tests.clone(),
        report_error,
    }
}

fn start_failing(
    rec: &mut BlockRecord,
    state: &str,
    first: &str,
    last_good: Option<String>,
    outcome: RunOutcome,
    failed_tests: Vec<String>,
    failed_files: Vec<String>,
) {
    rec.state = state.to_string();
    rec.first_failed_commit = Some(first.to_string());
    rec.last_good_commit = last_good;
    rec.subsequent_failures = 0;
    rec.timed_out = outcome.timed_out;
    rec.output_tail = outcome.output_tail;
    rec.failed_tests = failed_tests;
    rec.failed_files = failed_files;
}
