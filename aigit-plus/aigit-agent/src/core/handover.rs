//! Turning undelivered todos into a continuation request at turn end, or picking
//! and marking them in-flight when waking an idle session.

use super::deliver::stale_suffix;
use super::premise::Wait;
use super::receipt::{Carry, Ticket};
use super::run::now;
use super::state::DirState;
use crate::contract::{HookEvent, Reply};

/// Identity snapshot of a picked todo so it can be matched safely after
/// releasing and re-acquiring the directory state lock around external wake I/O.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedNote {
    pub from: String,
    pub key: String,
    pub text: String,
    pub paths: Vec<String>,
}

/// Pick the undelivered todos owned by `mine` that are not waiting for their
/// teller to confirm them (see `premise.rs`) and not currently in-flight to a
/// host wake call, and render them into one message. Shared by turn-end
/// handover and waking an idle session.
pub fn pick_todos(
    state: &DirState,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
    at: u64,
) -> Option<(Vec<usize>, String)> {
    let mut picked = Vec::new();
    let mut message = super::texts::Message::default();
    for (i, w) in state.inbox.notes.iter().enumerate() {
        if !w.todo
            || w.finished()
            || !mine(w.owner.as_deref())
            || w.in_flight(at)
            || super::outcome::is_suppressed_by_main_conflict(state, w)
            || state.is_unconfirmed(w, wait, at)
        {
            continue;
        }
        if !super::deliver::add_note(&mut message, w, &[], stale_suffix(state, w)) {
            break;
        }
        picked.push(i);
    }
    if picked.is_empty() {
        return None;
    }
    let text = message.text();
    Some((picked, text))
}

/// Snapshot the identities of notes at `indices`.
pub fn snapshot_picked(state: &DirState, indices: &[usize]) -> Vec<PickedNote> {
    indices
        .iter()
        .filter_map(|&i| state.inbox.notes.get(i))
        .map(|w| PickedNote {
            from: w.from.clone(),
            key: w.key.clone(),
            text: w.text.clone(),
            paths: w.paths.clone(),
        })
        .collect()
}

/// Mark `indices` as currently in-flight for an external wake call until `until`.
pub fn mark_waking(state: &mut DirState, indices: &[usize], until: u64) {
    for &i in indices {
        if let Some(w) = state.inbox.notes.get_mut(i) {
            w.waking_until = Some(until);
        }
    }
}

/// Clear in-flight waking markers on notes matching `picked`.
pub fn clear_waking(state: &mut DirState, picked: &[PickedNote]) {
    for item in picked {
        if let Some(w) = state.inbox.notes.iter_mut().find(|w| {
            w.from == item.from && w.key == item.key && w.text == item.text && w.paths == item.paths
        }) {
            w.waking_until = None;
        }
    }
}

/// Mark the picked todos as handed over and drop finished non-kept notes.
/// Held for an external receipt, each is also due at the next turn, so a
/// reply that never got written is handed over again then.
fn finish_todos(state: &mut DirState, picked: &[usize], ticket: Option<&Ticket>, at: u64) {
    for &i in picked {
        state.mark_said(i, ticket, &[], true, at);
        if ticket.is_some() {
            state.inbox.notes[i].due_next_turn = true;
        }
    }
    state.tidy();
}

/// Mark todos that still match `picked` as handed over after re-locking.
/// If a note was replaced with new text/paths or cleared meanwhile, it is left alone.
pub fn finish_picked(state: &mut DirState, picked: &[PickedNote], at: u64) {
    for item in picked {
        if let Some(w) = state.inbox.notes.iter_mut().find(|w| {
            w.from == item.from
                && w.key == item.key
                && w.text == item.text
                && w.paths == item.paths
                && !w.finished()
        }) {
            w.finish(at);
        }
    }
    state.tidy();
}

/// At the end of a turn: hand over, as one request to go on, the todos
/// `mine` picks that were never said, except those waiting for their
/// teller to confirm them (see `premise.rs`). Not when the turn was
/// itself kept going, or the host cannot keep it going: they wait for the
/// next end.
pub fn hand_over<'t>(
    state: &mut DirState,
    carry: impl Into<Carry<'t>>,
    event: &HookEvent,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
) -> Reply {
    if event.turn_end.as_ref().is_some_and(|t| t.continued) {
        return Reply::Nothing;
    }
    let at = now();
    let Some((picked, reason)) = pick_todos(state, mine, wait, at) else {
        return Reply::Nothing;
    };
    let reply = Reply::Continue { reason };
    let carry: Carry = carry.into();
    if !carry.replies.allows(&reply) {
        return Reply::Nothing;
    }
    finish_todos(state, &picked, carry.ticket, at);
    reply
}

/// When `TurnEnd` could not deliver an unfinished todo (e.g. `dsh turn/end`,
/// Claude `StopFailure`, Codex `Interrupt`, Agy failed `Stop`, or `continued`),
/// mark it `due_next_turn` so the next turn start / before-model delivers it (Req 6, F21).
pub fn mark_due_next_turn(
    state: &mut DirState,
    mine: impl Fn(Option<&str>) -> bool,
    background: bool,
) {
    let has_main_conflict = state.repo.main_conflict.is_some();
    for w in &mut state.inbox.notes {
        let suppressed = has_main_conflict && super::outcome::is_conflict_land_failed(w);
        if w.todo && !w.finished() && !suppressed && mine(w.owner.as_deref()) && !background {
            w.due_next_turn = true;
        }
    }
}
