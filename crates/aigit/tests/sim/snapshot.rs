//! Recovery snapshot capture and idempotency comparison (Invariant 5).
use crate::common::Lab;
use crate::storage;
use serde_json::Value;
use std::path::PathBuf;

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

/// A queue entry snapshot for idempotency comparison.
pub type QueueRow = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

/// Complete observable state captured after a recovery pass to check idempotency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverySnapshot {
    pub main: String,
    pub branch_main: Option<String>,
    pub landings: Vec<(String, String, String)>,
    pub reverted: Vec<(String, String)>,
    pub changes: Vec<(String, String, Option<String>)>,
    pub versions: Vec<(String, String, i64, String, String)>,
    pub queue: Vec<QueueRow>,
    pub events: Vec<(i64, String, Option<String>, String)>,
    pub workdirs: Vec<WorkdirSnap>,
}

/// Capture full observable state of the center and surviving workdirs.
pub fn capture_recovery_snapshot(
    lab: &Lab,
    active_workdirs: &[(String, PathBuf)],
    follow: bool,
) -> RecoverySnapshot {
    let main = lab.main();
    let branch_main = follow.then(|| lab.branch_main());
    let version_rows = storage::versions(lab);
    let known_versions: std::collections::BTreeSet<(String, String)> = version_rows
        .iter()
        .map(|row| (row.change.clone(), row.commit.clone()))
        .collect();
    let mut landings: Vec<_> = storage::landings(lab)
        .into_iter()
        .filter(|row| known_versions.contains(&(row.change.clone(), row.version.clone())))
        .map(|row| (row.main_commit, row.change, row.version))
        .collect();
    landings.sort_by(|a, b| a.0.cmp(&b.0));
    let mut reverted: Vec<_> = storage::landings(lab)
        .into_iter()
        .filter(|row| {
            known_versions.contains(&(row.change.clone(), row.version.clone()))
                && row.reverted_by.is_some()
        })
        .filter_map(|row| row.reverted_by.map(|rev| (row.main_commit, rev)))
        .collect();
    reverted.sort_by(|a, b| a.0.cmp(&b.0));
    let changes = storage::changes(lab)
        .into_iter()
        .map(|row| (row.id, row.state, row.close_reason))
        .collect();
    let versions = version_rows
        .into_iter()
        .map(|row| (row.commit, row.change, row.seq, row.tree, row.base))
        .collect();
    let queue = storage::queue(lab)
        .into_iter()
        .map(|row| {
            (
                row.id,
                row.change,
                row.version,
                row.state,
                row.reason,
                row.candidate,
                row.main,
                row.attempts,
            )
        })
        .collect();
    let events = storage::events(lab)
        .into_iter()
        .map(|row| (row.seq, row.kind, row.change, row.data))
        .collect();

    let workdirs = active_workdirs
        .iter()
        .map(|(name, path)| capture_workdir(lab, name, path))
        .collect();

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

fn capture_workdir(lab: &Lab, name: &str, path: &std::path::Path) -> WorkdirSnap {
    let head = lab.git(path, &["rev-parse", "HEAD"]);
    let git_status = lab.status(path);
    let st = lab.quiet(path, &["status"]);
    WorkdirSnap {
        name: name.to_string(),
        head,
        git_status,
        change_id: st["status"]["change"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        change_state: st["status"]["change"]["state"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        versions: st["status"]["versions"].clone(),
        landed: st["status"]["landed"].clone(),
        conflicts: st["status"]["conflicts"].clone(),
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
