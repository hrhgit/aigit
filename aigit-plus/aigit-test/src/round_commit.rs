//! Staging (`RoundPlan`) and atomic SQLite commit for a completed test round.
//!
//! All `block_state`, `read_sets`, `test_cases`, `gone_alarms`, `pending_tells`,
//! and `meta` (`last_tested`/`last_passed`) changes for one round commit inside
//! a single `BEGIN IMMEDIATE` transaction once `run_units` succeeds.

use crate::Result;
use crate::auto::{META_REFRESHED_AT, META_RUNS_SINCE_REFRESH, RefreshUpdate};
use crate::case_store::{self, GoneTarget};
use crate::config::{Config, TestUnit, block_key};
use crate::deliver::{self, PendingBlock, PendingGoneSend, PendingTell};
use crate::engine::UnitSummary;
use crate::git::{Repo, short_id};
use crate::gone_store::{self, NewGoneAlarm};
use crate::notify::{self, TELL_KEY, Target};
use crate::readset::{self, Touched};
use crate::regression::{self, GoneDelivery, PassingReportPlan};
use crate::state::{self, BlockRecord, StateDb};
use std::collections::{BTreeMap, BTreeSet};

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
    pub summaries: Vec<UnitSummary>,
    pub pruned_keys: Vec<String>,
    pub upserts: BTreeMap<String, BlockRecord>,
    pub read_updates: Vec<ReadUpdate>,
    pub passing_reports: Vec<PassingReportPlan>,
    pub changed_dirs: BTreeSet<Target>,
    pub new_blocks: BTreeMap<Target, Vec<PendingBlock>>,
    pub pending_tells: Vec<PendingTell>,
    pub full_cmd_passed: bool,
    pub passed: bool,
    pub refresh_update: RefreshUpdate,
}

/// Build the passing `BlockRecord` without touching SQLite; returns previous `told_to`.
pub(crate) fn mark_passed_record(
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

pub(crate) fn maybe_set_alarm(rec: &mut BlockRecord, alarm_after: u32) {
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

/// Complete `round` after `run_units` succeeded: stage `@all`-cleared blocks,
/// unrun failing blocks' alarm counts + held retries, pruned blocks, and
/// durable `pending_tells`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_round(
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
pub(crate) fn commit_round(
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
    for pt in &round.pending_tells {
        deliver::upsert_pending_tell_tx(&tx, pt)?;
    }
    state::set_meta_tx(&tx, "last_tested", main_commit)?;
    if round.passed {
        state::set_meta_tx(&tx, "last_passed", main_commit)?;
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
