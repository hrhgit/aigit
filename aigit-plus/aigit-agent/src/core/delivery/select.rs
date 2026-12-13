//! Shared delivery selection, audience identity, path matching, message
//! rendering, and todo picking used across `hook`, `turn`, and `wake`.

use super::note::{MAIN, Note, TELL, keep_in, path_matches};
use super::premise::{PremiseDelivery, Wait, check_premise};
use crate::contract::HookEvent;
use crate::core::agents::ActorRole;
use crate::core::landing;
use crate::core::state::DirState;
use crate::core::texts::Message;
use std::collections::HashSet;

/// Whether `note` currently has a live wake lease or a live external receipt
/// belonging to `state`'s active session generation.
pub(super) fn is_in_flight(state: &DirState, note: &Note, at: u64) -> bool {
    note.is_waking(at)
        || note
            .pending
            .as_ref()
            .is_some_and(|p| p.is_live_for(note, state.session.session_gen, at))
}

/// Whether `note` is unfinished and not suppressed by an active main conflict.
pub(super) fn is_active(state: &DirState, note: &Note) -> bool {
    !note.finished() && !landing::is_suppressed_by_main_conflict(state, note)
}

/// Shared base eligibility check for read-only delivery paths (`say_visitor`,
/// turn-end `hand_over`, and idle `wake`) that cannot record triggers without
/// delivering.
pub(super) fn is_deliverable(state: &DirState, note: &Note, at: u64) -> bool {
    is_active(state, note) && !is_in_flight(state, note, at)
}

/// Resolved hook actor audience, computed once per hook delivery pass.
pub(super) struct Audience<'a> {
    agent: &'a str,
    standalone_lead: bool,
}

impl<'a> Audience<'a> {
    pub(super) fn of(state: &DirState, event: &HookEvent, agent: &'a str, at: u64) -> Self {
        let standalone_lead = event.subagent.is_some()
            && matches!(
                state.actor_role(event, at),
                ActorRole::Lead {
                    is_subagent: true,
                    ..
                }
            );
        Self {
            agent,
            standalone_lead,
        }
    }

    /// Whether this actor is allowed to hear `note`.
    /// `read_clears` (`caught-up`) and unattached one-shot core notes belong
    /// strictly to their owning agent; standalone `Lead` subagents (no main
    /// session) also hear `owner == Some(MAIN)` (matching `turn.rs`, F46).
    pub(super) fn hears(&self, state: &DirState, note: &Note) -> bool {
        if (note.read_clears || note.is_unattached_core_note()) && note.owner.is_some() {
            note.owner.as_deref() == Some(self.agent)
        } else {
            state.hears(self.agent, note.owner.as_deref())
                || (self.standalone_lead && note.owner.as_deref() == Some(MAIN))
        }
    }
}

/// Paths of `note` that match any changed file and have not been told yet.
pub(super) fn matching_untold_paths(note: &Note, changed: &[String]) -> Vec<String> {
    note.paths
        .iter()
        .filter(|target| {
            changed.iter().any(|f| path_matches(f, target)) && !note.told.contains(target)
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
    for p in &note.due {
        if !note.told.contains(p) && !mentioned.contains(p) {
            mentioned.push(p.clone());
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
    if old.finished() {
        return;
    }
    note.due = keep_in(&old.due, &note.paths);
    if !note.due.is_empty()
        && let Some(tree) = old.due_tree()
        && tracks_all_untold(old, note)
    {
        note.set_due_tree(Some(tree.to_string()));
    }
    if note.todo && old.due_next_turn {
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

/// Render several notes into one message: todos first, then plain notes.
pub(super) fn compose<'a>(
    notes: impl IntoIterator<Item = (&'a Note, &'a [String], &'static str)>,
) -> Message {
    let mut message = Message::default();
    for (note, changed, suffix) in notes {
        if !add_note(&mut message, note, changed, suffix) {
            break;
        }
    }
    message
}

/// Pick undelivered todos owned by `mine` that are deliverable and whose
/// premise allows delivery at `at`, rendering them into one message. Shared by
/// turn-end handover (`waking = false`) and idle wake (`waking = true`).
pub(super) fn pick_todos(
    state: &DirState,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
    at: u64,
    waking: bool,
) -> Option<(Vec<usize>, String)> {
    let mut picked = Vec::new();
    let mut message = Message::default();
    for (i, w) in state.inbox.notes.iter().enumerate() {
        if (waking && w.wake_unconfirmed)
            || !w.todo
            || !is_deliverable(state, w, at)
            || !mine(w.owner.as_deref())
        {
            continue;
        }
        let PremiseDelivery::Ready(suffix) = check_premise(state, w, || wait, at) else {
            continue;
        };
        if !add_note(&mut message, w, &[], suffix) {
            break;
        }
        picked.push(i);
    }
    if picked.is_empty() {
        return None;
    }
    Some((picked, message.text()))
}
