//! Mirror metadata (`branch_seen`, `branch_note`) in CLI's state DB and
//! read-only mirror status reporting.
//!
//! Missing-value semantics (if `cli/state.db` is lost or incomplete):
//! - `branch_seen:<branch>`: treated as never aligned; `intake` re-decides from
//!   ancestry between `refs/heads/<branch>` and `refs/aigit/main`.
//! - `branch_note`: treated as no alarm; re-recorded on the next `align` if the
//!   mismatch still stands.
use crate::center::Center;
use crate::workdir::WorkDir;
use crate::workdir::worktree::{self, CheckedOut};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{now, test_pause};
use serde_json::{Value, json};
use std::path::Path;

/// Where the branch was when it and main were last level. Kept per branch.
const SEEN: &str = "branch_seen";
/// What was found for one pair of positions, until one of the two moves.
pub(super) const NOTE: &str = "branch_note";
/// Normal dirty main checkout escalates to an alarm after one full day.
const BLOCKED_ALARM_SECS: i64 = 86_400;

/// Structured note stored in `cli/state.db` under `branch_note`.
pub(crate) struct Note<'a> {
    pub kind: &'a str,
    pub reason: Option<&'a str>,
    pub paths: &'a [String],
    pub why: &'a str,
    pub dir: Option<&'a Path>,
    pub dirty: bool,
    pub failed: bool,
}

impl<'a> Note<'a> {
    pub(crate) fn blocked(
        why: &'a str,
        paths: &'a [String],
        dir: Option<&'a Path>,
        dirty: bool,
        failed: bool,
    ) -> Self {
        Self {
            kind: "blocked",
            reason: None,
            paths,
            why,
            dir,
            dirty,
            failed,
        }
    }
}

pub(crate) fn branch_ref(center: &Center) -> String {
    format!("refs/heads/{}", center.main_branch)
}

pub(crate) fn seen_key(center: &Center) -> String {
    format!("{SEEN}:{}", center.main_branch)
}

pub(crate) fn branch_at(center: &Center) -> Result<Option<String>> {
    center.git.ref_commit(&branch_ref(center))
}

pub(crate) fn follows(center: &Center) -> bool {
    center.git.config_bool("aigit.follow", true)
}

fn note(center: &Center) -> Option<Value> {
    let text = center.cli.get(NOTE).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

fn note_for_branch(center: &Center, branch: &str) -> Option<Value> {
    let name = center.main_branch.as_str();
    note(center).filter(|n| n["name"] == name && n["branch"] == branch)
}

pub(crate) fn note_for(center: &Center, main: &str, branch: &str) -> Option<Value> {
    note_for_branch(center, branch).filter(|n| n["main"] == main)
}

/// Whether raw `branch_note` JSON text matches `(center.main_branch, main, branch)`.
pub(super) fn raw_note_for(
    center: &Center,
    raw_note: Option<&str>,
    main: &str,
    branch: &str,
) -> bool {
    raw_note
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .is_some_and(|n| {
            n["name"] == center.main_branch.as_str() && n["branch"] == branch && n["main"] == main
        })
}

/// Whether `branch_note` already records the current `main_branch` at `branch`
/// (used to avoid repeating the one-shot rewrite stderr notice across main moves).
pub(crate) fn note_matches_branch(center: &Center, branch: &str) -> bool {
    note_for_branch(center, branch).is_some()
}

/// Read both `branch_seen:<branch>` and `branch_note` in a single CLI DB query.
pub(super) fn seen_and_note(center: &Center) -> Result<(Option<String>, Option<String>)> {
    let key = seen_key(center);
    let mut map = center.cli.get_many(&[&key, NOTE])?;
    Ok((map.remove(&key), map.remove(NOTE)))
}

/// Note applicable to read-only status display: exact `(name, main, branch)`
/// match, or while `branch` is still behind `main` and `aigit.follow` is on,
/// an existing `blocked` note recorded at an ancestor of `main` (so `status`
/// and `land` do not flicker to silent `behind` before the runner's async
/// `after_batch` `mirror::align` refreshes `branch_note.main`).
fn note_for_display(center: &Center, main: &str, branch: &str, behind: bool) -> Option<Value> {
    let n = note_for_branch(center, branch)?;
    if n["main"] == main {
        return Some(n);
    }
    if behind
        && follows(center)
        && n["kind"] == "blocked"
        && let Some(prev_main) = n["main"].as_str()
        && center.git.is_ancestor(prev_main, main).unwrap_or(false)
    {
        return Some(n);
    }
    None
}

pub(crate) fn set_note(center: &Center, (main, branch): (&str, &str), n: Note<'_>) -> Result<()> {
    let name = center.main_branch.as_str();
    let prev = note(center);
    let same = prev.as_ref().filter(|p| {
        p["name"] == name
            && p["kind"] == n.kind
            && p["branch"] == branch
            && p.get("reason").and_then(Value::as_str) == n.reason
    });
    let since = same.and_then(|p| p["since"].as_i64()).unwrap_or_else(now);
    let dir_str = n.dir.map(|d| d.to_string_lossy().into_owned());
    let mut value = json!({
        "name": name, "main": main, "branch": branch, "kind": n.kind,
        "paths": n.paths, "why": n.why, "since": since,
        "dirty": n.dirty, "failed": n.failed,
    });
    if let Some(reason) = n.reason {
        value["reason"] = json!(reason);
    }
    if let Some(d) = &dir_str {
        value["dir"] = json!(d);
    }
    center.cli.set(NOTE, &value.to_string())
}

pub(crate) fn forget_note(center: &Center) -> Result<()> {
    if center.cli.get(NOTE)?.is_some_and(|v| !v.is_empty()) {
        center.cli.delete(NOTE)?;
    }
    Ok(())
}

/// Record `branch_seen:<main>` with an ordinary SQLite CAS write in `cli/state.db`.
/// Returns `true` when this call updated `branch_seen` from `was` to `at`.
pub(crate) fn remember(center: &Center, was: Option<&str>, at: &str) -> Result<bool> {
    if was == Some(at) {
        return Ok(false);
    }
    test_pause("seen");
    let key = seen_key(center);
    center.cli.cas(&key, was, at)
}

pub(crate) fn finish_seen(center: &Center, seen: Option<&str>, to: &str, sync_seen: bool) {
    if !sync_seen {
        return;
    }
    if let Err(e) = remember(center, seen, to).and_then(|_| forget_note(center)) {
        complain!(
            "aigit: 分支 {} 已前进，但没能更新对齐记录：{}",
            center.main_branch,
            e.message
        );
    }
}

/// How `aigit.main` and `refs/aigit/main` stand, for reports. Changes nothing.
///
/// `state`: `level`, `behind`, `blocked`, `apart`, `conflict`, `unrelated`, `none`, `bad_ref`.
/// `alarm`: `true` only when genuinely stuck (conflict/unrelated/bad_ref/apart, a failed
/// sync or catch-up, or blocked for at least 24 hours). Normal uncommitted edits in the
/// main checkout have `state: "blocked"`, `dirty: true`, `alarm: false`.
/// Reuses an already-known `refs/aigit/main` commit when provided so
/// `status`/`sync`/`publish` stay on a single main snapshot.
pub fn state_at(center: &Center, known_main: Option<&str>) -> Result<Value> {
    let mut said = json!({
        "branch": center.main_branch,
        "follow": follows(center),
        "state": "none",
        "alarm": false,
    });
    let branch = match branch_at(center) {
        Ok(Some(branch)) => branch,
        Ok(None) => return Ok(said),
        Err(e) if e.code == "bad_ref" => {
            said["state"] = json!("bad_ref");
            said["why"] = json!(e.message);
            said["alarm"] = json!(true);
            return Ok(said);
        }
        Err(e) => return Err(e),
    };
    let main = match known_main {
        Some(m) => m.to_string(),
        None => center.git.ref_commit(MAIN)?.unwrap_or_default(),
    };
    said["at"] = json!(branch);
    said["state"] = json!("level");
    if main == branch {
        return Ok(said);
    }
    let behind = center.git.is_ancestor(&branch, &main)?;
    said["state"] = json!(if behind { "behind" } else { "apart" });
    if behind {
        let count = center
            .git
            .log_first_parent(Some(&branch), &main)
            .map(|h| h.len())
            .unwrap_or(0);
        said["behind_count"] = json!(count);
    }
    if let Some(note) = note_for_display(center, &main, &branch, behind) {
        apply_note_to_state(center, &main, &mut said, &note);
    }
    Ok(said)
}

fn apply_note_to_state(center: &Center, main: &str, said: &mut Value, note: &Value) {
    let kind = note["kind"].as_str().unwrap_or("");
    if !kind.is_empty() {
        said["state"] = json!(kind);
    }
    if let Some(reason) = note["reason"].as_str() {
        said["reason"] = json!(reason);
    }
    said["paths"] = note["paths"].clone();
    said["why"] = note["why"].clone();
    if let Some(dir) = note["dir"].as_str() {
        said["dir"] = json!(dir);
    }
    let since = note["since"].as_i64();
    if let Some(ts) = since {
        said["since"] = json!(ts);
    }
    let dirty = note["dirty"].as_bool().unwrap_or(false);
    let mut failed = note["failed"].as_bool().unwrap_or(!dirty);
    if !failed
        && let Ok(CheckedOut::Live(wt)) = worktree::checked_out(center, &branch_ref(center))
        && WorkDir::glance_gitdir(&wt.gitdir).is_some_and(|st| st.catch_up_error.matches_main(main))
    {
        failed = true;
    }
    said["dirty"] = json!(dirty);
    said["failed"] = json!(failed);
    let overdue = since.is_some_and(|ts| now().saturating_sub(ts) >= BLOCKED_ALARM_SECS);
    let is_alarm = match kind {
        "conflict" | "unrelated" | "bad_ref" | "apart" => true,
        "blocked" => failed || !dirty || overdue,
        _ => false,
    };
    said["alarm"] = json!(is_alarm);
}
