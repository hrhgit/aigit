//! Reverted-landing tracking and boundary todo reconciliation (docs/plan-revert.md §4-§5).
//!
//! When a landing from this directory is reverted on main:
//! - `on-event` records a [`RevertedLanding`] in `state.landing.reverted` and raises
//!   `state.landing.revert_hold`.
//! - At boundaries (`TurnEnd`, clean commit tool call, idle wake, or after `SessionEnd`),
//!   once this directory's baseline has crossed the revert commit (or never contained
//!   the reverted landing), [`reconcile`] hangs a `keep = true` todo keyed by
//!   `reverted:<landing>` on the files that landing modified.
//! - The record and todo withdraw when this directory lands again (newer active landing)
//!   or when every file touched by the reverted landing matches current `main` again.

use super::landing_state::RevertedLanding;
use super::note::{CORE, Note};
use super::outcome::{self, SettleAt};
use super::place::Place;
use super::run::MAIN_REF;
use super::snapshot::LandingView;
use super::state::DirState;
use super::texts;
use aigit_plugin_kit::git as kit_git;
use aigit_plugin_kit::util::normalize_rel_path;
use std::collections::BTreeSet;
use std::io::ErrorKind;

/// Key prefix for reverted-landing todos (`reverted:<landing_commit>`).
pub const REVERTED_PREFIX: &str = "reverted:";

pub fn reverted_key(landing: &str) -> String {
    format!("{REVERTED_PREFIX}{landing}")
}

pub fn is_reverted_key(key: &str) -> bool {
    key.starts_with(REVERTED_PREFIX)
}

/// Precomputed git facts for one [`RevertedLanding`] so [`reconcile_precomputed`]
/// performs zero `git` calls while holding a directory lock.
#[derive(Clone, Debug, Default)]
pub struct RevertedItemPlan {
    pub landing: String,
    pub files_match_main: bool,
    pub crossed: bool,
    pub files: Vec<String>,
    pub title: String,
    pub reason: String,
}

/// Whether every currently tracked reverted landing has already had its todo
/// delivered to the agent (used to gate lowering `revert_hold` on file writes so
/// mid-turn edits before the agent hears about the revert cannot silently re-land).
pub fn all_told(state: &DirState) -> bool {
    state.landing.reverted.iter().all(|rev| {
        state
            .note(CORE, &reverted_key(&rev.landing))
            .is_some_and(Note::finished)
    })
}

/// Remove every `reverted:*` note held for this directory and clear `revert_hold`.
pub fn clear_all(state: &mut DirState) {
    state.landing.reverted.clear();
    state.landing.clear_revert_hold();
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_reverted_key(&w.key)));
}

/// Withdraw tracked reverted landings when `on-event` observes a newer `landed`
/// event belonging to this directory.
pub fn withdraw_on_landed(state: &mut DirState, landed_main: Option<&str>) {
    if state.landing.reverted.is_empty() {
        return;
    }
    let Some(new_main) = landed_main.filter(|s| !s.is_empty()) else {
        return;
    };
    let mut dropped = Vec::new();
    state.landing.reverted.retain(|rev| {
        if rev.landing != new_main && rev.baseline_landed.as_deref() != Some(new_main) {
            dropped.push(reverted_key(&rev.landing));
            false
        } else {
            true
        }
    });
    for key in dropped {
        state.withdraw(CORE, &key);
    }
    if state.landing.reverted.is_empty() {
        state.landing.clear_revert_hold();
    }
}

/// Whether `view` shows a newer active landing for this directory than `rev`.
pub fn has_newer_active_landing(view: &LandingView, rev: &RevertedLanding) -> bool {
    let is_newer = |main: &str| {
        !main.is_empty() && main != rev.landing && rev.baseline_landed.as_deref() != Some(main)
    };
    if view
        .last_landed
        .as_ref()
        .is_some_and(|ll| is_newer(&ll.main))
    {
        return true;
    }
    if view.top_active_landed_main.as_deref().is_some_and(is_newer) {
        return true;
    }
    view.last_entry.as_ref().is_some_and(|e| {
        e.kind == "land" && e.state == "landed" && e.candidate.as_deref().is_some_and(is_newer)
    })
}

/// Whether a `reverted:*` note is stale against live kernel `view` (used by
/// read-only `status` / `alarms`).
pub fn is_stale_reverted_note(state: &DirState, note: &Note, view: Option<&LandingView>) -> bool {
    if note.from != CORE || !is_reverted_key(&note.key) {
        return false;
    }
    let landing = &note.key[REVERTED_PREFIX.len()..];
    let Some(rev) = state.landing.reverted.iter().find(|r| r.landing == landing) else {
        return true;
    };
    view.is_some_and(|v| has_newer_active_landing(v, rev))
}

/// Precompute git checks for all tracked reverted landings outside directory locks.
pub fn prefetch(place: &Place, state: &DirState, view: &LandingView) -> Vec<RevertedItemPlan> {
    if state.landing.reverted.is_empty() {
        return Vec::new();
    }
    let main_ref = view
        .main
        .as_deref()
        .or(state.repo.main.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or(MAIN_REF);
    let head = view.base.clone().or_else(|| place.head_fast());
    state
        .landing
        .reverted
        .iter()
        .map(|rev| {
            let need_todo = state.note(CORE, &reverted_key(&rev.landing)).is_none();
            compute_plan(place, rev, main_ref, head.as_deref(), need_todo)
        })
        .collect()
}

/// Reconcile reverted-landing records and `reverted:<landing>` todos directly,
/// computing git facts on demand (called by hooks and `on-event`).
pub fn reconcile(state: &mut DirState, place: &Place, view: &LandingView, at: SettleAt) {
    if state.landing.reverted.is_empty() {
        withdraw_stray_notes(state);
        state.landing.clear_revert_hold();
        return;
    }
    let plans = prefetch(place, state, view);
    reconcile_precomputed(state, view, &plans, at);
}

/// Pure in-memory reconciliation using [`RevertedItemPlan`]s precomputed outside
/// the directory lock.
pub fn reconcile_precomputed(
    state: &mut DirState,
    view: &LandingView,
    plans: &[RevertedItemPlan],
    at: SettleAt,
) {
    if state.landing.reverted.is_empty() {
        withdraw_stray_notes(state);
        state.landing.clear_revert_hold();
        return;
    }
    let hang_now = at == SettleAt::Boundary || state.session.ended.is_some();
    let mut kept = Vec::with_capacity(state.landing.reverted.len());
    let mut to_withdraw = Vec::new();
    let mut to_put = Vec::new();

    for rev in &state.landing.reverted {
        let plan = plans.iter().find(|p| p.landing == rev.landing);
        let withdrawn =
            has_newer_active_landing(view, rev) || plan.is_some_and(|p| p.files_match_main);
        let key = reverted_key(&rev.landing);
        if withdrawn {
            to_withdraw.push(key);
            continue;
        }
        kept.push(rev.clone());
        if hang_now
            && state.note(CORE, &key).is_none()
            && let Some(p) = plan
            && p.crossed
        {
            let text = texts::reverted_landing(&p.title, &p.reason, &p.files);
            let mut note = Note::new(CORE, &key, true, p.files.clone(), text);
            note.keep = true;
            to_put.push(note);
        }
    }

    state.landing.reverted = kept;
    for key in to_withdraw {
        state.withdraw(CORE, &key);
    }
    withdraw_stray_notes(state);
    for note in to_put {
        state.put(note, false);
    }
    if state.landing.reverted.is_empty() {
        state.landing.clear_revert_hold();
    }
}

fn withdraw_stray_notes(state: &mut DirState) {
    let active: BTreeSet<String> = state
        .landing
        .reverted
        .iter()
        .map(|r| reverted_key(&r.landing))
        .collect();
    state
        .inbox
        .notes
        .retain(|w| !(w.from == CORE && is_reverted_key(&w.key) && !active.contains(&w.key)));
}

fn compute_plan(
    place: &Place,
    rev: &RevertedLanding,
    main_ref: &str,
    head: Option<&str>,
    need_todo: bool,
) -> RevertedItemPlan {
    let files = landing_files(place, rev);
    let files_match_main = files_match_main(place, main_ref, &files);
    if files_match_main || !need_todo {
        return RevertedItemPlan {
            landing: rev.landing.clone(),
            files_match_main,
            crossed: false,
            files,
            title: String::new(),
            reason: String::new(),
        };
    }
    let crossed = has_crossed(place, head, rev);
    let (title, reason) = if crossed {
        (
            commit_subject(place, &rev.landing),
            commit_revert_reason(place, &rev.revert_commit),
        )
    } else {
        (String::new(), String::new())
    };
    RevertedItemPlan {
        landing: rev.landing.clone(),
        files_match_main,
        crossed,
        files,
        title,
        reason,
    }
}

/// Whether this directory has crossed `rev.revert_commit`, or never contained
/// `rev.landing` in its baseline (so the reverted content is already unlanded).
fn has_crossed(place: &Place, head: Option<&str>, rev: &RevertedLanding) -> bool {
    let Some(cur) = head.filter(|s| !s.is_empty()) else {
        return false;
    };
    if is_ancestor(place, &rev.revert_commit, cur) {
        return true;
    }
    !is_ancestor(place, &rev.landing, cur)
}

fn is_ancestor(place: &Place, anc: &str, desc: &str) -> bool {
    if anc.is_empty() || desc.is_empty() {
        return false;
    }
    if anc == desc {
        return true;
    }
    place
        .git_code(&["merge-base", "--is-ancestor", anc, desc])
        .is_ok_and(|(code, _)| code == 0)
}

/// Files modified by `rev.landing` (falling back to `rev.version` if unavailable).
fn landing_files(place: &Place, rev: &RevertedLanding) -> Vec<String> {
    if !rev.landing.is_empty() {
        let mut cmd = kit_git::command_for(&place.repo_dirs());
        cmd.args([
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            "-m",
            "--first-parent",
            "--root",
            &rev.landing,
        ]);
        if let Ok(out) = kit_git::output(&mut cmd, None)
            && out.code == 0
        {
            let mut files: Vec<String> = out
                .records()
                .into_iter()
                .filter_map(|p| normalize_rel_path(&p))
                .collect();
            files.sort();
            files.dedup();
            if !files.is_empty() {
                return files;
            }
        }
    }
    outcome::version_files_at(place, &rev.version)
}

/// Whether every file in `files` in this worktree currently matches `main_ref`
/// byte-for-byte (correctly detecting untracked newly-added files absent in `main`).
fn files_match_main(place: &Place, main_ref: &str, files: &[String]) -> bool {
    if files.is_empty() || main_ref.is_empty() {
        return false;
    }
    let mut ls = kit_git::command_for(&place.repo_dirs());
    ls.env("GIT_LITERAL_PATHSPECS", "1")
        .args(["ls-tree", "-z", "-r", "--name-only", main_ref, "--"])
        .args(files);
    let Ok(ls_out) = kit_git::output(&mut ls, None) else {
        return false;
    };
    if ls_out.code != 0 {
        return false;
    }
    let in_main: BTreeSet<String> = ls_out
        .records()
        .into_iter()
        .filter_map(|p| normalize_rel_path(&p))
        .collect();

    let mut tracked_in_main: Vec<&str> = Vec::new();
    for f in files {
        if in_main.contains(f) {
            tracked_in_main.push(f.as_str());
        } else {
            // File does not exist in `main`: only matches if absent on disk too.
            match std::fs::symlink_metadata(place.root.join(f)) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                _ => return false,
            }
        }
    }
    if tracked_in_main.is_empty() {
        return true;
    }
    let mut diff = kit_git::command_for(&place.repo_dirs());
    diff.env("GIT_LITERAL_PATHSPECS", "1")
        .args(["diff", "--quiet", main_ref, "--"])
        .args(&tracked_in_main);
    kit_git::output(&mut diff, None).is_ok_and(|out| out.code == 0)
}

fn commit_subject(place: &Place, commit: &str) -> String {
    if commit.is_empty() {
        return String::new();
    }
    place
        .git(&["log", "-1", "--format=%s", commit])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn commit_revert_reason(place: &Place, commit: &str) -> String {
    if commit.is_empty() {
        return String::new();
    }
    let raw = place
        .git(&["log", "-1", "--format=%B", commit])
        .unwrap_or_default();
    texts::revert_reason(&raw)
}
