//! Staging (`RoundPlan`) and atomic SQLite commit for a completed test round.
//!
//! All `block_state`, `failures`, `read_sets`, `test_cases`, `gone_alarms`,
//! `pending_tells` (for `tests_gone`), `unit_defs` and `meta` changes for one
//! round commit inside a single `BEGIN IMMEDIATE` transaction once `run_units`
//! succeeds.

use crate::Result;
use crate::auto::{META_REFRESHED_AT, META_RUNS_SINCE_REFRESH, RefreshUpdate};
use crate::case_store::{self, GoneTarget};
use crate::config::{Config, TestUnit};
use crate::deliver::{self, PendingGoneSend, PendingTell};
use crate::engine::{RoundBase, UnitSummary};
use crate::evidence::{self, Evidence};
use crate::git::{Repo, short_id};
use crate::gone_store::{self, NewGoneAlarm};
use crate::notify;
use crate::readset::{self, Touched};
use crate::regression::{self, GoneDelivery, PassingReportPlan};
use crate::state::{self, BlockRecord, FailureRow, NotRunRecord, StateDb};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

/// When the last round ended, for `aigit-test.restHours`.
pub(crate) const META_TESTED_AT: &str = "tested_at";
pub(crate) const META_PENDING_NOTE_COMMIT: &str = "pending_note_commit";
pub(crate) const META_PENDING_NOTE_TEXT: &str = "pending_note_text";

pub(crate) enum ReadUpdate {
    /// Merge reads into `read_sets`; 3rd field marks `block_state.read_set_at` on pass.
    Add(String, Touched, bool),
    Replace(String, Touched),
    Clear(String),
}

/// Everything produced by one test round, staged in memory and committed in one
/// `BEGIN IMMEDIATE` SQLite transaction once `run_units` succeeds.
#[derive(Default)]
pub(crate) struct RoundPlan {
    pub(crate) sequence: u64,
    pub(crate) attempts: Vec<std::sync::Arc<crate::records::Attempt>>,
    pub(crate) items: BTreeMap<String, crate::shared::Item>,
    pub summaries: Vec<UnitSummary>,
    pub pruned_keys: Vec<String>,
    pub upserts: BTreeMap<String, BlockRecord>,
    /// Per-block replacement rows for `failures` (`source = "full"`); empty vec clears.
    pub failure_updates: BTreeMap<String, Vec<FailureRow>>,
    /// Blocks whose fast compile passed this round, clearing any stale `source = "fast"` rows.
    pub clear_fast_failures: BTreeSet<String>,
    /// Receiver-only full replacement of `failures` rows per block.
    pub received_failures: BTreeMap<String, Vec<FailureRow>>,
    pub read_updates: Vec<ReadUpdate>,
    pub passing_reports: Vec<PassingReportPlan>,
    pub full_cmd_passed: bool,
    /// Definitions of the units concluded this round (`unit_defs`).
    pub defs: BTreeMap<String, String>,
    /// Failures this round did not confirm on main: rechecks that timed out,
    /// `not_run` units, and named failures left alone by a suite-only round.
    pub unverified: BTreeSet<String>,
    /// Units whose command could not start this round (exit 126/127 or spawn failure).
    pub not_run: BTreeMap<String, NotRunRecord>,
    /// Units that ran (pass, fail, or timeout) this round and should clear any prior `not_run` alarm.
    pub cleared_not_run: BTreeSet<String>,
    /// Whether this round settled every named block (it is not suite-only).
    pub part_round: bool,
    /// The configuration this round ran under (`meta['config_def']`).
    pub config_def: String,
    pub automatic_retry: bool,
    pub received: Option<crate::shared::Received>,
    pub(crate) received_snapshot: Option<crate::shared::Snapshot>,
    pub passed: bool,
    /// Optional human-facing notice when a round ran but stayed inconclusive.
    pub notice: Option<String>,
    /// The note for main; `None` when nothing was concluded beyond unverified failures.
    pub note_text: Option<String>,
    pub refresh_update: RefreshUpdate,
}

/// Build the passing `BlockRecord` without touching SQLite.
pub(crate) fn mark_passed_record(
    rec: BlockRecord,
    commit: &str,
    report_error_update: Option<Option<String>>,
) -> BlockRecord {
    let mut fresh = rec.restart("ok");
    fresh.last_passed_commit = Some(commit.to_string());
    fresh.last_tested_commit = Some(commit.to_string());
    if let Some(err) = report_error_update {
        fresh.set_report_error(err);
    }
    fresh
}

pub(crate) fn maybe_set_alarm(rec: &mut BlockRecord, culprit: Option<&str>, alarm_after: u32) {
    if rec.subsequent_failures < alarm_after {
        return;
    }
    let culprit = culprit.map_or(String::new(), |c| format!("（源自 {}）", short_id(c)));
    rec.alarm_since.get_or_insert_with(crate::now);
    rec.alarm_text = Some(format!(
        "块 {} 失败后又连续 {} 次主干测试仍未修好{culprit}",
        rec.display_name, rec.subsequent_failures
    ));
}

/// Complete `round` after `run_units` succeeded: stage unrun failing blocks'
/// alarm counts, pruned blocks, and the commit note.
pub(crate) fn finalize_round(
    repo: &Repo,
    config: &Config,
    ev: &Evidence,
    base: &RoundBase,
    units: &[TestUnit],
    round: &mut RoundPlan,
) {
    round.pruned_keys = base.pruned_keys.iter().cloned().collect();
    update_unrun_failing_blocks(repo, config, base, units, round);

    let final_blocks = collect_final_blocks(base, &round.upserts);
    let final_failures = collect_final_failures(base, round);
    round.part_round = !base.suite_only;
    let ran = |key: &str| units.iter().any(|u| u.key == key);
    let suite_blames: BTreeSet<&str> = round
        .summaries
        .iter()
        .filter(|s| s.block == "all" && s.state == "failing")
        .filter_map(|s| s.culprit.as_deref())
        .collect();
    let outside = |b: &BlockRecord| {
        let blamed = final_failures.get(&b.block_key).is_some_and(|rows| {
            rows.iter()
                .filter_map(|r| r.culprit_commit.as_deref())
                .any(|c| suite_blames.contains(c))
        });
        base.suite_only
            && b.block_key != "@all"
            && !ran(&b.block_key)
            && !blamed
            && !ev.block_stands_on(b, &base.main)
    };
    let failing: Vec<&BlockRecord> = final_blocks
        .into_iter()
        .filter(|b| b.is_problem())
        .collect();
    for b in &failing {
        if outside(b) {
            round.unverified.insert(b.block_key.clone());
        }
    }
    let problems: Vec<_> = failing
        .iter()
        .copied()
        .filter(|b| !round.unverified.contains(&b.block_key))
        .collect();
    let inconclusive = !round.unverified.is_empty() || base.part_unsettled;
    round.passed = problems.is_empty() && !inconclusive;
    round.notice = (problems.is_empty() && base.part_unsettled && round.unverified.is_empty())
        .then(|| {
            "整套命令已通过，但 part 模式下的命名块尚未在当前主干核实，暂不写 tests: pass"
                .to_string()
        });
    let confirmed_by_suite = round
        .summaries
        .iter()
        .any(|s| s.block == "all" && s.state != "pass" && !s.unverified);
    let suite_not_run = round
        .summaries
        .iter()
        .any(|s| s.block == "all" && s.not_run);
    let has_not_run = !round.not_run.is_empty();
    let write_note = !inconclusive
        || (!problems.is_empty() && (!base.suite_only || confirmed_by_suite))
        || (has_not_run && (!base.suite_only || suite_not_run));
    round.note_text = write_note.then(|| {
        if problems.is_empty() && has_not_run {
            notify::build_not_run_note(&round.not_run)
        } else {
            notify::build_note_with_failures(
                &round.summaries,
                &problems,
                &final_failures,
                &round.not_run,
            )
        }
    });
}

fn collect_final_blocks<'a>(
    base: &'a RoundBase,
    upserts: &'a BTreeMap<String, BlockRecord>,
) -> Vec<&'a BlockRecord> {
    let mut final_blocks: Vec<&BlockRecord> = base
        .existing
        .iter()
        .filter(|(key, _)| !base.pruned_keys.contains(*key) && !upserts.contains_key(*key))
        .map(|(_, b)| b)
        .collect();
    final_blocks.extend(upserts.values());
    final_blocks
        .sort_by(|a, b| (&a.display_name, &a.block_key).cmp(&(&b.display_name, &b.block_key)));
    final_blocks
}

fn collect_final_failures(
    base: &RoundBase,
    round: &RoundPlan,
) -> BTreeMap<String, Vec<FailureRow>> {
    let mut map: BTreeMap<String, Vec<FailureRow>> = BTreeMap::new();
    for (key, rows) in &base.existing_failures {
        if base.pruned_keys.contains(key) {
            continue;
        }
        let mut kept = Vec::new();
        for row in rows {
            if row.source == "fast" && round.clear_fast_failures.contains(key) {
                continue;
            }
            if row.source == "full" && round.failure_updates.contains_key(key) {
                continue;
            }
            kept.push(row.clone());
        }
        if !kept.is_empty() {
            map.insert(key.clone(), kept);
        }
    }
    for (key, rows) in &round.failure_updates {
        if !rows.is_empty() {
            map.entry(key.clone()).or_default().extend(rows.clone());
        }
    }
    map
}

/// Failing blocks this round did not run: their inputs did not change, so
/// the failure stands on this main too (counted toward the alarm).
fn update_unrun_failing_blocks(
    repo: &Repo,
    config: &Config,
    base: &RoundBase,
    units: &[TestUnit],
    round: &mut RoundPlan,
) {
    for (key, b) in &base.existing {
        let ran = units.iter().any(|u| u.key == *key);
        if base.pruned_keys.contains(key) || b.state != "failing" || ran {
            continue;
        }
        if base.is_new_part_commit && !base.suite_only {
            let mut rec = b.clone();
            rec.subsequent_failures += 1;
            rec.updated_at = crate::now();
            let culprit = base
                .existing_failures
                .get(key)
                .and_then(|rows| state::earliest_culprit(Some(repo), rows))
                .and_then(|r| r.culprit_commit.as_deref());
            maybe_set_alarm(&mut rec, culprit, config.alarm_after);
            round.upserts.insert(key.clone(), rec);
        }
    }
}

/// Persist all state changes and `tests_gone` pending tells for one completed
/// round inside a single `BEGIN IMMEDIATE` transaction.
pub(crate) fn commit_round(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    round: &RoundPlan,
    main_commit: &str,
    gone_cutoff: i64,
) -> Result<()> {
    let subscribers = crate::changed::subscribers(repo)?;
    let tx = db.immediate_tx()?;
    let watch = crate::changed::Watch::start(subscribers, &tx)?;
    let enqueue_gone_clear = |targets: Vec<GoneTarget>| -> Result<()> {
        for t in targets {
            deliver::upsert_pending_tell_tx(
                &tx,
                &PendingTell {
                    target_dir: t.told_dir,
                    tell_key: notify::gone_key(&t.display_name),
                    action: "gone_clear".to_string(),
                    main_commit: String::new(),
                    payload: None,
                },
            )?;
        }
        Ok(())
    };

    if let Some(result) = &round.received {
        for key in &round.pruned_keys {
            tx.execute("DELETE FROM block_state WHERE block_key=?1", [key])?;
            tx.execute("DELETE FROM failures WHERE block_key=?1", [key])?;
        }
        for (key, rows) in &round.received_failures {
            tx.execute("DELETE FROM failures WHERE block_key=?1", [key])?;
            // Group rows by source ("fast" / "full") so primary keys stay clean.
            let mut by_src: BTreeMap<&str, Vec<FailureRow>> = BTreeMap::new();
            for row in rows {
                by_src
                    .entry(row.source.as_str())
                    .or_default()
                    .push(row.clone());
            }
            for (src, src_rows) in by_src {
                state::replace_source_failures_tx(&tx, src, key, &src_rows)?;
            }
        }
        let cleared = gone_store::remove_gone_alarms_tx(&tx, &result.removed)?;
        enqueue_gone_clear(cleared)?;
        for (key, alarm) in &result.added {
            commit_gone_plan(&tx, key, alarm, main_commit)?;
        }
    } else {
        for key in &round.pruned_keys {
            enqueue_gone_clear(case_store::delete_block_tx(&tx, key)?)?;
        }
        for key in &round.clear_fast_failures {
            state::clear_source_failures_tx(&tx, "fast", key)?;
        }
        for (key, rows) in &round.failure_updates {
            state::replace_source_failures_tx(&tx, "full", key, rows)?;
        }
    }
    for rec in round.upserts.values() {
        state::upsert_block_tx(&tx, rec)?;
    }
    for ru in &round.read_updates {
        match ru {
            ReadUpdate::Add(k, t, mark) => readset::add_reads_tx(&tx, k, t, *mark)?,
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
    evidence::commit_tx(
        &tx,
        &round.defs,
        &round.pruned_keys,
        &round.config_def,
        &round.unverified,
        round.part_round.then_some(main_commit),
    )?;
    if let Some(result) = &round.received {
        if let Some(snapshot) = &round.received_snapshot {
            snapshot.store(&tx)?;
        }
        state::set_meta_tx(&tx, "received_oid", &result.oid)?;
        state::set_meta_tx(&tx, "received_status", "settled")?;
        state::set_meta_tx(&tx, "received_for", main_commit)?;
        if !round.passed {
            tx.execute(
                "DELETE FROM meta WHERE key='last_passed' AND value=?1",
                [main_commit],
            )?;
        }
    }
    state::update_not_run_tx(
        &tx,
        &round.not_run,
        &round.cleared_not_run,
        &round.pruned_keys,
    )?;
    if round.automatic_retry {
        state::set_meta_tx(
            &tx,
            evidence::META_AUTO_RETRY,
            &evidence::retry_identity(main_commit, config),
        )?;
    }
    state::set_meta_tx(&tx, "last_tested", main_commit)?;
    state::set_meta_tx(&tx, META_TESTED_AT, &crate::now().to_string())?;
    if round.passed {
        state::set_meta_tx(&tx, "last_passed", main_commit)?;
    }
    if let Some(text) = &round.note_text {
        state::set_meta_tx(&tx, META_PENDING_NOTE_COMMIT, main_commit)?;
        state::set_meta_tx(&tx, META_PENDING_NOTE_TEXT, text)?;
    }
    match round.refresh_update {
        RefreshUpdate::None => {}
        RefreshUpdate::Reset(at) => {
            state::set_meta_tx(&tx, META_REFRESHED_AT, &at.to_string())?;
            state::set_meta_tx(&tx, META_RUNS_SINCE_REFRESH, "0")?;
        }
        RefreshUpdate::Increment(runs) => {
            state::set_meta_tx(&tx, META_RUNS_SINCE_REFRESH, &runs.to_string())?;
        }
    }
    crate::shared::stage(&tx, db, config, main_commit, round)?;
    let plugins = watch.finish(&tx)?;
    tx.commit()?;
    crate::changed::notify(repo, plugins);
    Ok(())
}

/// Whether `state.db` holds a durable commit note that has not yet been flushed
/// to `refs/notes/aigit` (e.g. after a crash right after `commit_round`).
pub(crate) fn has_pending_note(db: &StateDb) -> Result<bool> {
    let commit = db.get_meta(META_PENDING_NOTE_COMMIT)?;
    let text = db.get_meta(META_PENDING_NOTE_TEXT)?;
    Ok(commit.as_deref().is_some_and(|c| !c.is_empty()) && text.is_some())
}

/// Flush any durably staged `refs/notes/aigit` paragraph idempotently and clear
/// the pending markers once the note matches. Returns `Some(text)` if a new
/// paragraph was appended.
pub(crate) fn flush_pending_note(repo: &Repo, db: &StateDb) -> Result<Option<String>> {
    let commit = db.get_meta(META_PENDING_NOTE_COMMIT)?;
    let text = db.get_meta(META_PENDING_NOTE_TEXT)?;
    let wrote = match (commit.filter(|c| !c.is_empty()), text) {
        (Some(commit), Some(text)) => {
            let existing = repo.note(&commit)?;
            if !notify::same_result(existing.as_deref(), &text) {
                repo.append_note(&commit, &text)?;
                Some(text)
            } else {
                None
            }
        }
        _ => None,
    };
    let tx = db.immediate_tx()?;
    tx.execute(
        "DELETE FROM meta WHERE key IN (?1, ?2)",
        params![META_PENDING_NOTE_COMMIT, META_PENDING_NOTE_TEXT],
    )?;
    tx.commit()?;
    Ok(wrote)
}

fn commit_gone_plan(
    tx: &rusqlite::Transaction<'_>,
    block_key: &str,
    g: &regression::GonePlan,
    main_commit: &str,
) -> Result<()> {
    let (held, told_dir) = match &g.delivery {
        GoneDelivery::Hold(held) => (Some(held), None),
        GoneDelivery::Send { dir, .. } => (None, Some(dir.as_str())),
        GoneDelivery::Remote => (None, None),
    };
    let alarm_id = gone_store::add_gone_alarm_tx(
        tx,
        &NewGoneAlarm {
            created_at: g.created_at,
            block_key,
            display_name: &g.display_name,
            commit_sha: &g.culprit,
            text: &g.alarm_text,
            gone_tests: &g.gone,
            skipped_tests: &g.skipped,
            added_tests: &g.added,
            held,
            told_dir,
        },
    )?;
    if let GoneDelivery::Send {
        dir,
        change,
        text,
        paths,
    } = &g.delivery
    {
        let payload = serde_json::to_string(&PendingGoneSend {
            alarm_id,
            text: text.clone(),
            paths: paths.clone(),
            dir: dir.clone(),
            change: change.clone(),
        })?;
        deliver::upsert_pending_tell_tx(
            tx,
            &PendingTell {
                target_dir: dir.clone(),
                tell_key: notify::gone_key(&g.display_name),
                action: "gone_send".to_string(),
                main_commit: main_commit.to_string(),
                payload: Some(payload),
            },
        )?;
    }
    Ok(())
}
