//! Build `aigit test status [--json]` from `state.db` (`block_state`, `failures`,
//! `gone_alarms`, `uncovered`) and current progress from aigit-fix.

mod render;
mod types;
pub use render::render_text;
pub use types::{
    AlarmInfo, CulpritInfo, FailureInfo, FailureItemInfo, HeldInfo, Notification, StatusReport,
    UncoveredFile, UntestedInfo,
};

use crate::Result;
use crate::config::Config;
use crate::coverage;
use crate::git::Repo;
use crate::notify::failure_key;
use crate::problems::{HeldTellRow, Progress, TellRow};
use crate::state::{
    BlockRecord, FailureRow, RunningInfo, StateDb, derive_block_summary, is_worker_locked,
    worker_idle_lock,
};
use aigit_plugin_kit::{git::MAIN_REF, snapshot};
use std::collections::{BTreeMap, BTreeSet};

/// The `status --json` answer, reused while everything it was read from is
/// unchanged. A running worker is never answered from the snapshot: a killed
/// worker frees its lock without touching any file.
pub fn answer(repo: &Repo) -> Result<serde_json::Value> {
    let compute = || {
        let report = collect(repo)?;
        Ok(snapshot::Answer {
            keep: report.running.is_none(),
            value: serde_json::to_value(report)?,
        })
    };
    let files = [
        "state.db",
        "state.db-wal",
        "received/state.db",
        "received/state.db-wal",
        "fast/results.json",
        "shared.json",
        "../fix/state.json",
    ];
    let inputs = snapshot::Inputs {
        refs: &[MAIN_REF],
        files: files.map(|f| repo.state_dir.join(f)).to_vec(),
        locks: vec![worker_idle_lock(&repo.state_dir)],
    };
    snapshot::answer(repo, &repo.state_dir, inputs, compute)
}

/// Collect live repository, config, lock, and state information into a `StatusReport`.
pub fn collect(repo: &Repo) -> Result<StatusReport> {
    let config = Config::load(repo)?;
    let configured = config.is_configured();
    let main = repo.main_commit()?;
    let mut db = StateDb::open_if_exists(&crate::shared::db_dir(repo, &config))?;
    let shared = crate::shared::status(db.as_ref(), &config, main.as_deref())?;
    if config.receives() && shared.as_ref().is_some_and(|s| s.state != "settled") {
        db = None;
    }
    let meta = |key| db.as_ref().map(|db| db.get_meta(key)).transpose();
    let (last_tested, last_passed) = (
        meta("last_tested")?.flatten(),
        meta("last_passed")?.flatten(),
    );

    let running = if is_worker_locked(&repo.state_dir)? {
        let said = db.as_ref().map(StateDb::get_running).transpose()?.flatten();
        said.or_else(|| {
            Some(RunningInfo {
                pid: 0,
                commit: main.clone().unwrap_or_default(),
                phase: "starting".to_string(),
                block: String::new(),
                started_at: crate::now(),
                target_commit: None,
                child_pgid: None,
            })
        })
    } else {
        None
    };

    let mut untested = UntestedInfo::default();
    if configured && let Some(main) = &main {
        let anchor = match running.as_ref() {
            Some(r) if r.phase == "starting" => last_tested.as_deref(),
            Some(r) => r
                .target_commit
                .as_deref()
                .filter(|c| !c.is_empty())
                .or_else(|| (r.phase == "testing").then_some(r.commit.as_str()))
                .or(last_tested.as_deref()),
            None => last_tested.as_deref(),
        };
        untested.commits = match anchor {
            Some(from) => repo.first_parent_chain(from, main)?,
            None => None,
        }
        .unwrap_or_else(|| vec![main.clone()]);
        untested.count = untested.commits.len();
    }

    let fast_snap = crate::fast::snapshot(&repo.state_dir.join("fast"))?;
    let fast = (fast_snap.definition == config.fingerprint && !fast_snap.checks.is_empty())
        .then_some(fast_snap);
    let fast_main = fast.as_ref().map(|f| f.main.as_str());

    let mut notifications = Vec::new();
    let (failures, held, alarms) = collect_state_items(
        repo,
        db.as_ref(),
        &config,
        last_tested.as_deref(),
        fast_main,
        &mut notifications,
    )?;

    let notice = if !configured && config.fast_commands.is_empty() {
        Some("没有配测试命令".to_string())
    } else if main.is_none() {
        Some("主干 refs/aigit/main 尚未初始化".to_string())
    } else {
        None
    };

    let mut registration = crate::registration(repo)?;
    if registration.any && crate::shared::behind(repo, &config)? {
        registration.complete = false;
        registration.missing.push("测试结果收发登记".into());
    }
    Ok(StatusReport {
        fast,
        ok: true,
        configured,
        installed: registration.complete,
        registration,
        mode: config.mode.as_str().to_string(),
        main,
        last_tested,
        last_passed,
        running,
        untested,
        rest_until: match db.as_ref() {
            Some(db) if !config.receives() => crate::worker::resting_until(db, &config)?,
            _ => None,
        },
        failures,
        held,
        alarms,
        notifications,
        notice,
        shared,
    })
}

fn collect_state_items(
    repo: &Repo,
    db: Option<&StateDb>,
    config: &Config,
    last_tested: Option<&str>,
    fast_main: Option<&str>,
    notifications: &mut Vec<Notification>,
) -> Result<(Vec<FailureInfo>, Vec<HeldInfo>, Vec<AlarmInfo>)> {
    let (mut failures, mut held, mut alarms) = (Vec::new(), Vec::new(), Vec::new());
    let Some(db) = db else {
        return Ok((failures, held, alarms));
    };
    let progress = crate::problems::status(repo)?;
    collect_block_items(
        &progress,
        repo,
        db,
        config,
        last_tested,
        fast_main,
        notifications,
        &mut failures,
        &mut held,
        &mut alarms,
    )?;
    for (key, rec) in db.list_not_run()? {
        if !config.has_any_unit_key(&key) {
            continue;
        }
        let reason = crate::notify::short_not_run_reason(&rec.reason);
        alarms.push(AlarmInfo {
            dir: None,
            kind: "not_run".to_string(),
            text: format!(
                "块 {} 的测试命令没跑起来（{}）：{}。若缺少工具，请用 git config --add aigit-test.env PATH=<工具目录>:$PATH 补齐 PATH",
                rec.block, rec.command, reason
            ),
            since: rec.since,
            block: rec.block,
            subsequent_failures: 0,
            culprit_commit: None,
            gone_tests: Vec::new(),
            skipped_tests: Vec::new(),
            added_tests: Vec::new(),
            files: Vec::new(),
        });
    }
    alarms.extend(uncovered_alarms(db, config)?);
    collect_gone_items(db, config, &progress, &mut alarms)?;
    Ok((failures, held, alarms))
}

#[allow(clippy::too_many_arguments)]
fn collect_block_items(
    progress: &Progress,
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    last_tested: Option<&str>,
    fast_main: Option<&str>,
    notifications: &mut Vec<Notification>,
    failures: &mut Vec<FailureInfo>,
    held: &mut Vec<HeldInfo>,
    alarms: &mut Vec<AlarmInfo>,
) -> Result<()> {
    let unverified = crate::evidence::unverified(db)?;
    let blocks: BTreeMap<String, BlockRecord> = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    let failures_by_block = group_failures(db.list_failures()?);
    let tells = &progress.notifications;
    let unavailable = &progress.held;

    let tell_by_key: BTreeMap<String, &TellRow> =
        tells.iter().map(|t| (t.tell_key.clone(), t)).collect();
    let held_by_key: BTreeMap<String, &HeldTellRow> = unavailable
        .iter()
        .map(|h| (h.tell_key.clone(), h))
        .collect();

    // Show notifications confirmed for the tested revision.
    for tell in tells {
        if tell.confirmed_main.is_empty()
            || !config.has_any_unit_key(&tell.block_key)
            || unverified.contains(&tell.block_key)
            || !std::path::Path::new(&tell.target_dir).is_dir()
        {
            continue;
        }
        let has_fast = failures_by_block
            .get(&tell.block_key)
            .is_some_and(|rows| rows.iter().any(|r| r.source == "fast"));
        let confirmed_current = match (last_tested, fast_main) {
            (Some(lt), _) if tell.confirmed_main == lt => true,
            (_, Some(fm)) if has_fast && tell.confirmed_main == fm => true,
            (None, None) => true,
            _ => false,
        };
        if !confirmed_current {
            continue;
        }
        let block_name = blocks
            .get(&tell.block_key)
            .map(|b| b.display_name.clone())
            .unwrap_or_else(|| display_name_for(&tell.block_key));
        notifications.push(Notification {
            dir: tell.target_dir.clone(),
            key: tell.tell_key.clone(),
            main: tell.confirmed_main.clone(),
            block: block_name,
            culprit_commit: tell.culprit_commit.clone(),
        });
    }

    // Include problems still waiting for delivery.
    for h in unavailable {
        if !config.has_any_unit_key(&h.block_key) {
            continue;
        }
        held.push(HeldInfo {
            dir: h.dir.clone(),
            key: h.tell_key.clone(),
            todo: h.todo,
            paths: h.paths.clone(),
            text: h.text.clone(),
            reason: h.reason.clone(),
            since: h.since,
            block: h.display_name.clone(),
            commit: Some(h.culprit_commit.clone()),
            change: h.culprit_change.clone(),
        });
    }

    let ordered_keys = ordered_blocks(config, &blocks, &failures_by_block);
    for (display_name, block_key) in ordered_keys {
        let block = blocks.get(&block_key);
        let rows = failures_by_block
            .get(&block_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let derived = derive_block_summary(Some(repo), rows);
        let is_problem = block.is_some_and(BlockRecord::is_problem) || !rows.is_empty();

        if is_problem {
            let culprit = derived.culprit_commit.as_ref().map(|c| CulpritInfo {
                commit: c.clone(),
                change: derived.culprit_change.clone(),
                dir: derived.culprit_dir.clone(),
                external: derived.culprit_external,
            });
            let (state, since_commit) =
                failure_start(block, rows, derived.culprit_commit.as_deref());
            let last_good_commit = block
                .and_then(|b| b.last_good_commit.clone())
                .or_else(|| rows.iter().find_map(|r| r.last_good_commit.clone()));
            let updated_at = block
                .map(|b| b.updated_at)
                .or_else(|| rows.iter().map(|r| r.updated_at).max())
                .unwrap_or(0);
            let items: Vec<FailureItemInfo> = rows
                .iter()
                .map(|r| FailureItemInfo::from_row(r, &display_name))
                .collect();
            failures.push(FailureInfo {
                block: display_name.clone(),
                state,
                since_commit,
                last_good_commit,
                culprit,
                subsequent_failures: block.map_or(0, |b| b.subsequent_failures),
                timed_out: block.is_some_and(|b| b.timed_out),
                output_tail: block.map(|b| b.output_tail.clone()).unwrap_or_default(),
                updated_at,
                failed_tests: derived.failed_tests.clone(),
                items,
                unverified: unverified.contains(&block_key),
            });
        }

        if let Some(b) = block {
            if let Some(text) = &b.alarm_text {
                let primary_key = derived
                    .culprit_commit
                    .as_deref()
                    .map(|c| failure_key(&b.block_key, c));
                let told_dir = primary_key
                    .as_deref()
                    .and_then(|k| tell_by_key.get(k))
                    .map(|t| t.target_dir.clone());
                let held_entry = primary_key.as_deref().and_then(|k| held_by_key.get(k));
                alarms.push(AlarmInfo {
                    dir: alarm_dir(
                        told_dir,
                        held_entry
                            .and_then(|h| h.dir.clone())
                            .or_else(|| derived.culprit_dir.clone()),
                        held_entry.map(|h| h.reason.as_str()),
                    ),
                    kind: "failing".to_string(),
                    text: text.clone(),
                    since: b.alarm_since.unwrap_or(b.updated_at),
                    block: b.display_name.clone(),
                    subsequent_failures: b.subsequent_failures,
                    culprit_commit: derived.culprit_commit.clone(),
                    gone_tests: Vec::new(),
                    skipped_tests: Vec::new(),
                    added_tests: Vec::new(),
                    files: Vec::new(),
                });
            }
            if let Some(err) = &b.report_error {
                alarms.push(AlarmInfo {
                    dir: None,
                    kind: "report_error".to_string(),
                    text: format!(
                        "块 {} 的测试报告解析失败：{}（当前按退出码判断）",
                        b.display_name, err
                    ),
                    since: b.report_error_since.unwrap_or(b.updated_at),
                    block: b.display_name.clone(),
                    subsequent_failures: 0,
                    culprit_commit: None,
                    gone_tests: Vec::new(),
                    skipped_tests: Vec::new(),
                    added_tests: Vec::new(),
                    files: Vec::new(),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn group_failures(rows: Vec<FailureRow>) -> BTreeMap<String, Vec<FailureRow>> {
    let mut failures_by_block: BTreeMap<String, Vec<FailureRow>> = BTreeMap::new();
    for row in rows {
        failures_by_block
            .entry(row.block_key.clone())
            .or_default()
            .push(row);
    }
    failures_by_block
}

pub(crate) fn ordered_blocks(
    config: &Config,
    blocks: &BTreeMap<String, BlockRecord>,
    failures_by_block: &BTreeMap<String, Vec<FailureRow>>,
) -> Vec<(String, String)> {
    // Union of configured block keys present in `block_state` or `failures`.
    let mut all_keys: BTreeSet<String> = BTreeSet::new();
    for k in blocks.keys() {
        if config.has_any_unit_key(k) {
            all_keys.insert(k.clone());
        }
    }
    for k in failures_by_block.keys() {
        if config.has_any_unit_key(k) {
            all_keys.insert(k.clone());
        }
    }

    let mut ordered_keys: Vec<(String, String)> = all_keys
        .into_iter()
        .map(|k| {
            let name = blocks
                .get(&k)
                .map(|b| b.display_name.clone())
                .unwrap_or_else(|| display_name_for(&k));
            (name, k)
        })
        .collect();
    ordered_keys.sort();
    ordered_keys
}

pub(crate) fn failure_start(
    block: Option<&BlockRecord>,
    rows: &[FailureRow],
    culprit: Option<&str>,
) -> (String, Option<String>) {
    let state = match block {
        Some(b) if b.is_problem() => b.state.clone(),
        _ if !rows.is_empty() && rows.iter().all(|r| r.state == "flaky") => "flaky".to_string(),
        _ => "failing".to_string(),
    };
    let since_commit = block
        .and_then(|b| b.first_failed_commit.clone())
        .or_else(|| culprit.map(str::to_owned))
        .or_else(|| rows.first().map(|r| r.since_commit.clone()));
    (state, since_commit)
}

pub(crate) fn display_name_for(block_key: &str) -> String {
    block_key
        .strip_prefix("block:")
        .unwrap_or(if block_key == "@all" {
            "all"
        } else {
            block_key
        })
        .to_string()
}

/// A remote path can coincide with a local directory. Only a resolved local
/// destination or an unsuccessful local delivery gives an alarm a local owner.
fn alarm_dir(target: Option<String>, held: Option<String>, reason: Option<&str>) -> Option<String> {
    target
        .or_else(|| {
            held.filter(|_| matches!(reason, Some("tell_failed" | "no_agent" | "no_paths")))
        })
        .filter(|dir| std::path::Path::new(dir).is_dir())
}

fn collect_gone_items(
    db: &StateDb,
    config: &Config,
    progress: &Progress,
    alarms: &mut Vec<AlarmInfo>,
) -> Result<()> {
    let gone_cutoff = crate::now() - i64::from(config.gone_days) * 86400;
    for g in db.list_gone_alarms(gone_cutoff)? {
        if !config.has_unit_key(&g.block_key) {
            continue;
        }
        let key = crate::notify::gone_key(&g.display_name);
        let sent = progress.notifications.iter().find(|n| n.tell_key == key);
        let held = progress.held.iter().find(|h| h.tell_key == key);
        alarms.push(AlarmInfo {
            dir: alarm_dir(
                sent.map(|n| n.target_dir.clone()),
                held.and_then(|h| h.dir.clone()),
                held.map(|h| h.reason.as_str()),
            ),
            kind: "tests_gone".to_string(),
            text: g.text,
            since: g.created_at,
            block: g.display_name,
            subsequent_failures: 0,
            culprit_commit: Some(g.commit_sha),
            gone_tests: g.gone_tests,
            skipped_tests: g.skipped_tests,
            added_tests: g.added_tests,
            files: Vec::new(),
        });
    }
    Ok(())
}

/// One `uncovered` alarm per configured block with files it depends on
/// that its configuration does not cover (Step 1 only; suppressed when `autoBlocks` is on).
fn uncovered_alarms(db: &StateDb, config: &Config) -> Result<Vec<AlarmInfo>> {
    if config.auto_blocks {
        return Ok(Vec::new());
    }
    let mut alarms = Vec::new();
    for block in config.blocks.values() {
        let files = coverage::alarm_files(db, config, block)?;
        let Some(since) = files.iter().map(|u| u.since).min() else {
            continue;
        };
        alarms.push(AlarmInfo {
            dir: None,
            kind: "uncovered".to_string(),
            text: coverage::alarm_text(&block.name, &files),
            since,
            block: block.name.clone(),
            subsequent_failures: 0,
            culprit_commit: None,
            gone_tests: Vec::new(),
            skipped_tests: Vec::new(),
            added_tests: Vec::new(),
            files: files
                .into_iter()
                .map(|u| UncoveredFile {
                    path: u.path,
                    source: u.source,
                    since: u.since,
                })
                .collect(),
        });
    }
    Ok(alarms)
}
