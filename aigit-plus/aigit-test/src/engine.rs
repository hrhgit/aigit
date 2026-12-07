//! Commit testing orchestration: runs selected units sequentially, tracks
//! per-block pass/fail/flaky state, triggers bisect on new failures, manages
//! agent notifications, alerts, and git notes.

use crate::Result;
use crate::bisect::{BisectResult, EvalCtx, bisect_unit};
use crate::config::{Config, TestUnit, block_key};
use crate::git::{Repo, short_id, trailers};
use crate::notify::{self, ChangeDir, TellOutcome};
use crate::platform;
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

/// Evaluate `main_commit` according to `config` (or full suite when `force_all`),
/// update state, send/clear notifications, raise/clear alerts, and append a git note.
pub fn test_commit(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main_commit: &str,
    force_all: bool,
) -> Result<RunReport> {
    let last_tested = db.get_meta("last_tested")?;
    let is_new_commit = last_tested.as_deref() != Some(main_commit);
    let changed = diff_since_last(repo, last_tested.as_deref(), main_commit)?;
    let plan = config.select_plan(force_all, changed.as_deref());

    let mut ctx = EvalCtx::new(repo, db, config);
    let mut ran_keys: BTreeSet<String> = BTreeSet::new();
    let mut unit_summaries: Vec<UnitSummary> = Vec::new();
    let mut dirs_to_refresh: BTreeSet<String> = BTreeSet::new();
    let mut full_cmd_passed = false;

    for unit in &plan.units {
        ran_keys.insert(unit.key.clone());
        let summary = run_single_unit(
            &mut ctx,
            unit,
            main_commit,
            is_new_commit,
            &mut dirs_to_refresh,
            &mut full_cmd_passed,
        )?;
        unit_summaries.push(summary);
    }

    finalize_run(
        repo,
        db,
        config,
        main_commit,
        is_new_commit,
        force_all,
        full_cmd_passed,
        &ran_keys,
        &dirs_to_refresh,
        unit_summaries,
    )
}

fn diff_since_last(
    repo: &Repo,
    last_tested: Option<&str>,
    main_commit: &str,
) -> Result<Option<Vec<String>>> {
    match last_tested {
        Some(prev) if prev == main_commit => Ok(Some(vec![])),
        Some(prev) => match repo.first_parent_chain(prev, main_commit)? {
            Some(_) => Ok(Some(repo.changed_paths(prev, main_commit)?)),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

fn run_single_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    main_commit: &str,
    is_new_commit: bool,
    dirs_to_refresh: &mut BTreeSet<String>,
    full_cmd_passed: &mut bool,
) -> Result<UnitSummary> {
    let eval = ctx.eval(unit, main_commit, "testing", true)?;
    let prev = ctx
        .db
        .get_block(&unit.key)?
        .unwrap_or_else(|| BlockRecord::new_ok(unit.key.clone(), unit.name.clone()));

    if eval.outcome.passed {
        if unit.key == "@all" {
            *full_cmd_passed = true;
        }
        if let Some(dir) = mark_passed(ctx.db, prev, main_commit)? {
            dirs_to_refresh.insert(dir);
        }
        return Ok(UnitSummary {
            block: unit.name.clone(),
            state: "pass".to_string(),
            cached: eval.cached,
            timed_out: false,
            culprit: None,
        });
    }

    let updated = handle_unit_failure(ctx, unit, prev, main_commit, is_new_commit, eval.outcome)?;
    let summary = UnitSummary {
        block: unit.name.clone(),
        state: updated.state.clone(),
        cached: eval.cached,
        timed_out: updated.timed_out,
        culprit: updated.culprit_commit.clone(),
    };
    ctx.db.upsert_block(&updated)?;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn finalize_run(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main_commit: &str,
    is_new_commit: bool,
    force_all: bool,
    full_cmd_passed: bool,
    ran_keys: &BTreeSet<String>,
    dirs_to_refresh: &BTreeSet<String>,
    unit_summaries: Vec<UnitSummary>,
) -> Result<RunReport> {
    let mut dirs_to_refresh = dirs_to_refresh.clone();
    // If `@all` passed, all known and configured named blocks are also good at `main_commit`.
    if full_cmd_passed {
        let mut names: BTreeSet<String> = config.blocks.keys().cloned().collect();
        for existing in db.list_blocks()? {
            if let Some(name) = existing.block_key.strip_prefix("block:") {
                names.insert(name.to_string());
            }
        }
        for name in names {
            let key = block_key(&name);
            let prev = db
                .get_block(&key)?
                .unwrap_or_else(|| BlockRecord::new_ok(key, name));
            if let Some(dir) = mark_passed(db, prev, main_commit)? {
                dirs_to_refresh.insert(dir);
            }
        }
    }

    // For blocks NOT run in this cycle that are still failing, count this main test towards alert.
    if is_new_commit && !full_cmd_passed {
        for mut rec in db.list_blocks()? {
            if rec.state == "failing" && !ran_keys.contains(&rec.block_key) {
                rec.subsequent_failures += 1;
                rec.updated_at = platform::now_secs();
                maybe_set_alert(&mut rec, config.alert_after);
                db.upsert_block(&rec)?;
            }
        }
    }

    for dir in dirs_to_refresh {
        refresh_tell_for_dir(repo, db, config, &dir)?;
    }

    let all_blocks = db.list_blocks()?;
    let active_problems: Vec<&BlockRecord> = all_blocks
        .iter()
        .filter(|b| b.state == "failing" || b.state == "flaky")
        .collect();
    let overall_passed = active_problems.is_empty();

    db.set_meta("last_tested", main_commit)?;
    if overall_passed {
        db.set_meta("last_passed", main_commit)?;
    }

    let note = if is_new_commit || force_all {
        let text = build_note(&unit_summaries, &active_problems);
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
        passed: overall_passed,
        units: unit_summaries,
        note,
    })
}

fn mark_passed(db: &StateDb, mut rec: BlockRecord, commit: &str) -> Result<Option<String>> {
    let old_told = rec.told_dir.take();
    rec.last_passed_commit = Some(commit.to_string());
    rec.last_tested_commit = Some(commit.to_string());
    rec.state = "ok".to_string();
    rec.first_failed_commit = None;
    rec.last_good_commit = None;
    rec.culprit_commit = None;
    rec.culprit_change = None;
    rec.culprit_dir = None;
    rec.culprit_external = false;
    rec.subsequent_failures = 0;
    rec.timed_out = false;
    rec.output_tail.clear();
    rec.alert_message = None;
    rec.pending_message = None;
    rec.pending_reason = None;
    rec.updated_at = platform::now_secs();
    db.upsert_block(&rec)?;
    Ok(old_told)
}

fn handle_unit_failure(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    mut rec: BlockRecord,
    main_commit: &str,
    is_new_commit: bool,
    outcome: RunOutcome,
) -> Result<BlockRecord> {
    rec.last_tested_commit = Some(main_commit.to_string());
    rec.updated_at = platform::now_secs();

    if rec.state == "failing" {
        if is_new_commit {
            rec.subsequent_failures += 1;
        }
        rec.timed_out = outcome.timed_out;
        rec.output_tail = outcome.output_tail;
        maybe_set_alert(&mut rec, ctx.config.alert_after);
        return Ok(rec);
    }

    if rec.state == "flaky" {
        rec.timed_out = outcome.timed_out;
        rec.output_tail = outcome.output_tail;
        return Ok(rec);
    }

    let Some(last_good) = rec.last_passed_commit.clone() else {
        rec.state = "failing".to_string();
        rec.first_failed_commit = Some(main_commit.to_string());
        rec.last_good_commit = None;
        rec.subsequent_failures = 0;
        rec.timed_out = outcome.timed_out;
        rec.output_tail = outcome.output_tail;
        return Ok(rec);
    };

    match bisect_unit(ctx, unit, &last_good, main_commit)? {
        BisectResult::Flaky => {
            rec.state = "flaky".to_string();
            rec.first_failed_commit = Some(main_commit.to_string());
            rec.last_good_commit = Some(last_good);
            rec.culprit_commit = None;
            rec.culprit_change = None;
            rec.culprit_dir = None;
            rec.culprit_external = false;
            rec.subsequent_failures = 0;
            rec.timed_out = outcome.timed_out;
            rec.output_tail = outcome.output_tail;
            rec.alert_message = None;
            rec.pending_message = None;
            rec.pending_reason = None;
        }
        BisectResult::HistoryRewritten => {
            rec.state = "failing".to_string();
            rec.first_failed_commit = Some(main_commit.to_string());
            rec.last_good_commit = Some(last_good);
            rec.culprit_commit = None;
            rec.subsequent_failures = 0;
            rec.timed_out = outcome.timed_out;
            rec.output_tail = outcome.output_tail;
        }
        BisectResult::Culprit {
            commit: culprit,
            outcome: bad_out,
        } => {
            // If `@all` failed due to a commit already tracked by a failing named block,
            // avoid creating a duplicate failing `@all` record that would linger in `part` mode.
            if unit.key == "@all" && culprit_tracked_by_named_block(ctx.db, &culprit)? {
                return Ok(rec);
            }
            rec.state = "failing".to_string();
            rec.first_failed_commit = Some(culprit.clone());
            rec.last_good_commit = Some(last_good);
            rec.culprit_commit = Some(culprit.clone());
            rec.subsequent_failures = 0;
            rec.timed_out = bad_out.timed_out;
            rec.output_tail = bad_out.output_tail.clone();
            blame_and_notify(ctx.repo, ctx.db, ctx.config, &mut rec, &culprit)?;
        }
    }
    Ok(rec)
}

fn culprit_tracked_by_named_block(db: &StateDb, culprit: &str) -> Result<bool> {
    Ok(db.list_blocks()?.iter().any(|b| {
        b.block_key != "@all"
            && b.state == "failing"
            && b.culprit_commit.as_deref() == Some(culprit)
    }))
}

fn blame_and_notify(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    rec: &mut BlockRecord,
    culprit: &str,
) -> Result<()> {
    let msg = repo.commit_message(culprit).unwrap_or_default();
    let change = trailers(&msg, "Aigit-Change").pop();
    let text = notify::format_failure_text(
        &rec.display_name,
        culprit,
        rec.timed_out,
        config.timeout_secs,
        &rec.output_tail,
    );

    let Some(change_id) = change else {
        rec.culprit_change = None;
        rec.culprit_dir = None;
        rec.culprit_external = true;
        rec.told_dir = None;
        rec.pending_message = Some(text);
        rec.pending_reason = Some("external_commit".to_string());
        return Ok(());
    };

    rec.culprit_change = Some(change_id.clone());
    rec.culprit_external = false;
    let dir = match notify::find_dir_for_change(repo, &change_id) {
        ChangeDir::Here(dir) => dir,
        found => {
            let reason = match found {
                ChangeDir::Gone(_) => "dir_gone",
                _ => "dir_unknown",
            };
            rec.culprit_dir = None;
            rec.told_dir = None;
            rec.pending_message = Some(text);
            rec.pending_reason = Some(reason.to_string());
            return Ok(());
        }
    };

    rec.culprit_dir = Some(dir.clone());
    let mut texts = collect_dir_failure_texts(db, config, &dir, Some(&rec.block_key))?;
    texts.push(text.clone());
    let combined = texts.join("\n\n---\n\n");

    match notify::send_tell(repo, &dir, &combined) {
        TellOutcome::Delivered(d) => {
            rec.told_dir = Some(d);
            rec.pending_message = None;
            rec.pending_reason = None;
        }
        TellOutcome::Kept { reason, .. } => {
            rec.told_dir = None;
            rec.pending_message = Some(text);
            rec.pending_reason = Some(reason.to_string());
        }
    }
    Ok(())
}

fn collect_dir_failure_texts(
    db: &StateDb,
    config: &Config,
    dir: &str,
    exclude_key: Option<&str>,
) -> Result<Vec<String>> {
    let mut texts = Vec::new();
    for b in db.list_blocks()? {
        if exclude_key == Some(b.block_key.as_str()) {
            continue;
        }
        if b.state == "failing" && b.told_dir.as_deref() == Some(dir) {
            let commit = b.culprit_commit.as_deref().unwrap_or("");
            texts.push(notify::format_failure_text(
                &b.display_name,
                commit,
                b.timed_out,
                config.timeout_secs,
                &b.output_tail,
            ));
        }
    }
    Ok(texts)
}

fn refresh_tell_for_dir(repo: &Repo, db: &StateDb, config: &Config, dir: &str) -> Result<()> {
    let remaining = collect_dir_failure_texts(db, config, dir, None)?;
    notify::clear_or_update_tell(repo, dir, &remaining);
    Ok(())
}

fn maybe_set_alert(rec: &mut BlockRecord, alert_after: u32) {
    if rec.subsequent_failures < alert_after {
        return;
    }
    let culprit_part = match &rec.culprit_commit {
        Some(c) => format!("（源自 {}）", short_id(c)),
        None => String::new(),
    };
    rec.alert_message = Some(format!(
        "块 {} 失败后又连续 {} 次主干测试仍未修好{}",
        rec.display_name, rec.subsequent_failures, culprit_part
    ));
}

fn build_note(summaries: &[UnitSummary], active_problems: &[&BlockRecord]) -> String {
    if active_problems.is_empty() {
        let ran: Vec<&str> = summaries
            .iter()
            .filter(|s| s.block != "all")
            .map(|s| s.block.as_str())
            .collect();
        if ran.is_empty() {
            return "tests: pass".to_string();
        }
        return format!("tests: pass ({})", ran.join(", "));
    }
    let mut lines = vec!["tests: fail".to_string()];
    for b in active_problems {
        let mut line = if b.state == "flaky" {
            format!("- {}：时好时坏（不怪任何落地）", b.display_name)
        } else {
            let mut s = format!("- {}：失败", b.display_name);
            if b.timed_out {
                s.push_str("（超时）");
            }
            if let Some(c) = &b.culprit_commit {
                s.push_str(&format!("，源自 {}", short_id(c)));
            }
            s
        };
        if b.alert_message.is_some() {
            line.push_str(" [警报]");
        }
        lines.push(line);
    }
    lines.join("\n")
}
