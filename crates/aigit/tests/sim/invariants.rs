//! Independent invariant checks for aigit centers.
//!
//! Each check is written as a standalone function so future multi-machine sync
//! simulations can reuse the same checks against both local and upstream centers.
use crate::common::{Lab, MAIN};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// A version that was confirmed recorded in the center.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedVersion {
    pub change: String,
    pub commit: String,
    pub tree: String,
}

/// An event handed out to a reader via `aigit events`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedEvent {
    pub seq: i64,
    pub kind: String,
    pub change: Option<String>,
    pub data: Value,
}

/// Snapshot of a surviving workdir's observable state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkdirSnap {
    pub name: String,
    pub head: String,
    pub git_status: String,
    pub change_id: String,
    pub change_state: String,
    pub versions: Value,
    pub landed: Value,
    pub conflicts: Value,
}

/// Complete observable state captured after a recovery pass to check idempotency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverySnapshot {
    pub main: String,
    pub branch_main: Option<String>,
    pub landings: Vec<(String, String, String)>,
    pub reverted: Vec<(String, String)>,
    pub changes: Vec<(String, String, Option<String>)>,
    pub versions: Vec<(String, String, i64, String, String)>,
    pub queue: Vec<(
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
    )>,
    pub events: Vec<(i64, String, Option<String>, String)>,
    pub workdirs: Vec<WorkdirSnap>,
}

fn open_db(lab: &Lab) -> Connection {
    Connection::open(lab.data().join("state.db")).expect("open state.db")
}

fn trailers(message: &str, key: &str) -> Vec<String> {
    let trimmed = message.trim_end();
    if trimmed.is_empty() {
        return vec![];
    }
    let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
    let prefix = format!("{key}:");
    last_para
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix).map(|v| v.trim().to_string()))
        .collect()
}

/// Parse main's first-parent history using the same trailer rules as `Store::record`.
fn parse_main_history(
    lab: &Lab,
) -> (
    BTreeMap<String, (String, String)>,
    BTreeMap<String, String>,
    BTreeSet<String>,
) {
    let raw = lab.git(
        &lab.repo(),
        &[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H%x1f%B%x1e",
            MAIN,
        ],
    );
    let mut landings: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut reverted: BTreeMap<String, String> = BTreeMap::new();
    let mut all_commits: BTreeSet<String> = BTreeSet::new();

    for rec in raw.split('\u{1e}') {
        let rec = rec.trim_start_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let Some((sha, msg)) = rec.split_once('\u{1f}') else {
            continue;
        };
        let sha = sha.trim().to_string();
        if sha.is_empty() {
            continue;
        }
        all_commits.insert(sha.clone());

        let rollback = !trailers(msg, "Aigit-Rollback").is_empty();
        let reverts = trailers(msg, "Aigit-Revert");
        if rollback || !reverts.is_empty() {
            for target in reverts {
                if landings.contains_key(&target) && !reverted.contains_key(&target) {
                    reverted.insert(target, sha.clone());
                }
            }
            continue;
        }
        let change = trailers(msg, "Aigit-Change").pop();
        let version = trailers(msg, "Aigit-Version").pop();
        if let (Some(change), Some(version)) = (change, version) {
            landings.insert(sha, (change, version));
        }
    }
    (landings, reverted, all_commits)
}

/// Invariant 1: 主干只沿第一父提交线往前走。
pub fn check_main_first_parent_monotonic(
    lab: &Lab,
    main_history: &[String],
) -> Result<(), String> {
    if main_history.is_empty() {
        return Err("main_history is empty".to_string());
    }
    let current_main = lab.main();
    if main_history.last() != Some(&current_main) {
        return Err(format!(
            "current main {current_main} does not match last recorded {:?}",
            main_history.last()
        ));
    }
    for pair in main_history.windows(2) {
        let (prev, next) = (&pair[0], &pair[1]);
        if prev == next {
            continue;
        }
        let range = format!("{prev}..{next}");
        let (code, list) = lab.git_code(&lab.repo(), &["rev-list", "--first-parent", &range]);
        if code != 0 || list.trim().is_empty() {
            return Err(format!(
                "main did not advance along first-parent line from {prev} to {next}: code={code} out={list:?}"
            ));
        }
        let oldest = list.lines().last().unwrap_or("");
        let parents = lab.git(&lab.repo(), &["log", "-1", "--format=%P", oldest]);
        let first_parent = parents.split_whitespace().next().unwrap_or("");
        if first_parent != prev {
            return Err(format!(
                "main transition {prev} -> {next} is not first-parent monotonic (oldest={oldest}, first_parent={first_parent})"
            ));
        }
    }
    Ok(())
}

/// Invariant 2: 落地记录和主干对得上。
pub fn check_landings_match_main(lab: &Lab) -> Result<(), String> {
    let (expected_landings, expected_reverted, main_commits) = parse_main_history(lab);
    let current_main = lab.main();
    let db = open_db(lab);

    let last_main: Option<String> = db
        .query_row(
            "SELECT value FROM meta WHERE key='last_main'",
            [],
            |r| r.get(0),
        )
        .ok();
    if last_main.as_deref() != Some(current_main.as_str()) {
        return Err(format!(
            "meta.last_main ({last_main:?}) != refs/aigit/main ({current_main})"
        ));
    }

    let mut stmt = db
        .prepare("SELECT main_commit, change_id, version FROM landings")
        .map_err(|e| e.to_string())?;
    let db_landings: BTreeMap<String, (String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;
    if db_landings != expected_landings {
        return Err(format!(
            "SQLite landings mismatch main first-parent history:\n  db={db_landings:?}\n  main={expected_landings:?}"
        ));
    }

    let mut stmt = db
        .prepare("SELECT landing, main_commit FROM reverted")
        .map_err(|e| e.to_string())?;
    let db_reverted: BTreeMap<String, String> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;
    if db_reverted != expected_reverted {
        return Err(format!(
            "SQLite reverted mismatch main first-parent history:\n  db={db_reverted:?}\n  main={expected_reverted:?}"
        ));
    }

    // Verify `show` reports exact landed & reverted sets per change.
    let mut by_change: BTreeMap<String, BTreeMap<String, (String, Option<String>)>> =
        BTreeMap::new();
    for (mc, (ch, ver)) in &expected_landings {
        by_change.entry(ch.clone()).or_default().insert(
            mc.clone(),
            (ver.clone(), expected_reverted.get(mc).cloned()),
        );
    }
    let all_changes = lab.quiet(&lab.repo(), &["ls", "--all"])["changes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for ch in &all_changes {
        let cid = ch["id"].as_str().unwrap_or("");
        let shown = lab.quiet(&lab.repo(), &["show", cid]);
        let mut reported: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for item in shown["landed"].as_array().into_iter().flatten() {
            let mc = item["main"].as_str().unwrap_or("").to_string();
            let ver = item["version"].as_str().unwrap_or("").to_string();
            let rev = item["reverted"].as_str().map(str::to_string);
            reported.insert(mc, (ver, rev));
        }
        let expected = by_change.remove(cid).unwrap_or_default();
        if reported != expected {
            return Err(format!(
                "show {cid} landed mismatch:\n  reported={reported:?}\n  expected={expected:?}"
            ));
        }
    }
    if !by_change.is_empty() {
        return Err(format!(
            "landings on main belong to changes missing from `ls --all`: {by_change:?}"
        ));
    }

    // Verify queue entries agree with main history.
    let landed_pairs: BTreeSet<(String, String)> = expected_landings.values().cloned().collect();
    let entries = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for e in &entries {
        let id = e["entry"].as_i64().unwrap_or(0);
        let state = e["state"].as_str().unwrap_or("");
        let ch = e["change"].as_str().unwrap_or("").to_string();
        let ver = e["version"].as_str().unwrap_or("").to_string();
        let rev_target = e["reverts"].as_str();
        let rollback_to = e["to"].as_str();
        if state == "landed" {
            if let Some(target) = rev_target {
                if !expected_reverted.contains_key(target) {
                    return Err(format!(
                        "revert queue entry {id} is landed, but target {target} is not reverted on main"
                    ));
                }
            } else if rollback_to.is_none() && !landed_pairs.contains(&(ch.clone(), ver.clone())) {
                return Err(format!(
                    "queue entry {id} ({ch}, {ver}) is landed, but not present on main"
                ));
            }
        }
        if state == "canceled"
            && let Some(cand) = e["candidate"].as_str()
            && main_commits.contains(cand)
        {
            return Err(format!(
                "canceled queue entry {id}'s candidate {cand} landed on main"
            ));
        }
    }
    Ok(())
}

/// Invariant 3: 记过的版本不丢。
pub fn check_recorded_versions_not_lost(
    lab: &Lab,
    recorded: &[RecordedVersion],
    power_lost_commits: &BTreeSet<String>,
) -> Result<(), String> {
    let db = open_db(lab);
    let mut stmt = db
        .prepare("SELECT commit_sha, change_id, tree FROM versions")
        .map_err(|e| e.to_string())?;
    let db_versions: BTreeMap<String, (String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;

    let mut show_cache: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for rv in recorded {
        if power_lost_commits.contains(&rv.commit) {
            continue;
        }
        match db_versions.get(&rv.commit) {
            Some((ch, tree)) if ch == &rv.change && tree == &rv.tree => {}
            other => {
                return Err(format!(
                    "recorded version {:?} missing or altered in SQLite versions: found={other:?}",
                    rv
                ));
            }
        }
        let shown_set = show_cache.entry(rv.change.clone()).or_insert_with(|| {
            let shown = lab.quiet(&lab.repo(), &["show", &rv.change]);
            shown["all_versions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v["commit"].as_str().map(str::to_string))
                .collect()
        });
        if !shown_set.contains(&rv.commit) {
            return Err(format!(
                "recorded version {} of change {} missing from `show` all_versions",
                rv.commit, rv.change
            ));
        }
        let vref = format!("refs/aigit/v/{}/{}", rv.change, rv.commit);
        let (code, resolved) = lab.git_code(&lab.repo(), &["rev-parse", "--verify", &vref]);
        if code != 0 || resolved != rv.commit {
            return Err(format!(
                "version ref {vref} missing or mismatched: code={code}, resolved={resolved:?}"
            ));
        }
        let (tcode, tree) = lab.git_code(
            &lab.repo(),
            &["rev-parse", &format!("{}^{{tree}}", rv.commit)],
        );
        if tcode != 0 || tree != rv.tree {
            return Err(format!(
                "version commit {} tree mismatch: expected {}, got code={tcode} {tree:?}",
                rv.commit, rv.tree
            ));
        }
    }
    Ok(())
}

/// Invariant 4: 事件序号只增、不重复。
pub fn check_event_seqs_monotonic_unique(
    lab: &Lab,
    previously_seen: &[ObservedEvent],
) -> Result<(), String> {
    let events = lab.quiet(&lab.repo(), &["events", "--limit", "100000"])["events"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    let mut by_seq: BTreeMap<i64, (String, Option<String>, Value)> = BTreeMap::new();
    let mut prev_seq = 0i64;
    for e in &events {
        let Some(seq) = e["seq"].as_i64() else {
            return Err(format!("event missing integer seq: {e}"));
        };
        if seq <= prev_seq {
            return Err(format!(
                "event seq not strictly increasing: {seq} after {prev_seq} in {e}"
            ));
        }
        prev_seq = seq;
        let kind = e["kind"].as_str().unwrap_or("").to_string();
        let change = e["change"].as_str().map(str::to_string);
        let data = e["data"].clone();
        if by_seq.insert(seq, (kind, change, data)).is_some() {
            return Err(format!("duplicate event seq {seq}"));
        }
    }

    // Verify SQLite events table matches strictly increasing seqs too.
    let db = open_db(lab);
    let mut stmt = db
        .prepare("SELECT seq FROM events ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let db_seqs: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;
    let cli_seqs: Vec<i64> = by_seq.keys().copied().collect();
    if db_seqs != cli_seqs {
        return Err(format!(
            "SQLite events seq order {db_seqs:?} differs from CLI events {cli_seqs:?}"
        ));
    }

    // Every event previously handed out must still exist unchanged (never lost or reused).
    for obs in previously_seen {
        match by_seq.get(&obs.seq) {
            Some((kind, change, data))
                if kind == &obs.kind && change == &obs.change && data == &obs.data => {}
            other => {
                return Err(format!(
                    "previously handed-out event seq={} ({:?}) changed or disappeared: now={other:?}",
                    obs.seq, obs,
                ));
            }
        }
    }

    if let Some(max_seen) = previously_seen.iter().map(|e| e.seq).max() {
        let durable: i64 = db
            .query_row(
                "SELECT value FROM meta WHERE key='events_durable'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if durable < max_seen {
            return Err(format!(
                "events_durable ({durable}) < max handed-out event seq ({max_seen})"
            ));
        }
    }
    Ok(())
}

/// Capture full observable state of the center and surviving workdirs.
pub fn capture_recovery_snapshot(
    lab: &Lab,
    active_workdirs: &[(String, PathBuf)],
    follow: bool,
) -> RecoverySnapshot {
    let main = lab.main();
    let branch_main = follow.then(|| lab.branch_main());
    let db = open_db(lab);

    let landings = db
        .prepare("SELECT main_commit, change_id, version FROM landings ORDER BY main_commit")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let reverted = db
        .prepare("SELECT landing, main_commit FROM reverted ORDER BY landing")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let changes = db
        .prepare("SELECT id, state, close_reason FROM changes ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let versions = db
        .prepare("SELECT commit_sha, change_id, seq, tree, base FROM versions ORDER BY change_id, seq")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let queue = db
        .prepare("SELECT id, change_id, version, state, reason, candidate, main_at, attempts FROM queue ORDER BY id")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let events = db
        .prepare("SELECT seq, kind, change_id, data FROM events ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    let mut workdirs = Vec::with_capacity(active_workdirs.len());
    for (name, path) in active_workdirs {
        let head = lab.git(path, &["rev-parse", "HEAD"]);
        let git_status = lab.status(path);
        let st = lab.quiet(path, &["status"]);
        let change_id = st["status"]["change"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let change_state = st["status"]["change"]["state"]
            .as_str()
            .unwrap_or("")
            .to_string();
        workdirs.push(WorkdirSnap {
            name: name.clone(),
            head,
            git_status,
            change_id,
            change_state,
            versions: st["status"]["versions"].clone(),
            landed: st["status"]["landed"].clone(),
            conflicts: st["status"]["conflicts"].clone(),
        });
    }

    RecoverySnapshot {
        main,
        branch_main,
        landings,
        reverted,
        changes,
        versions,
        queue,
        events,
        workdirs,
    }
}

/// Invariant 5: 恢复跑两遍和跑一遍结果一样。
pub fn check_recovery_idempotent(
    first: &RecoverySnapshot,
    second: &RecoverySnapshot,
) -> Result<(), String> {
    if first == second {
        return Ok(());
    }
    let mut diffs = Vec::new();
    if first.main != second.main {
        diffs.push(format!("main: {:?} -> {:?}", first.main, second.main));
    }
    if first.branch_main != second.branch_main {
        diffs.push(format!(
            "branch_main: {:?} -> {:?}",
            first.branch_main, second.branch_main
        ));
    }
    if first.landings != second.landings {
        diffs.push(format!(
            "landings: {:?} -> {:?}",
            first.landings, second.landings
        ));
    }
    if first.reverted != second.reverted {
        diffs.push(format!(
            "reverted: {:?} -> {:?}",
            first.reverted, second.reverted
        ));
    }
    if first.changes != second.changes {
        diffs.push(format!(
            "changes: {:?} -> {:?}",
            first.changes, second.changes
        ));
    }
    if first.versions != second.versions {
        diffs.push(format!(
            "versions: {:?} -> {:?}",
            first.versions, second.versions
        ));
    }
    if first.queue != second.queue {
        diffs.push(format!("queue: {:?} -> {:?}", first.queue, second.queue));
    }
    if first.events != second.events {
        diffs.push(format!(
            "events: len {} -> {} (extra: {:?})",
            first.events.len(),
            second.events.len(),
            second.events.get(first.events.len()..)
        ));
    }
    if first.workdirs != second.workdirs {
        diffs.push(format!(
            "workdirs:\n  first={:?}\n  second={:?}",
            first.workdirs, second.workdirs
        ));
    }
    Err(format!(
        "second recovery pass changed state:\n{}",
        diffs.join("\n")
    ))
}

/// Invariant 6: hook 最终会回答时，排队的请求最终都离开队列。
pub fn check_queue_drains_when_hook_resolves(lab: &Lab) -> Result<(), String> {
    let active = lab.quiet(&lab.repo(), &["queue", "ls"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !active.is_empty() {
        return Err(format!("queue still has active entries: {active:?}"));
    }
    let all = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for e in &all {
        let state = e["state"].as_str().unwrap_or("");
        if !matches!(state, "landed" | "rejected" | "canceled" | "noop") {
            return Err(format!("queue entry did not reach terminal state: {e}"));
        }
    }
    let db = open_db(lab);
    let stuck: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM queue WHERE state IN ('queued', 'asking', 'landing', 'waiting')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if stuck != 0 {
        return Err(format!("SQLite queue still has {stuck} non-terminal rows"));
    }
    Ok(())
}
