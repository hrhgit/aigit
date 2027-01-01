//! Shared delivery selection, audience identity, path matching, message
//! rendering, and todo picking used across `hook`, `turn`, and `wake`.

use super::note::{Note, TELL, keep_in, path_matches};
use super::premise::{PremiseDelivery, Wait, check_premise};
use crate::core::landing;
use crate::core::snapshot::LandingView;
use crate::core::state::{DirState, RepoTrack};
use crate::core::texts::Message;
use std::collections::HashSet;

impl Note {
    pub(super) fn is_active(&self, repo: &RepoTrack) -> bool {
        !self.finished() && !landing::is_suppressed_by_main_conflict(repo, self)
    }

    pub(in crate::core) fn is_active_todo(&self, repo: &RepoTrack) -> bool {
        self.todo && self.is_active(repo)
    }

    /// Status and alarms include pending receipts until delivery is confirmed.
    pub(in crate::core) fn is_current_for_status(
        &self,
        repo: &RepoTrack,
        view: Option<&LandingView>,
        publish_settled: bool,
    ) -> bool {
        self.is_active(repo)
            && !landing::is_stale_landing_note(self, view)
            && !super::refresh::is_stale_publish_failed(self, publish_settled)
    }
}

/// Shared base eligibility check for read-only delivery paths (`say_visitor`,
/// turn-end `hand_over`, and idle `wake`) that cannot record triggers without
/// delivering.
pub(super) fn is_deliverable(state: &DirState, note: &Note, at: u64) -> bool {
    note.is_active(&state.repo) && !note.in_flight(state.session.session_gen, at)
}

/// Paths of `note` that match any changed file and have not been told yet.
pub(super) fn matching_untold_paths(note: &Note, changed: &[String]) -> Vec<String> {
    note.paths
        .iter()
        .filter(|target| {
            changed.iter().any(|f| path_matches(f, target))
                && (!note.settles_per_file() || !note.told.contains(target))
        })
        .cloned()
        .collect()
}

/// Record any newly touched untold paths onto `note.due` and refresh
/// `due_tree` to the current repo version tree (even while `note` is in flight,
/// without mutating its receipt fingerprint). Returns whether `note` has any
/// due paths waiting for delivery.
pub(super) fn record_path_trigger(state: &mut DirState, i: usize, changed: &[String]) -> bool {
    let hit_changed = matching_untold_paths(&state.inbox.notes[i], changed);
    if !hit_changed.is_empty() {
        let tree = state.repo.version_tree.clone();
        let note = &mut state.inbox.notes[i];
        if note.premise.is_some() || tree.is_some() {
            note.set_due_tree(tree);
        }
        for p in hit_changed {
            if !note.due.contains(&p) {
                note.due.push(p);
            }
        }
    }
    !state.inbox.notes[i].due.is_empty()
}

/// Untold paths currently queued in `note.due`, deduplicated and sorted for
/// deterministic rendering.
pub(super) fn collect_due_mentioned(note: &Note) -> Vec<String> {
    let mut mentioned = Vec::new();
    for path in &note.due {
        if (note.has_explicit_recipients() || !note.told.contains(path))
            && !mentioned.contains(path)
        {
            mentioned.push(path.clone());
        }
    }
    mentioned.sort();
    mentioned
}

/// Carry unsatisfied delivery triggers (`due`, safe `due_tree`, and
/// `due_next_turn`) from an unfinished replaced note under the same `(from, key)`
/// without inheriting in-flight leases (`pending`/`waking_until`) or spilling
/// triggers onto unrelated paths.
pub(super) fn inherit_replaced_triggers(note: &mut Note, old: &Note) {
    if old.finished() || old.to != note.to || old.slot != note.slot {
        return;
    }
    note.due = keep_in(&old.due, &note.paths);
    if !note.due.is_empty()
        && let Some(tree) = old.due_tree()
        && tracks_all_untold(old, note)
    {
        note.set_due_tree(Some(tree.to_string()));
    }
    if !note.due.is_empty() {
        note.before_model.clone_from(&old.before_model);
    }
    if old.due_next_turn {
        note.due_next_turn = true;
    }
}

/// Whether every untold path on `note` was actively tracked (present and untold)
/// on `old`, so `old.due_tree` reflects all edits to `note`'s untold paths.
fn tracks_all_untold(old: &Note, note: &Note) -> bool {
    if note.paths.len() <= 32 && old.paths.len() <= 32 {
        return note
            .paths
            .iter()
            .all(|p| note.told.contains(p) || (old.paths.contains(p) && !old.told.contains(p)));
    }
    let note_told: HashSet<&str> = note.told.iter().map(String::as_str).collect();
    let old_paths: HashSet<&str> = old.paths.iter().map(String::as_str).collect();
    let old_told: HashSet<&str> = old.told.iter().map(String::as_str).collect();
    note.paths.iter().all(|p| {
        let s = p.as_str();
        note_told.contains(s) || (old_paths.contains(s) && !old_told.contains(s))
    })
}

pub(super) fn add_note(
    message: &mut Message,
    note: &Note,
    changed: &[String],
    suffix: &str,
) -> bool {
    let mut text = note.text_for(changed);
    text.push_str(suffix);
    message.add(note.todo, note.from == TELL, &text)
}

/// At turn end include addressed reminders alongside todos. Only todos can
/// wake an idle session. Shared notes and file diffs require actual access.
pub(super) fn pick_handover(
    state: &DirState,
    mine: impl Fn(&Note) -> bool,
    wait: Wait,
    at: u64,
    waking: bool,
) -> Option<(Vec<usize>, String)> {
    let mut picked = Vec::new();
    let mut message = Message::default();
    for (i, w) in state.inbox.notes.iter().enumerate() {
        if !w.for_root(state.session.slot)
            || !w.has_explicit_recipients()
            || w.access.is_some()
            || (waking && w.wake_unconfirmed)
            || (!w.todo && (waking || w.once || !w.is_due_at_turn_boundary()))
            || !is_deliverable(state, w, at)
            || !mine(w)
        {
            continue;
        }
        let PremiseDelivery::Ready(suffix) = check_premise(state, w, || wait, at) else {
            continue;
        };
        let paths = if w.todo { &[][..] } else { &w.paths };
        if !add_note(&mut message, w, paths, suffix) {
            break;
        }
        picked.push(i);
    }
    if picked.is_empty() {
        return None;
    }
    Some((picked, message.text()))
}
