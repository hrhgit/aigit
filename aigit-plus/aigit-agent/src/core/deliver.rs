//! Handing things over: interrupts and notes, merged into one message at the
//! next moment the host can carry it. What is said is worked out from the
//! directory as it is now (`refresh`), so only the newest state is said and
//! conflicts that went away are not.

use super::conflict;
use super::look::Look;
use super::place::Place;
use super::record::diff;
use super::run::{Aigit, git, now};
use super::state::DirState;
use super::timing;
use super::words::{self, Message};
use crate::contract::{HookEvent, Host, Moment, Reply};

const CAUGHT_UP: &str = "caught-up";

/// Bring what is to be said up to date with the directory as it is now.
pub fn refresh(state: &mut DirState, place: &Place, aigit: &Aigit, look: &Look) {
    conflict::track_main(state, look);
    caught_up(state, place, look);
    timing::results(state, aigit, Some(look));
    state.stirred = None;
}

/// Main was brought into the directory: which files changed, said once.
/// Only files whose content in the directory changed: main's new files
/// compared with what the directory held before (the newest version
/// recorded there). Main catching up with what the directory already held
/// (its own landing brought back) changes nothing and is not said. With no
/// version recorded, the directory held main as it was.
fn caught_up(state: &mut DirState, place: &Place, look: &Look) {
    let (Some(from), Some(base)) = (look.caught_up_from.clone(), look.base.clone()) else {
        state.caught_told = None;
        return;
    };
    let start = match &state.caught_told {
        Some((told_from, told_to)) if *told_from == from => told_to.clone(),
        _ => from.clone(),
    };
    if start == base {
        return;
    }
    // Not handed over yet: say the whole stretch at once.
    let pending = state.said.iter().any(|s| s.key == CAUGHT_UP);
    let (range_start, before) = match (&state.caught_start, pending) {
        (Some(earlier), true) => (earlier.clone(), state.caught_before.clone()),
        _ => (start, state.recorded.clone()),
    };
    // A version git no longer has: compared with main as it was.
    let before = before.filter(|v| {
        git(
            &place.root,
            &["rev-parse", "--verify", "-q", &format!("{v}^{{commit}}")],
        )
        .is_ok()
    });
    let mut files = diff(place, &range_start, &base);
    if let Some(before) = &before {
        let differ = diff(place, before, &base);
        files.retain(|f| differ.contains(f));
    }
    state.caught_start = Some(range_start);
    state.caught_before = before;
    state.caught_told = Some((from, base));
    if files.is_empty() {
        state.unsay(CAUGHT_UP);
    } else {
        state.say(CAUGHT_UP, false, words::caught_up(&files));
    }
}

/// Everything waiting to be said. `interrupts_only`: just what the agent
/// must act on (a turn can be kept going with it, notes cannot).
fn gather(state: &DirState, interrupts_only: bool) -> Message {
    let mut message = Message::default();
    for said in &state.said {
        if said.interrupt {
            message.interrupt(&said.text);
        } else if !interrupts_only {
            message.note(&said.text);
        }
    }
    for (_, note) in state.waiting_notes() {
        if note.interrupt {
            message.relay_interrupt(&note.text);
        } else if !interrupts_only {
            message.relay_note(&note.text);
        }
    }
    message
}

/// The handed-over things are done with.
fn handed(state: &mut DirState, interrupts_only: bool) {
    state.said.retain(|s| interrupts_only && !s.interrupt);
    let at = now();
    for note in state.notes.values_mut() {
        if note.delivered.is_none() && (note.interrupt || !interrupts_only) {
            note.delivered = Some(at);
        }
    }
}

/// The reply that hands over what waits, if this hook can carry it. `first`
/// goes before everything else (the reminder at the start of a session).
pub fn reply(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    first: Option<String>,
) -> Reply {
    if event.moment == Moment::TurnEnd {
        let kept_going = event.turn_end.as_ref().is_some_and(|t| t.continued);
        let message = gather(state, true);
        if message.is_empty() || kept_going {
            return Reply::Nothing;
        }
        let reply = Reply::Continue {
            reason: message.text(),
        };
        if !host.can_reply(event, &reply) {
            return Reply::Nothing;
        }
        handed(state, true);
        return reply;
    }
    let mut message = gather(state, false);
    if let Some(first) = &first {
        message.notes.insert(0, first.clone());
    }
    if message.is_empty() {
        return Reply::Nothing;
    }
    let reply = Reply::Context {
        text: message.text(),
    };
    if !host.can_reply(event, &reply) {
        return Reply::Nothing;
    }
    handed(state, false);
    reply
}

/// Something waits to be said, or may: worth asking aigit how things are.
pub fn anything_waiting(state: &DirState) -> bool {
    state.stirred.is_some()
        || !state.said.is_empty()
        || !state.requests.is_empty()
        || state.waiting_notes().next().is_some()
}
