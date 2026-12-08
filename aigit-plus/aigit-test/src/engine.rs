//! Commit testing orchestration: runs selected units sequentially, tracks
//! per-block pass/fail/flaky state, triggers bisect on new failures, manages
//! agent notifications, alerts, and git notes.

use crate::Result;
use crate::bisect::{BisectResult, EvalCtx, ReadsOutcome, bisect_unit};
use crate::config::{Config, SelectScope, TestUnit, block_key};
use crate::coverage;
use crate::git::{Repo, short_id, trailers};
pub use crate::notify::describe_problem;
use crate::notify::{self, Target};
use crate::regression;
use crate::runner::RunOutcome;
use crate::state::{BlockRecord, StateDb};
use serde::Serialize;
use std::collections::BTreeSet;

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
    /// `--fresh`: every block, and no outcome taken from the cache.
    pub fresh: bool,
}

/// Evaluate `main_commit` according to `config` (or full suite when `force_all`),
/// update state, send/clear notifications, raise/clear alerts, and append a git note.
pub fn test_commit(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main_commit: &str,
    opts: RunOpts,
) -> Result<RunReport> {
    let force_all = opts.force_all;
    let last_tested = db.get_meta("last_tested")?;
    let is_new_commit = last_tested.as_deref() != Some(main_commit);
    let changed_buf: Vec<String>;
    let scope = match last_tested.as_deref() {
        // Fresh or first run: every block runs under its own cache key.
        None => SelectScope::Initial,
        _ if opts.fresh => SelectScope::Initial,
        Some(prev) if prev == main_commit => SelectScope::Changed(&[]),
        Some(prev) if repo.first_parent_chain(prev, main_commit)?.is_some() => {
            changed_buf = repo.changed_paths(prev, main_commit)?;
            SelectScope::Changed(&changed_buf)
        }
        Some(_) => SelectScope::Rewritten,
    };
    let units = config.select(force_all, scope);

    // Prune blocks removed from git config so stale rows never poison verdicts or notes.
    let mut pruned_dirs = BTreeSet::new();
    for b in db.list_blocks()? {
        if !config.has_unit_key(&b.block_key) {
            pruned_dirs.extend(told_to(b.clone()));
            db.delete_block(&b.block_key)?;
        }
    }

    // A new main is about to be tested: every directory told about failures
    // waits for the result (`tell --checking`), since the words were about
    // the main tested before.
    let mut told = BTreeSet::new();
    if is_new_commit {
        let blocks = db.list_blocks()?.into_iter();
        told.extend(blocks.filter(|b| b.state == "failing").filter_map(told_to));
        for target in &told {
            notify::mark_checking(repo, target);
        }
    }

    let mut ctx = EvalCtx::new(repo, db, config, main_commit);
    ctx.fresh = opts.fresh;
    let (summaries, mut changed_dirs, full_cmd_passed) =
        match run_units(&mut ctx, &units, main_commit, is_new_commit) {
            Ok(res) => res,
            Err(e) => {
                release_checking_on_error(
                    repo,
                    db,
                    config,
                    &told,
                    last_tested.as_deref(),
                    main_commit,
                );
                return Err(e);
            }
        };
    changed_dirs.extend(pruned_dirs);
    let ran: Vec<&str> = summaries
        .iter()
        .filter(|s| !s.cached)
        .map(|s| s.block.as_str())
        .collect();
    if let Err(e) = coverage::check_ran(&mut ctx, &ran, last_tested.as_deref(), main_commit) {
        eprintln!("aigit-test：核对块的配置没做成：{}", e.message);
    }

    // For blocks NOT run in this cycle that are still failing, count this main test towards alarm.
    if is_new_commit && !full_cmd_passed {
        for mut rec in db.list_blocks()? {
            if rec.state == "failing" && !units.iter().any(|u| u.key == rec.block_key) {
                rec.subsequent_failures += 1;
                rec.updated_at = crate::now();
                maybe_set_alarm(&mut rec, config.alarm_after);
                db.upsert_block(&rec)?;
            }
        }
    }

    // Directories whose failures changed get them told again or cleared;
    // the other told directories have their words confirmed on
    // `main_commit`, told again when there was nothing to confirm.
    for target in told.union(&changed_dirs) {
        if changed_dirs.contains(target) || !notify::confirm_tell(repo, target, main_commit) {
            let (texts, paths) = dir_failures(repo, db, config, &target.dir, None)?;
            notify::clear_or_update_tell(repo, target, &texts, &paths, main_commit);
        }
    }

    let all_blocks = db.list_blocks()?;
    let problems: Vec<&BlockRecord> = all_blocks
        .iter()
        .filter(|b| b.state == "failing" || b.state == "flaky")
        .collect();
    let passed = problems.is_empty();
    db.set_meta("last_tested", main_commit)?;
    if passed {
        db.set_meta("last_passed", main_commit)?;
    }
    // The latest `tests` paragraph of the note is the newest result: written
    // for a new main, and again whenever the result on the same main changed.
    let text = notify::build_note(&summaries, &problems);
    let last = repo.note(main_commit)?;
    let note = if is_new_commit || !notify::same_result(last.as_deref(), &text) {
        repo.append_note(main_commit, &text)?;
        Some(text)
    } else {
        None
    };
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

/// Run `units` on `main_commit`. Returns what they came to, the directories
/// whose failures changed (told again or cleared at the end), and whether
/// `aigit-test.cmd` passed.
fn run_units(
    ctx: &mut EvalCtx<'_>,
    units: &[TestUnit],
    main_commit: &str,
    is_new_commit: bool,
) -> Result<(Vec<UnitSummary>, BTreeSet<Target>, bool)> {
    let db = ctx.db;
    let mut summaries = Vec::new();
    let mut changed_dirs = BTreeSet::new();
    let mut full_cmd_passed = false;
    for unit in units {
        let eval = ctx.eval(unit, main_commit, "testing", true)?;
        apply_read_set(db, unit, eval.outcome.passed, ctx.fresh, &eval.reads)?;
        let prev = stored(db, unit.key.clone(), unit.name.clone())?;
        let main_report_error = eval.outcome.report_error.clone();
        let rec = if eval.outcome.passed {
            full_cmd_passed |= unit.key == "@all";
            let prev_cases = prev
                .cases_commit
                .clone()
                .or_else(|| prev.last_passed_commit.clone());
            changed_dirs.extend(mark_passed(
                db,
                prev,
                main_commit,
                Some(main_report_error.clone()),
            )?);
            if let Some(cases) = eval.outcome.test_cases.as_deref() {
                regression::handle_passing_report(
                    ctx,
                    unit,
                    prev_cases.as_deref(),
                    main_commit,
                    cases,
                )?;
                db.set_block_cases_commit(&unit.key, main_commit)?;
            }
            None
        } else {
            let outcome = eval.outcome;
            let rec = unit_failed(ctx, unit, prev, main_commit, is_new_commit, outcome)?;
            db.upsert_block(&rec)?;
            Some(rec)
        };
        summaries.push(UnitSummary {
            block: unit.name.clone(),
            state: rec.as_ref().map_or("pass", |r| &r.state).to_string(),
            cached: eval.cached,
            timed_out: rec.as_ref().is_some_and(|r| r.timed_out),
            culprit: rec.as_ref().and_then(|r| r.culprit_commit.clone()),
            failed_tests: rec
                .as_ref()
                .map_or_else(Vec::new, |r| r.failed_tests.clone()),
            report_error: main_report_error,
        });
    }
    // If `@all` passed, all configured named blocks are also good at `main_commit`
    // (preserving each block's `cases_commit` so its JUnit baseline stays accurate).
    if full_cmd_passed {
        for name in ctx.config.blocks.keys() {
            let prev = stored(db, block_key(name), name.clone())?;
            changed_dirs.extend(mark_passed(db, prev, main_commit, None)?);
        }
    }
    Ok((summaries, changed_dirs, full_cmd_passed))
}

/// Clear any `--checking` markers sent before `run_units` failed so agent todos
/// do not stay frozen for up to `checkWait` (30 minutes).
fn release_checking_on_error(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    told: &BTreeSet<Target>,
    prev_main: Option<&str>,
    main_commit: &str,
) {
    for target in told {
        let rem = dir_failures(repo, db, config, &target.dir, None).ok();
        if rem.as_ref().is_some_and(|(t, _)| t.is_empty()) {
            notify::clear_or_update_tell(repo, target, &[], &[], main_commit);
        } else if !prev_main.is_some_and(|prev| notify::confirm_tell(repo, target, prev))
            && let Some((texts, paths)) = rem
        {
            notify::release_checking(repo, target, &texts, &paths);
        }
    }
}

/// Who was told about the block's failure, if anyone.
fn told_to(b: BlockRecord) -> Option<Target> {
    let dir = b.told_dir?;
    Some(Target {
        dir,
        via: b.told_change,
    })
}

/// The block as stored, or a new one that has not failed.
fn stored(db: &StateDb, key: String, name: String) -> Result<BlockRecord> {
    Ok(db
        .get_block(&key)?
        .unwrap_or_else(|| BlockRecord::new_ok(key, name)))
}

/// The block passed on `commit`: whatever was known of a failure goes.
/// Returns who had been told about it.
/// `report_error_update`: `Some(err)` updates `report_error` from this run;
/// `None` preserves any previous `report_error` (when cleared via `@all`).
fn mark_passed(
    db: &StateDb,
    rec: BlockRecord,
    commit: &str,
    report_error_update: Option<Option<String>>,
) -> Result<Option<Target>> {
    let mut fresh = rec.restart("ok");
    fresh.last_passed_commit = Some(commit.to_string());
    fresh.last_tested_commit = Some(commit.to_string());
    if let Some(err) = report_error_update {
        fresh.set_report_error(err);
    }
    db.upsert_block(&fresh)?;
    Ok(told_to(rec))
}

/// The block failed on `main_commit`. Already failing (or flaky), it only
/// counts on; newly failing, the landing that broke it is searched for and
/// its author told.
fn unit_failed(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    mut rec: BlockRecord,
    main_commit: &str,
    is_new_commit: bool,
    outcome: RunOutcome,
) -> Result<BlockRecord> {
    rec.last_tested_commit = Some(main_commit.to_string());
    rec.updated_at = crate::now();
    if !outcome.timed_out {
        rec.set_report_error(outcome.report_error.clone());
    }
    let failed_from = |o: &RunOutcome| -> Result<(Vec<String>, Vec<String>)> {
        match o.test_cases.as_deref() {
            Some(cases) => regression::failed_tests_for_run(ctx.db, &unit.key, cases),
            None => Ok((Vec::new(), Vec::new())),
        }
    };
    if rec.state == "failing" {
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
        maybe_set_alarm(&mut rec, ctx.config.alarm_after);
        retry_held_failure(ctx, &mut rec, main_commit)?;
        return Ok(rec);
    }

    // Newly failing, or previously `flaky` (re-check so a later deterministic
    // failure promotes to `failing` instead of staying hidden behind `flaky`).
    let prev_flaky_since = (rec.state == "flaky")
        .then(|| rec.first_failed_commit.clone())
        .flatten();
    let Some(last_good) = rec.last_passed_commit.clone() else {
        // Never passed: nothing to search back to.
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
        return Ok(rec);
    };
    match bisect_unit(ctx, unit, &last_good, main_commit)? {
        BisectResult::Flaky => {
            let since = prev_flaky_since.as_deref().unwrap_or(main_commit);
            start_failing(
                &mut rec,
                "flaky",
                since,
                Some(last_good),
                outcome,
                Vec::new(),
                Vec::new(),
            );
            (rec.culprit_commit, rec.culprit_change, rec.culprit_dir) = (None, None, None);
            rec.culprit_external = false;
            (rec.alarm_text, rec.alarm_since) = (None, None);
            rec.clear_held();
        }
        BisectResult::HistoryRewritten => {
            let (failed_tests, failed_files) = failed_from(&outcome)?;
            start_failing(
                &mut rec,
                "failing",
                main_commit,
                Some(last_good),
                outcome,
                failed_tests,
                failed_files,
            );
            rec.culprit_commit = None;
        }
        BisectResult::Culprit { commit, outcome } => {
            // If `@all` failed due to a commit already tracked by a failing named block,
            // avoid creating a duplicate failing `@all` record that would linger in `part` mode.
            if unit.key == "@all"
                && ctx.db.list_blocks()?.iter().any(|b| {
                    b.block_key != "@all"
                        && b.state == "failing"
                        && b.culprit_commit.as_deref() == Some(commit.as_str())
                })
            {
                return Ok(rec);
            }
            let (failed_tests, failed_files) = failed_from(&outcome)?;
            start_failing(
                &mut rec,
                "failing",
                &commit,
                Some(last_good),
                outcome,
                failed_tests,
                failed_files.clone(),
            );
            rec.culprit_commit = Some(commit.clone());
            blame_and_notify(ctx, &mut rec, &commit, main_commit, &failed_files)?;
        }
    }
    Ok(rec)
}

fn retry_held_failure(ctx: &EvalCtx<'_>, rec: &mut BlockRecord, main_commit: &str) -> Result<()> {
    if !matches!(
        rec.held_reason.as_deref(),
        Some("no_agent" | "tell_failed" | "dir_remote")
    ) {
        return Ok(());
    }
    if let Some(culprit) = rec.culprit_commit.clone() {
        let extra = rec.failed_files.clone();
        blame_and_notify(ctx, rec, &culprit, main_commit, &extra)?;
    }
    Ok(())
}

/// `rec` starts failing (`state`) from `first`: the count of failures
/// since starts over, and the run that failed is what is shown.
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

/// Tell the author of `culprit` (seen breaking the block on `main`) to fix
/// it, together with the other failures already told to the same directory.
/// What cannot be told is kept for `aigit test status`. Who the culprit is,
/// who was told and what is kept are all set anew here.
fn blame_and_notify(
    ctx: &EvalCtx<'_>,
    rec: &mut BlockRecord,
    culprit: &str,
    main: &str,
    extra_paths: &[String],
) -> Result<()> {
    let (repo, config) = (ctx.repo, ctx.config);
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    let mut paths = repo.commit_paths(culprit).unwrap_or_default();
    paths.extend(extra_paths.iter().cloned());
    paths.sort();
    paths.dedup();
    let text = notify::format_failure_text(
        &rec.display_name,
        culprit,
        rec.timed_out,
        config.timeout_secs,
        &rec.failed_tests,
        &rec.output_tail,
    );
    rec.culprit_external = change.is_none();
    rec.culprit_dir = None;
    let target = match &change {
        None => Err("external_commit"),
        Some(change) => notify::target_of(repo, change),
    };
    rec.culprit_change = change;
    let told = match target {
        Err(reason) => Err(reason),
        Ok(target) => {
            let path = match &target.via {
                Some(_) => target.dir.split_once(':').map_or("", |(_, p)| p),
                None => &target.dir,
            };
            rec.culprit_dir = Some(path.to_string());
            let (mut texts, mut all_paths) =
                dir_failures(repo, ctx.db, config, &target.dir, Some(&rec.block_key))?;
            texts.push(text.clone());
            all_paths.extend(paths.iter().cloned());
            all_paths.sort();
            all_paths.dedup();
            let combined = texts.join("\n\n---\n\n");
            notify::send_tell(repo, &target, &combined, &all_paths, main).map(|()| target)
        }
    };
    match told {
        Ok(target) => {
            rec.told_dir = Some(target.dir);
            rec.told_change = target.via;
            rec.clear_held();
        }
        Err(reason) => {
            rec.told_dir = None;
            rec.told_change = None;
            rec.held_text = Some(text);
            rec.held_reason = Some(reason.to_string());
            rec.held_paths = paths;
            rec.held_since.get_or_insert_with(crate::now);
        }
    }
    Ok(())
}

/// The failures told to `dir` (but the one of `exclude_key`): their texts
/// and the paths their landings changed.
fn dir_failures(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    dir: &str,
    exclude_key: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut texts = Vec::new();
    let mut paths = BTreeSet::new();
    for b in db.list_blocks()? {
        if exclude_key == Some(b.block_key.as_str())
            || b.state != "failing"
            || b.told_dir.as_deref() != Some(dir)
        {
            continue;
        }
        let commit = b.culprit_commit.as_deref().unwrap_or("");
        texts.push(notify::format_failure_text(
            &b.display_name,
            commit,
            b.timed_out,
            config.timeout_secs,
            &b.failed_tests,
            &b.output_tail,
        ));
        if !commit.is_empty()
            && let Ok(changed) = repo.commit_paths(commit)
        {
            paths.extend(changed);
        }
        paths.extend(b.failed_files.iter().cloned());
    }
    Ok((texts, paths.into_iter().collect()))
}

/// Persist read-set updates from a main-commit unit run: `--fresh` passing
/// runs replace (or clear when disabled) the block's stored read set so removed
/// dependencies stop firing stale `uncovered` alarms; normal runs only add.
fn apply_read_set(
    db: &StateDb,
    unit: &TestUnit,
    passed: bool,
    fresh: bool,
    reads: &ReadsOutcome,
) -> Result<()> {
    match reads {
        ReadsOutcome::Touched(touched) if fresh && passed => db.replace_reads(&unit.key, touched),
        ReadsOutcome::Touched(touched) => db.add_reads(&unit.key, touched),
        ReadsOutcome::Disabled if fresh && passed && !unit.paths.is_empty() => {
            db.clear_reads(&unit.key)
        }
        _ => Ok(()),
    }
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
