//! Requesting landings and waiting for them to settle.
//!
//! Landing asks the kernel for one exact version (`enqueue` with `version`),
//! deduplicating solely against the kernel's `last_entry` and `last_landed`
//! (no local queue mirrors).

use super::conflict;
use super::outcome;
use super::place::Place;
use super::reverted;
use super::run::MAIN_REF;
use super::snapshot::Snapshot;
use super::state::DirState;
use aigit_plugin_kit::center::Client;
use serde_json::{Value, json};
use std::time::Duration;

pub use super::check_cmd::{is_check, is_check_lazy};

/// What asking to land came to.
#[derive(Debug, PartialEq)]
pub enum Landing {
    /// In conflict with main: not asked; counted.
    Blocked,
    /// Nothing to land, or this version is already queued/landed or rejected on this main.
    Nothing,
    /// Version tree already matches main: nothing to land and prior failures cleared.
    SameAsMain,
    /// A background task is still open in the directory: not asked; the
    /// task's end report (or the turn end) is the next chance.
    Held,
    /// The directory's latest check command failed: timing signals do not
    /// auto-land until the agent commits or a check passes.
    CheckFailed,
    /// A landing from this directory was reverted and the agent has not edited
    /// or committed yet: timing signals do not auto-land unchanged content.
    Reverted,
    /// Asked; the entry's number.
    Asked(i64),
}

/// The most files the first line of a landing not asked for by a commit
/// names: `dir：a、b、c 等 N 个文件`.
const LANDED_FILES: i64 = 3;

/// Ask to land `version` of the directory's change.
/// When `use_files_summary` is true, asks aigit to append the changed-file
/// summary (`files: 3`) to `message`; otherwise `message` is used verbatim
/// (a commit subject written by the agent).
#[allow(clippy::too_many_arguments)]
pub fn land(
    state: &mut DirState,
    place: &Place,
    aigit: &Client,
    snap: &Snapshot,
    version: &str,
    message: &str,
    use_files_summary: bool,
    allow_after_failed_check: bool,
) -> Landing {
    let Some(change) = snap.change.as_deref() else {
        return Landing::Nothing;
    };
    // Single auto-land gate (Req 6, F01–F07): never auto-land while any crossed
    // reverted landing still has unchanged content on disk (even after `git commit`
    // or merge-finalize; only explicit `aigit land` bypasses auto-landing).
    if reverted::has_unchanged(&snap.reverted) {
        if same_as_main(state, place, snap, version) {
            clear_same_as_main(state);
            return Landing::SameAsMain;
        }
        return Landing::Reverted;
    }
    if !allow_after_failed_check && state.landing.has_failed_checks() {
        if already_handled(snap, version) {
            return Landing::Nothing;
        }
        if same_as_main(state, place, snap, version) {
            clear_same_as_main(state);
            return Landing::SameAsMain;
        }
        return Landing::CheckFailed;
    }
    if conflict::blocked(state) {
        return Landing::Blocked;
    }
    let cur_main = snap.main.as_deref().unwrap_or("");
    let same_rejected = snap.last_entry.as_ref().is_some_and(|e| {
        e.kind == "land"
            && e.state == "rejected"
            && e.version == version
            && !cur_main.is_empty()
            && e.rejected_main() == Some(cur_main)
    });
    if already_handled(snap, version) || same_rejected {
        return Landing::Nothing;
    }
    if same_as_main(state, place, snap, version) {
        clear_same_as_main(state);
        return Landing::SameAsMain;
    }
    let mut req =
        json!({"op": "enqueue", "change": change, "version": version, "message": message});
    if use_files_summary {
        req["files"] = json!(LANDED_FILES);
    }
    let Ok(entry) = aigit.request(&req) else {
        return Landing::Nothing;
    };
    let Some(id) = entry["entry"].as_i64() else {
        return Landing::Nothing;
    };
    Landing::Asked(id)
}

fn already_handled(snap: &Snapshot, version: &str) -> bool {
    snap.last_entry.as_ref().is_some_and(|e| {
        let entry_reverted = e.state == "landed"
            && e.candidate
                .as_deref()
                .is_some_and(|c| snap.reverted.iter().any(|r| r.landing == c));
        e.kind == "land"
            && e.version == version
            && !entry_reverted
            && (e.is_active() || matches!(e.state.as_str(), "landed" | "noop"))
    }) || snap
        .last_landed
        .as_ref()
        .is_some_and(|ll| ll.version == version)
}

fn clear_same_as_main(state: &mut DirState) {
    state.landing.clear_batch();
    state.landing.idle_steps = 0;
    state.landing.checked_version = None;
    state.clear_check_failed();
    outcome::clear_landing_failures(state);
    reverted::clear_all(state);
}

/// The version holds exactly what main holds: nothing to land. Reuses
/// `snap.version_tree` and cached `state.repo.main_tree` when `main` has not
/// moved to avoid spawning `git rev-parse` on every landing.
fn same_as_main(state: &mut DirState, place: &Place, snap: &Snapshot, version: &str) -> bool {
    let ours_known = snap
        .version
        .as_deref()
        .filter(|v| *v == version)
        .and(snap.version_tree.as_deref());
    let main_commit = snap.main.as_deref();
    let main_cached = main_commit.and_then(|m| {
        state
            .repo
            .main_tree
            .as_ref()
            .filter(|(cm, _)| cm == m)
            .map(|(_, tree)| tree.as_str())
    });
    if let (Some(ours), Some(main_tree)) = (ours_known, main_cached) {
        return ours == main_tree;
    }
    let main_ref = main_commit.unwrap_or(MAIN_REF);
    let main_expr = format!("{main_ref}^{{tree}}");
    if let Some(ours) = ours_known {
        let Ok(main_tree) = place.git(&["rev-parse", &main_expr]) else {
            return false;
        };
        if let Some(m) = main_commit {
            state.repo.main_tree = Some((m.to_string(), main_tree.clone()));
        }
        return ours == main_tree;
    }
    let ours_expr = format!("{version}^{{tree}}");
    let Ok(out) = place.git(&["rev-parse", &ours_expr, &main_expr]) else {
        return false;
    };
    let trees: Vec<&str> = out.lines().collect();
    if trees.len() != 2 {
        return false;
    }
    if let Some(m) = main_commit {
        state.repo.main_tree = Some((m.to_string(), trees[1].to_string()));
    }
    trees[0] == trees[1]
}

/// Wait up to `limit` for a landing to finish in a single `aigit queue wait`
/// subprocess, returning the latest entry JSON so callers avoid a second
/// `request queue` subprocess (M-22).
pub fn wait(aigit: &Client, entry: i64, limit: Duration) -> Option<Value> {
    let timeout = if limit.is_zero() {
        0
    } else {
        limit.as_secs().max(1)
    };
    match aigit.queue_wait(entry, timeout, true) {
        Ok((_, val)) => {
            if val["error"].as_str() == Some("not_found") {
                return Some(json!({"entry": entry, "kind": "land", "state": "canceled"}));
            }
            val.get("entry")
                .filter(|v| v.is_object())
                .or_else(|| {
                    val.get("data")
                        .and_then(|d| d.get("entry"))
                        .filter(|v| v.is_object())
                })
                .cloned()
        }
        Err(_) => None,
    }
}
