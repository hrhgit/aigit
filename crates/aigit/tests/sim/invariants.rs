//! Independent invariant checks for aigit centers.
//!
//! Each check is written as a standalone function so future multi-machine sync
//! simulations can reuse the same checks against both local and upstream centers.
use crate::common::{Lab, MAIN};
pub use crate::snapshot::{capture_recovery_snapshot, check_recovery_idempotent};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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

type LandingMap = BTreeMap<String, (String, String)>;
type RevertedMap = BTreeMap<String, String>;

/// Parse main's reachable history along first-parent steps using the same rules as `Store::record`.
fn parse_main_history(lab: &Lab) -> (LandingMap, RevertedMap, BTreeSet<String>) {
    let fp_raw = lab.git(
        &lab.repo(),
        &["rev-list", "--first-parent", "--reverse", MAIN],
    );
    let fp_ids: Vec<&str> = fp_raw.lines().filter(|l| !l.is_empty()).collect();
    let mut landings: LandingMap = BTreeMap::new();
    let mut reverted: RevertedMap = BTreeMap::new();
    let mut all_commits: BTreeSet<String> = BTreeSet::new();
    let mut trunk_map: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut live_by_ver: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut prev: Option<&str> = None;

    for tip in fp_ids {
        let range = match prev {
            Some(p) => format!("{p}..{tip}"),
            None => tip.to_string(),
        };
        let raw = lab.git(
            &lab.repo(),
            &[
                "log",
                "--topo-order",
                "--reverse",
                "--format=%H%x1f%B%x1e",
                &range,
            ],
        );
        let mut batch_ids: BTreeSet<String> = BTreeSet::new();
        let mut parsed: Vec<(String, String)> = Vec::new();
        for rec in raw.split('\u{1e}') {
            let rec = rec.trim_start_matches('\n');
            let Some((sha, msg)) = rec.split_once('\u{1f}') else {
                continue;
            };
            let sha = sha.trim().to_string();
            if sha.is_empty() {
                continue;
            }
            all_commits.insert(sha.clone());
            batch_ids.insert(sha.clone());
            parsed.push((sha, msg.to_string()));
        }
        for (sha, msg) in &parsed {
            let rollback = !trailers(msg, "Aigit-Rollback").is_empty();
            let reverts = trailers(msg, "Aigit-Revert");
            if rollback || !reverts.is_empty() {
                continue;
            }
            let change = trailers(msg, "Aigit-Change").pop();
            let version = trailers(msg, "Aigit-Version").pop();
            if let (Some(change), Some(version)) = (change, version) {
                trunk_map.insert(sha.clone(), (change.clone(), version.clone()));
                let key = (change, version);
                live_by_ver.entry(key.clone()).or_insert_with(|| {
                    landings.insert(sha.clone(), key);
                    sha.clone()
                });
            }
        }
        for (sha, msg) in &parsed {
            let rollback = !trailers(msg, "Aigit-Rollback").is_empty();
            let reverts = trailers(msg, "Aigit-Revert");
            if !rollback && reverts.is_empty() {
                continue;
            }
            for target in reverts {
                if batch_ids.contains(&target) {
                    if let Some(key) = trunk_map.get(&target)
                        && live_by_ver.get(key).is_some_and(|l| l == &target)
                    {
                        landings.remove(&target);
                        live_by_ver.remove(key);
                    }
                    continue;
                }
                if let Some(key) = trunk_map.get(&target).cloned()
                    && let Some(live_l) = live_by_ver.remove(&key)
                {
                    reverted.entry(live_l).or_insert_with(|| sha.clone());
                }
            }
        }
        prev = Some(tip);
    }
    (landings, reverted, all_commits)
}

/// Invariant 1: 主干只往前走到后代（不要求留在旧的第一父提交线上）。
pub fn check_main_descendant_monotonic(lab: &Lab, main_history: &[String]) -> Result<(), String> {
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
        let (code, out) = lab.git_code(&lab.repo(), &["merge-base", "--is-ancestor", prev, next]);
        if code != 0 {
            return Err(format!(
                "main transition {prev} -> {next} is not descendant monotonic: code={code} out={out:?}"
            ));
        }
    }
    Ok(())
}

fn check_db_landings(
    lab: &Lab,
    expected_landings: &LandingMap,
    expected_reverted: &RevertedMap,
) -> Result<(), String> {
    let current_main = lab.main();
    let db = open_db(lab);
    let last_main: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
            r.get(0)
        })
        .ok();
    if last_main.as_deref() != Some(current_main.as_str()) {
        return Err(format!(
            "meta.last_main ({last_main:?}) != refs/aigit/main ({current_main})"
        ));
    }
    let mut stmt = db
        .prepare("SELECT main_commit, change_id, version FROM landings")
        .map_err(|e| e.to_string())?;
    let db_landings: LandingMap = stmt
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;
    if &db_landings != expected_landings {
        return Err(format!(
            "SQLite landings mismatch main first-parent history:\n  db={db_landings:?}\n  main={expected_landings:?}"
        ));
    }
    let mut stmt = db
        .prepare("SELECT landing, main_commit FROM reverted")
        .map_err(|e| e.to_string())?;
    let db_reverted: RevertedMap = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())?;
    if &db_reverted != expected_reverted {
        return Err(format!(
            "SQLite reverted mismatch main first-parent history:\n  db={db_reverted:?}\n  main={expected_reverted:?}"
        ));
    }
    Ok(())
}

fn check_cli_landings_and_queue(
    lab: &Lab,
    expected_landings: &LandingMap,
    expected_reverted: &RevertedMap,
    main_commits: &BTreeSet<String>,
) -> Result<(), String> {
    let mut by_change: BTreeMap<String, BTreeMap<String, (String, Option<String>)>> =
        BTreeMap::new();
    for (mc, (ch, ver)) in expected_landings {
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
        if state == "landed" {
            if let Some(target) = e["reverts"].as_str() {
                if !expected_reverted.contains_key(target) {
                    return Err(format!(
                        "revert queue entry {id} is landed, but target {target} is not reverted on main"
                    ));
                }
            } else if e["to"].is_null() && !landed_pairs.contains(&(ch.clone(), ver.clone())) {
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

/// Invariant 2: 落地记录和主干对得上。
pub fn check_landings_match_main(lab: &Lab) -> Result<(), String> {
    let (expected_landings, expected_reverted, main_commits) = parse_main_history(lab);
    check_db_landings(lab, &expected_landings, &expected_reverted)?;
    check_cli_landings_and_queue(lab, &expected_landings, &expected_reverted, &main_commits)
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
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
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
                    "recorded version {rv:?} missing or altered in SQLite versions: found={other:?}"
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

    for obs in previously_seen {
        match by_seq.get(&obs.seq) {
            Some((kind, change, data))
                if kind == &obs.kind && change == &obs.change && data == &obs.data => {}
            other => {
                return Err(format!(
                    "previously handed-out event seq={} ({obs:?}) changed or disappeared: now={other:?}",
                    obs.seq,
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
            "SELECT COUNT(*) FROM queue WHERE outcome IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if stuck != 0 {
        return Err(format!("SQLite queue still has {stuck} non-terminal rows"));
    }
    Ok(())
}
