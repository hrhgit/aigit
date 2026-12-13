//! Saying words: when the agent changes a file a word hangs on, in the
//! result of that tool call; what it has to act on and never came near, when
//! its turn is over. What is said is worked out from the directory as it is
//! now (`refresh`), so only the newest state is said and conflicts that
//! went away are not.
//!
//! The cost of a call does not grow with what is held: one pass over the
//! words, no aigit command.

use super::caught_up::{
    CaughtUpPlan, apply_caught_up, caught_up, clear_read_paths, clear_read_ranges, plan_caught_up,
};
use super::conflict;
pub use super::deliver_notes::{deliver_notes, say_visitor};
pub use super::handover::{
    PickedNote, clear_waking, finish_picked, hand_over, mark_waking, pick_wake_todos,
    snapshot_picked,
};
use super::note::{CORE, MAIN, Note, TELL, path_matches};
use super::outcome::{self, SettleAt};
use super::peer;
use super::place::Place;
use super::premise::Wait;
use super::receipt::{Carry, Ticket};
use super::record;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::DirState;
use super::texts::{self, Message};
use crate::contract::{HookEvent, Moment, Reply};
use aigit_plugin_kit::center::Client;
use std::path::Path;

/// Positive evidence that a directory's content is already recorded (or has
/// nothing to record on `main`), so any pending `publish-failed` todo is settled.
///
/// Only true when git is not busy and no own landing is unfollowed, AND either:
/// - this snapshot came from a successful `aigit publish` (`from_publish` or
///   `published.is_some()`); OR
/// - aigit status shows no open change (hence no newer collaborator version),
///   no pending write/merge/follow/conflict, `base == main`, and the worktree
///   has no uncommitted edits or unrecorded commits ahead of `main`.
pub fn is_publish_settled(snap: &Snapshot, git_busy: bool, clean_at_main: bool) -> bool {
    if git_busy || snap.missed_landing.is_some() {
        return false;
    }
    if snap.from_publish || snap.published.is_some() {
        return true;
    }
    clean_at_main
        && snap.change.is_none()
        && !snap.unfinished_write
        && snap.merging.is_none()
        && snap.following.is_none()
        && snap.unresolved.is_empty()
        && snap.main_conflict.is_empty()
        && snap.base.is_some()
        && snap.base == snap.main
}

fn is_clean_at_main(place: &Place, snap: &Snapshot) -> bool {
    let (Some(head), Some(main)) = (snap.head.as_deref(), snap.main.as_deref()) else {
        return false;
    };
    if head != main && !place.same_tree(head, main) {
        return false;
    }
    place
        .git(&["status", "--porcelain", "--untracked-files=normal"])
        .is_ok_and(|out| out.trim().is_empty())
}

/// Probe `place` and `snap` for positive evidence that `publish-failed` is settled.
/// Call only when a `publish-failed` note exists so healthy directories incur zero cost.
pub fn probe_publish_settled(place: &Place, snap: &Snapshot) -> bool {
    let git_busy = place.git_busy();
    if git_busy || snap.missed_landing.is_some() {
        return false;
    }
    if snap.from_publish || snap.published.is_some() {
        return true;
    }
    if !is_publish_settled(snap, false, true) {
        return false;
    }
    is_publish_settled(snap, false, is_clean_at_main(place, snap))
}

/// Read-only live probe for `status` and `alarms` when a directory still holds
/// `publish-failed` (handles manual `aigit sync` with no kernel events, X28).
pub fn probe_dir_publish_settled(dir: &Path) -> bool {
    let Some(place) = Place::locate_at(dir) else {
        return false;
    };
    let Ok(raw) = Client::new(&place.root).status() else {
        return false;
    };
    probe_publish_settled(&place, &Snapshot::from(&raw))
}

/// Whether `note` is an expired `publish-failed` todo according to the shared probe.
pub fn is_stale_publish_failed(note: &Note, publish_settled: bool) -> bool {
    publish_settled && note.from == CORE && note.key == super::turn::PUBLISH_FAILED
}

/// Withdraw `PUBLISH_FAILED` only when [`probe_publish_settled`] finds positive
/// evidence that the directory's content is already recorded (X27/X28).
pub(super) fn maybe_withdraw_publish_failed(state: &mut DirState, place: &Place, snap: &Snapshot) {
    if state.has_publish_failed() && probe_publish_settled(place, snap) {
        state.withdraw(CORE, super::turn::PUBLISH_FAILED);
    }
}

/// Bring what is to be delivered up to date with the directory as it is now.
pub fn refresh(state: &mut DirState, place: &Place, aigit: &Client, snap: &Snapshot) {
    if snap.main.is_some() {
        state.repo.main = snap.main.clone();
    }
    record::switch(state, snap);
    conflict::track_main(state, snap);
    let view = snap.landing_view();
    outcome::settle(state, place, &view, SettleAt::MidTurn);
    if snap.has_queue_alarms {
        outcome::sync_queue_alarms(state, place, snap);
    } else if let Some(entry) = snap
        .last_entry
        .as_ref()
        .filter(|e| e.kind == "land" && e.is_active())
        && state
            .find(CORE, &outcome::queue_alarm_key(entry.entry))
            .is_none()
        && let Ok(raw) = aigit.status()
    {
        let status_snap = Snapshot::from(&raw);
        outcome::sync_queue_alarms(state, place, &status_snap);
    }
    maybe_withdraw_publish_failed(state, place, snap);
    caught_up(state, place, snap);
    state.inbox.stirred = None;
}

/// Data precomputed outside the directory lock for `wake::apply_refresh` so
/// applying the refresh under the lock runs zero external `aigit`/`git` commands.
pub struct PreparedRefresh {
    pub snapshot: Snapshot,
    pub head: Option<String>,
    pub publish_settled: bool,
    pub rejection_files: Option<Vec<String>>,
    pub queue_alarm_files: Vec<(i64, Vec<String>)>,
    pub caught_up: CaughtUpPlan,
}

/// Fetch `aigit status` and compute all `git` data (`head`, rejection files,
/// caught-up diffs/hunks/headings) for a stirred directory OUTSIDE any directory lock.
pub fn prepare_stirred(
    dir: &Path,
    snap_state: &DirState,
    alarm_after: u64,
) -> Option<PreparedRefresh> {
    if !dir.is_dir() {
        return None;
    }
    let dir_place = Place::locate_at(dir)?;
    let aigit = Client::new(&dir_place.root);
    let out = aigit.status().ok()?;
    let snapshot = Snapshot::from(&out);
    let head = snapshot.head.clone();
    let publish_settled =
        snap_state.has_publish_failed() && probe_publish_settled(&dir_place, &snapshot);
    let view = snapshot.landing_view();
    let rejection_files = outcome::prefetch_failure_files(&dir_place, &view);
    let queue_alarm_files = outcome::prefetch_queue_alarm_files(&dir_place, &snapshot);
    let caught_up = plan_caught_up(snap_state, &dir_place, &snapshot, || alarm_after);
    Some(PreparedRefresh {
        snapshot,
        head,
        publish_settled,
        rejection_files,
        queue_alarm_files,
        caught_up,
    })
}

/// Apply a [`PreparedRefresh`] purely in memory (zero external `aigit`/`git` calls).
pub fn apply_prepared_refresh(state: &mut DirState, prepared: PreparedRefresh) {
    if prepared.snapshot.main.is_some() {
        state.repo.main = prepared.snapshot.main.clone();
    }
    record::switch(state, &prepared.snapshot);
    conflict::track_main(state, &prepared.snapshot);
    let view = prepared.snapshot.landing_view();
    outcome::settle_precomputed(
        state,
        &view,
        prepared.rejection_files.as_deref(),
        SettleAt::Boundary,
    );
    outcome::sync_queue_alarms_precomputed(state, &prepared.snapshot, &prepared.queue_alarm_files);
    if prepared.publish_settled {
        state.withdraw(CORE, super::turn::PUBLISH_FAILED);
    }
    apply_caught_up(state, prepared.caught_up);
    state.inbox.stirred = None;
    record::observe(state, &prepared.snapshot, prepared.head);
}

/// One message from several notes: todos first, then plain notes, each marked
/// with who says it. Each note is paired with the changed targets that
/// triggered it this time (empty when handed over as a whole) and its
/// stale-premise suffix (empty when confirmed or not stale).
pub fn compose<'a>(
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

pub(super) fn stale_suffix(state: &DirState, note: &Note) -> &'static str {
    if !state.behind(note) && note.checking().is_none() {
        return "";
    }
    texts::maybe_stale(note, state.behind_files(note), state.behind_main(note))
}

/// At a moment that can carry words (after a tool, before a model call, at
/// the start of a turn): the words `agent` hears whose files `changed`
/// touched, and those due. When the host cannot carry words at this
/// moment, or a word waits for its teller to confirm it (see `premise.rs`),
/// the touched files wait as due. `wait` is evaluated lazily only when a
/// word actually awaits confirmation (M-08).
pub fn say<'t>(
    state: &mut DirState,
    carry: impl Into<Carry<'t>>,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    wait: impl FnMut() -> Wait,
) -> Reply {
    say_read(state, carry, event, agent, changed, &[], &[], false, wait)
}

/// Whether `agent` (at `event`) is allowed to hear note `w`.
/// `read_clears` (`caught-up`) and unattached one-shot core notes belong
/// strictly to their owning agent; standalone `Lead` subagents (no main
/// session) also hear `owner == Some(MAIN)` (matching `turn.rs`, F46).
fn is_audible(state: &DirState, event: &HookEvent, agent: &str, w: &Note) -> bool {
    let unattached_note = w.from == CORE && !w.todo && w.paths.is_empty();
    let is_standalone_lead = event.subagent.is_some()
        && matches!(
            state.actor_role(event, now()),
            super::agents::ActorRole::Lead {
                is_subagent: true,
                ..
            }
        );
    if (w.read_clears || unattached_note) && w.owner.is_some() {
        w.owner.as_deref() == Some(agent)
    } else {
        state.hears(agent, w.owner.as_deref())
            || (is_standalone_lead && w.owner.as_deref() == Some(MAIN))
    }
}

/// The same, after a call that also read `read` whole or `read_ranges` partially:
/// words with `read_clears` (`caught-up`) silently clear files the owning agent
/// just read whole, and exclude hunks covered by partial reads (clearing the file
/// when all hunks are covered). What goes out is marked through
/// `DirState::mark_said`: said now, or held for an external receipt.
#[allow(clippy::too_many_arguments)]
pub fn say_read<'t>(
    state: &mut DirState,
    carry: impl Into<Carry<'t>>,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    commit: bool,
    mut wait: impl FnMut() -> Wait,
) -> Reply {
    state.prune_missing_note_paths();
    let carry: Carry = carry.into();
    let ticket = carry.ticket;
    let can = carry.replies.context;
    let at = now();
    let mut message = Message::default();
    let mut peer_hits: Vec<(usize, Vec<String>)> = Vec::new();
    for i in 0..state.inbox.notes.len() {
        let w = &state.inbox.notes[i];
        if w.finished()
            || w.in_flight(at)
            || outcome::is_suppressed_by_main_conflict(state, w)
            || !is_audible(state, event, agent, w)
        {
            continue;
        }
        let at_boundary =
            (commit || event.moment == Moment::SessionStart) && w.from == CORE && w.todo;
        if event.moment == Moment::SessionStart && !(w.todo && (w.due_next_turn || at_boundary)) {
            continue;
        }
        if w.from == CORE && !w.todo && w.paths.is_empty() {
            if can {
                if !add_note(&mut message, w, &[], "") {
                    continue;
                }
                state.mark_said(i, ticket, &[], true, at);
            }
            continue;
        }
        if w.todo
            && (w.due_next_turn || at_boundary)
            && (at_boundary
                || matches!(
                    event.moment,
                    Moment::SessionStart | Moment::TurnStart | Moment::BeforeModel
                ))
        {
            if can {
                let suffix = stale_suffix(state, &state.inbox.notes[i]);
                if !add_note(&mut message, w, &[], suffix) {
                    continue;
                }
                state.mark_said(i, ticket, &[], true, at);
            }
            continue;
        }
        if peer::is_peer_note(w) {
            collect_peer_hit(state, i, agent, changed, can, &mut peer_hits);
            continue;
        }
        deliver_path_note(
            state,
            i,
            agent,
            changed,
            read,
            read_ranges,
            carry,
            at,
            &mut wait,
            &mut message,
        );
    }
    flush_peer_hits(state, &peer_hits, ticket, at, &mut message);
    state.tidy();
    if message.is_empty() {
        return Reply::Nothing;
    }
    Reply::Context {
        text: message.text(),
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_path_note(
    state: &mut DirState,
    i: usize,
    agent: &str,
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    carry: Carry<'_>,
    at: u64,
    wait: &mut impl FnMut() -> Wait,
    message: &mut Message,
) {
    let read_clears = state.inbox.notes[i].read_clears;
    if read_clears && !read.is_empty() {
        clear_read_paths(&mut state.inbox.notes[i], read, changed);
    }
    if read_clears && !read_ranges.is_empty() {
        clear_read_ranges(&mut state.inbox.notes[i], read_ranges, changed);
    }
    let hit_changed: Vec<String> = state.inbox.notes[i]
        .paths
        .iter()
        .filter(|target| {
            changed.iter().any(|f| path_matches(f, target))
                && !state.inbox.notes[i].told.contains(target)
        })
        .cloned()
        .collect();
    if hit_changed.is_empty() && state.inbox.notes[i].due.is_empty() {
        return;
    }
    if !hit_changed.is_empty() {
        let tree = state.repo.version_tree.clone();
        if state.inbox.notes[i].premise.is_some() || tree.is_some() {
            state.inbox.notes[i].set_due_tree(tree);
        }
    }
    let waiting_confirm = state.awaits(&state.inbox.notes[i])
        && state.is_unconfirmed(&state.inbox.notes[i], wait(), at);
    let suffix = stale_suffix(state, &state.inbox.notes[i]);
    let w = &mut state.inbox.notes[i];
    w.owner.get_or_insert_with(|| agent.to_string());
    if !carry.replies.context || waiting_confirm {
        queue_due(w, hit_changed);
        return;
    }
    let mut delivered = w.clone();
    let mentioned = take_due(&mut delivered, hit_changed.clone());
    if mentioned.is_empty() || !add_note(message, w, &mentioned, suffix) {
        return;
    }
    let whole = w.todo || w.once;
    if carry.ticket.is_some() {
        queue_due(w, hit_changed);
    } else {
        *w = delivered;
    }
    state.mark_said(i, carry.ticket, &mentioned, whole, at);
}

fn queue_due(w: &mut Note, hit_changed: Vec<String>) {
    for p in hit_changed {
        if !w.due.contains(&p) {
            w.due.push(p);
        }
    }
}

fn take_due(w: &mut Note, hit_changed: Vec<String>) -> Vec<String> {
    let due = std::mem::take(&mut w.due);
    w.set_due_tree(None);
    let mut mentioned = Vec::new();
    for p in hit_changed.into_iter().chain(due) {
        if !w.told.contains(&p) {
            w.told.push(p.clone());
            mentioned.push(p);
        }
    }
    mentioned.sort();
    mentioned
}

fn collect_peer_hit(
    state: &mut DirState,
    i: usize,
    agent: &str,
    changed: &[String],
    carry: bool,
    peer_hits: &mut Vec<(usize, Vec<String>)>,
) {
    let hit_changed: Vec<String> = state.inbox.notes[i]
        .paths
        .iter()
        .filter(|target| {
            changed.iter().any(|f| path_matches(f, target))
                && !state.inbox.notes[i].told.contains(target)
        })
        .cloned()
        .collect();
    if hit_changed.is_empty() && state.inbox.notes[i].due.is_empty() {
        return;
    }
    let w = &mut state.inbox.notes[i];
    w.owner.get_or_insert_with(|| agent.to_string());
    if !carry {
        queue_due(w, hit_changed);
        return;
    }
    let mut mentioned = Vec::new();
    for p in hit_changed.into_iter().chain(w.due.iter().cloned()) {
        if !w.told.contains(&p) && !mentioned.contains(&p) {
            mentioned.push(p);
        }
    }
    mentioned.sort();
    if !mentioned.is_empty() {
        peer_hits.push((i, mentioned));
    }
}

fn flush_peer_hits(
    state: &mut DirState,
    peer_hits: &[(usize, Vec<String>)],
    ticket: Option<&Ticket>,
    at: u64,
    message: &mut Message,
) {
    if peer_hits.is_empty() {
        return;
    }
    let groups = peer::group_peer_hits(&state.dir, &state.inbox.notes, peer_hits);
    for group in groups {
        if !message.add(false, false, &group.text) {
            break;
        }
        for idx in group.note_indices {
            if ticket.is_some() {
                state.mark_said(idx, ticket, &group.files, false, at);
                continue;
            }
            let w = &mut state.inbox.notes[idx];
            for p in &group.files {
                if !w.told.contains(p) {
                    w.told.push(p.clone());
                }
            }
            w.due.retain(|p| !group.files.contains(p));
            if w.due.is_empty() {
                w.set_due_tree(None);
            }
            w.said.get_or_insert(at);
        }
    }
}

#[cfg(test)]
#[path = "deliver_tests.rs"]
mod tests;
