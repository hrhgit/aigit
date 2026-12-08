//! Commit testing orchestration: runs selected units sequentially, tracks
//! per-block pass/fail/flaky state, triggers bisect on new failures, commits
//! each round atomically to `state.db`, flushes durable agent notifications,
//! and appends git notes.

use crate::Result;
use crate::bisect::{BisectResult, EvalCtx, ReadsOutcome, bisect_unit};
use crate::case_store::{self, GoneTarget};
use crate::config::{Config, SelectScope, TestUnit, block_key};
use crate::coverage;
use crate::deliver::{self, PendingBlock, PendingGoneSend, PendingTell};
use crate::git::{Repo, short_id};
use crate::gone_store::{self, NewGoneAlarm};
pub use crate::notify::describe_problem;
use crate::notify::{self, TELL_KEY, Target};
use crate::readset::{self, Touched};
use crate::regression::{self, GoneDelivery, PassingReportPlan};
use crate::runner::RunOutcome;
use crate::state::{self, BlockRecord, StateDb};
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

enum ReadUpdate {
    Add(String, Touched),
    Replace(String, Touched),
    Clear(String),
}

/// Everything produced by one test round, staged in memory and committed in one
/// `BEGIN IMMEDIATE` SQLite transaction once `run_units` succeeds.
#[derive(Default)]
struct RoundPlan {
    summaries: Vec<UnitSummary>,
    pruned_keys: Vec<String>,
    upserts: BTreeMap<String, BlockRecord>,
    read_updates: Vec<ReadUpdate>,
    passing_reports: Vec<PassingReportPlan>,
    changed_dirs: BTreeSet<Target>,
    new_blocks: BTreeMap<Target, Vec<PendingBlock>>,
    pending_tells: Vec<PendingTell>,
    full_cmd_passed: bool,
    passed: bool,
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
    let units = select_units(repo, config, last_tested.as_deref(), main_commit, opts)?;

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
    let told = mark_checking_if_new(repo, &existing, is_new_commit);

    let mut ctx = EvalCtx::new(repo, db, config, main_commit);
    ctx.fresh = opts.fresh;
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
            deliver::release_checking_on_error(repo, db, config, &told, last_tested.as_deref());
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
    let gone_cutoff = crate::now() - i64::from(config.gone_days) * 86400;
    commit_round(db, &round, main_commit, gone_cutoff)?;
    deliver::flush_pending_tells(repo, db, config)?;

    let ran: Vec<&str> = round
        .summaries
        .iter()
        .filter(|s| !s.cached)
        .map(|s| s.block.as_str())
        .collect();
    if let Err(e) = coverage::check_ran(&mut ctx, &ran, last_tested.as_deref(), main_commit) {
        eprintln!("aigit-test：核对块的配置没做成：{}", e.message);
    }

    let all_blocks = db.list_blocks()?;
    let problems: Vec<&BlockRecord> = all_blocks
        .iter()
        .filter(|b| b.state == "failing" || b.state == "flaky")
        .collect();
    let passed = problems.is_empty();
    let note = write_note_if_changed(
        repo,
        main_commit,
        is_new_commit,
        &round.summaries,
        &problems,
    )?;
    Ok(RunReport {
        ok: true,
        skipped: false,
        notice: None,
        commit: Some(main_commit.to_string()),
        passed,
        units: round.summaries,
        note,
    })
}

fn select_units(
    repo: &Repo,
    config: &Config,
    last_tested: Option<&str>,
    main_commit: &str,
    opts: RunOpts,
) -> Result<Vec<TestUnit>> {
    let changed_buf: Vec<String>;
    let scope = match last_tested {
        None => SelectScope::Initial,
        _ if opts.fresh => SelectScope::Initial,
        Some(prev) if prev == main_commit => SelectScope::Changed(&[]),
        Some(prev) if repo.first_parent_chain(prev, main_commit)?.is_some() => {
            changed_buf = repo.changed_paths(prev, main_commit)?;
            SelectScope::Changed(&changed_buf)
        }
        Some(_) => SelectScope::Rewritten,
    };
    Ok(config.select(opts.force_all, scope))
}

fn mark_checking_if_new(
    repo: &Repo,
    existing: &BTreeMap<String, BlockRecord>,
    is_new_commit: bool,
) -> BTreeSet<Target> {
    let mut told = BTreeSet::new();
    if is_new_commit {
        told.extend(
            existing
                .values()
                .filter(|b| b.state == "failing")
                .filter_map(deliver::told_to),
        );
        for target in &told {
            notify::mark_checking(repo, target);
        }
    }
    told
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
    passed: bool,
    fresh: bool,
    reads: ReadsOutcome,
) {
    match reads {
        ReadsOutcome::Touched(t) if fresh && passed => {
            updates.push(ReadUpdate::Replace(unit.key.clone(), t));
        }
        ReadsOutcome::Touched(t) => updates.push(ReadUpdate::Add(unit.key.clone(), t)),
        ReadsOutcome::Disabled if fresh && passed && !unit.paths.is_empty() => {
            updates.push(ReadUpdate::Clear(unit.key.clone()));
        }
        _ => {}
    }
}

/// Complete `round` after `run_units` succeeded: stage `@all`-cleared blocks,
/// unrun failing blocks' alarm counts + held retries, pruned blocks, and
/// durable `pending_tells`.
#[allow(clippy::too_many_arguments)]
fn finalize_round(
    repo: &Repo,
    config: &Config,
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    units: &[TestUnit],
    told: &BTreeSet<Target>,
    main_commit: &str,
    is_new_commit: bool,
    round: &mut RoundPlan,
) {
    round.pruned_keys = pruned_keys.iter().cloned().collect();
    for key in pruned_keys {
        if let Some(b) = existing.get(key) {
            round.changed_dirs.extend(deliver::told_to(b));
        }
    }
    if round.full_cmd_passed {
        for name in config.blocks.keys() {
            let key = block_key(name);
            let prev = existing
                .get(&key)
                .cloned()
                .unwrap_or_else(|| BlockRecord::new_ok(key.clone(), name.clone()));
            let (fresh, was_told) = mark_passed_record(prev, main_commit, None);
            round.changed_dirs.extend(was_told);
            round.upserts.insert(key, fresh);
        }
    } else {
        update_unrun_failing_blocks(
            repo,
            config,
            existing,
            pruned_keys,
            units,
            is_new_commit,
            round,
        );
    }

    let mut active_failing = false;
    for (key, b) in existing {
        if pruned_keys.contains(key) || round.upserts.contains_key(key) {
            continue;
        }
        if b.state == "failing" || b.state == "flaky" {
            active_failing = true;
        }
    }
    if round
        .upserts
        .values()
        .any(|b| b.state == "failing" || b.state == "flaky")
    {
        active_failing = true;
    }
    round.passed = !active_failing;

    for target in told.union(&round.changed_dirs) {
        let sync = round.changed_dirs.contains(target) || round.new_blocks.contains_key(target);
        let new_blocks = round.new_blocks.remove(target).unwrap_or_default();
        round.pending_tells.push(PendingTell {
            target_dir: target.dir.clone(),
            tell_key: TELL_KEY.to_string(),
            target_change: target.via.clone(),
            action: if sync { "sync" } else { "confirm" }.to_string(),
            main_commit: main_commit.to_string(),
            new_blocks,
            payload: None,
        });
    }
}

fn update_unrun_failing_blocks(
    repo: &Repo,
    config: &Config,
    existing: &BTreeMap<String, BlockRecord>,
    pruned_keys: &BTreeSet<String>,
    units: &[TestUnit],
    is_new_commit: bool,
    round: &mut RoundPlan,
) {
    for (key, b) in existing {
        if pruned_keys.contains(key) || b.state != "failing" || units.iter().any(|u| u.key == *key)
        {
            continue;
        }
        let mut rec = b.clone();
        let mut dirty = false;
        if is_new_commit {
            rec.subsequent_failures += 1;
            rec.updated_at = crate::now();
            maybe_set_alarm(&mut rec, config.alarm_after);
            dirty = true;
        }
        if deliver::is_retryable_held(&rec)
            && let Some(culprit) = rec.culprit_commit.clone()
        {
            if let Some((target, nb)) =
                deliver::stage_failure_delivery(repo, config, &mut rec, &culprit)
            {
                round.changed_dirs.insert(target.clone());
                round.new_blocks.entry(target).or_default().push(nb);
            }
            dirty = true;
        }
        if dirty {
            round.upserts.insert(key.clone(), rec);
        }
    }
}

/// Persist all state changes and pending tells for one completed round inside
/// a single `BEGIN IMMEDIATE` transaction.
fn commit_round(
    db: &StateDb,
    round: &RoundPlan,
    main_commit: &str,
    gone_cutoff: i64,
) -> Result<()> {
    let tx = db.immediate_tx()?;
    let enqueue_gone_clear = |targets: Vec<GoneTarget>| -> Result<()> {
        for t in targets {
            deliver::upsert_pending_tell_tx(
                &tx,
                &PendingTell {
                    target_dir: t.told_dir,
                    tell_key: notify::gone_key(&t.display_name),
                    target_change: t.told_change,
                    action: "gone_clear".to_string(),
                    main_commit: String::new(),
                    new_blocks: Vec::new(),
                    payload: None,
                },
            )?;
        }
        Ok(())
    };

    for key in &round.pruned_keys {
        let cleared = case_store::delete_block_tx(&tx, key)?;
        enqueue_gone_clear(cleared)?;
    }
    for rec in round.upserts.values() {
        state::upsert_block_tx(&tx, rec)?;
    }
    for ru in &round.read_updates {
        match ru {
            ReadUpdate::Add(k, t) => readset::add_reads_tx(&tx, k, t)?,
            ReadUpdate::Replace(k, t) => readset::replace_reads_tx(&tx, k, t)?,
            ReadUpdate::Clear(k) => readset::clear_reads_tx(&tx, k)?,
        }
    }
    for rp in &round.passing_reports {
        let restored = gone_store::resolve_restored_gone_alarms_tx(&tx, &rp.block_key, &rp.curr)?;
        enqueue_gone_clear(restored)?;
        if let Some(g) = &rp.gone {
            commit_gone_plan(&tx, &rp.block_key, g, main_commit)?;
        }
        case_store::sync_test_cases_tx(&tx, &rp.block_key, &rp.prev, &rp.curr)?;
        case_store::set_block_cases_commit_tx(&tx, &rp.block_key, main_commit)?;
    }
    let expired = gone_store::prune_expired_gone_alarms_tx(&tx, gone_cutoff)?;
    enqueue_gone_clear(expired)?;
    for pt in &round.pending_tells {
        deliver::upsert_pending_tell_tx(&tx, pt)?;
    }
    state::set_meta_tx(&tx, "last_tested", main_commit)?;
    if round.passed {
        state::set_meta_tx(&tx, "last_passed", main_commit)?;
    }
    tx.commit()?;
    Ok(())
}

fn commit_gone_plan(
    tx: &rusqlite::Transaction<'_>,
    block_key: &str,
    g: &regression::GonePlan,
    main_commit: &str,
) -> Result<()> {
    match &g.delivery {
        GoneDelivery::Hold(held) => {
            gone_store::add_gone_alarm_tx(
                tx,
                &NewGoneAlarm {
                    block_key,
                    display_name: &g.display_name,
                    commit_sha: &g.culprit,
                    text: &g.alarm_text,
                    gone_tests: &g.gone,
                    skipped_tests: &g.skipped,
                    added_tests: &g.added,
                    held: Some(held),
                    told_dir: None,
                    told_change: None,
                },
            )?;
        }
        GoneDelivery::Send {
            target,
            display_dir,
            change,
            text,
            paths,
        } => {
            let alarm_id = gone_store::add_gone_alarm_tx(
                tx,
                &NewGoneAlarm {
                    block_key,
                    display_name: &g.display_name,
                    commit_sha: &g.culprit,
                    text: &g.alarm_text,
                    gone_tests: &g.gone,
                    skipped_tests: &g.skipped,
                    added_tests: &g.added,
                    held: None,
                    told_dir: Some(&target.dir),
                    told_change: target.via.as_deref(),
                },
            )?;
            let payload = serde_json::to_string(&PendingGoneSend {
                alarm_id,
                text: text.clone(),
                paths: paths.clone(),
                display_dir: display_dir.clone(),
                change: change.clone(),
            })?;
            deliver::upsert_pending_tell_tx(
                tx,
                &PendingTell {
                    target_dir: target.dir.clone(),
                    tell_key: notify::gone_key(&g.display_name),
                    target_change: target.via.clone(),
                    action: "gone_send".to_string(),
                    main_commit: main_commit.to_string(),
                    new_blocks: Vec::new(),
                    payload: Some(payload),
                },
            )?;
        }
    }
    Ok(())
}

/// Build the passing `BlockRecord` without touching SQLite; returns previous `told_to`.
fn mark_passed_record(
    rec: BlockRecord,
    commit: &str,
    report_error_update: Option<Option<String>>,
) -> (BlockRecord, Option<Target>) {
    let was_told = deliver::told_to(&rec);
    let mut fresh = rec.restart("ok");
    fresh.last_passed_commit = Some(commit.to_string());
    fresh.last_tested_commit = Some(commit.to_string());
    if let Some(err) = report_error_update {
        fresh.set_report_error(err);
    }
    (fresh, was_told)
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

fn maybe_set_alarm(rec: &mut BlockRecord, alarm_after: u32) {
    if rec.subsequent_failures < alarm_after {
        return;
    }
    let culprit = rec
        .culprit_commit
        .as_deref()
        .map_or(String::new(), |c| format!("（源自 {}）", short_id(c)));
    rec.alarm_since.get_or_insert_with(crate::now);
    rec.alarm_text = Some(format!(
        "块 {} 失败后又连续 {} 次主干测试仍未修好{culprit}",
        rec.display_name, rec.subsequent_failures
    ));
}
