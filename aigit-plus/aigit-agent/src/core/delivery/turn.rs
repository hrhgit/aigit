//! Turn-end delivery role: turning undelivered todos into a continuation
//! request (`hand_over`) and deferring undeliverable todos to the next turn
//! (`mark_due_next_turn`).

use super::note::{is_session_self, recipient_of};
use super::premise::Wait;
use super::receipt::{Carry, Ticket};
use super::select;
use crate::contract::{HookEvent, Reply};
use crate::core::landing;
use crate::core::run::now;
use crate::core::state::DirState;

/// Mark the picked todos as handed over and drop finished non-kept notes.
/// Held for a write receipt, `mark_said` keeps `due_next_turn` set so a
/// reply that never got written is handed over again at the next turn.
fn finish_todos(
    state: &mut DirState,
    picked: &[usize],
    ticket: Option<&Ticket>,
    event: &HookEvent,
    at: u64,
) {
    let recipient = recipient_of(event);
    let self_session = is_session_self(event);
    for &i in picked {
        let settle_as = state.inbox.notes[i]
            .matched_recipient(&recipient, self_session)
            .unwrap_or_else(|| recipient.clone());
        state.mark_said(i, ticket, &[], true, at, Some(&settle_as));
    }
    state.tidy();
}

/// At the end of a turn: hand over, as one request to go on, the todos `mine`
/// picks that were never said, except those waiting for their teller to confirm
/// them (`premise.rs`). Not when the turn was itself kept going, or the host
/// cannot keep it going: they wait for the next end.
pub(in crate::core) fn hand_over<'t>(
    state: &mut DirState,
    carry: impl Into<Carry<'t>>,
    event: &HookEvent,
    mine: impl Fn(&super::note::Note) -> bool,
    wait: Wait,
) -> Reply {
    if event.turn_end.as_ref().is_some_and(|t| t.continued) {
        return Reply::Nothing;
    }
    let at = now();
    let Some((picked, reason)) = select::pick_todos(state, mine, wait, at, false) else {
        return Reply::Nothing;
    };
    let reply = Reply::Continue { reason };
    let carry: Carry = carry.into();
    if !carry.replies.allows(&reply) {
        return Reply::Nothing;
    }
    finish_todos(state, &picked, carry.ticket, event, at);
    reply
}

/// When `TurnEnd` could not deliver an unfinished todo (e.g. `dsh turn/end`,
/// Claude `StopFailure`, Codex `Interrupt`, Agy failed `Stop`, or `continued`),
/// mark it `due_next_turn` so the next turn start / before-model delivers it (Req 6, F21).
pub(in crate::core) fn mark_due_next_turn(
    state: &mut DirState,
    mine: impl Fn(&super::note::Note) -> bool,
    background: bool,
) {
    if background {
        return;
    }
    for i in 0..state.inbox.notes.len() {
        let mark = {
            let w = &state.inbox.notes[i];
            w.todo && !w.finished() && !landing::is_suppressed_by_main_conflict(state, w) && mine(w)
        };
        if mark {
            state.inbox.notes[i].due_next_turn = true;
        }
    }
}
