//! Visitor cross-directory delivery and one-shot deferred core notes, split
//! from `deliver.rs` to keep each file focused on one responsibility.

use super::deliver::{compose, stale_suffix};
use super::premise::Wait;
use super::run::now;
use super::state::{DeferredNote, DirState};
use super::word::{Word, path_matches};
use super::words::Message;
use crate::contract::{HookEvent, Host, Reply};

/// Read-only delivery for a visitor cross-directory write (S-01): report active
/// words directly hung on `changed` files when the host can carry `Context`,
/// without mutating target-directory session, `told`, `said`, `due`, or `owner`.
pub fn say_visitor(
    state: &DirState,
    host: &dyn Host,
    event: &HookEvent,
    changed: &[String],
    mut wait: impl FnMut() -> Wait,
) -> Reply {
    if changed.is_empty()
        || !host.can_reply(
            event,
            &Reply::Context {
                text: String::new(),
            },
        )
    {
        return Reply::Nothing;
    }
    let at = now();
    let mut matched: Vec<(&Word, Vec<String>, &'static str)> = Vec::new();
    for w in &state.inbox.words {
        if w.done()
            || w.read_clears
            || w.is_waking(at)
            || (state.awaits(w) && state.is_unconfirmed(w, wait(), at))
        {
            continue;
        }
        let hit: Vec<String> = w
            .paths
            .iter()
            .filter(|target| {
                changed.iter().any(|f| path_matches(f, target)) && !w.told.contains(target)
            })
            .cloned()
            .collect();
        if !hit.is_empty() {
            matched.push((w, hit, stale_suffix(state, w)));
        }
    }
    let message = compose(
        matched
            .iter()
            .map(|(w, files, suffix)| (*w, files.as_slice(), *suffix)),
    );
    if message.is_empty() {
        Reply::Nothing
    } else {
        Reply::Context {
            text: message.text(),
        }
    }
}

/// Attach a one-shot core note directly to `reply` when the host can carry
/// `Context`, otherwise drop it (used when there is no owning session to defer into).
pub fn attach_note_only(host: &dyn Host, event: &HookEvent, reply: Reply, note: String) -> Reply {
    if !host.can_reply(
        event,
        &Reply::Context {
            text: String::new(),
        },
    ) {
        return reply;
    }
    append_core_note(reply, &note)
}

/// Attach a one-shot core note directly to `reply` when the host can carry
/// `Context`, otherwise queue it in `state.session.deferred_notes` for that
/// agent's next `BeforeModel` / `TurnStart` (M-16).
pub fn attach_or_defer_note(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    agent: &str,
    reply: Reply,
    note: String,
) -> Reply {
    if host.can_reply(
        event,
        &Reply::Context {
            text: String::new(),
        },
    ) {
        return append_core_note(reply, &note);
    }
    let item = DeferredNote {
        agent: agent.to_string(),
        text: note,
    };
    if !state.session.deferred_notes.contains(&item) {
        state.session.deferred_notes.push(item);
    }
    reply
}

fn append_core_note(reply: Reply, note: &str) -> Reply {
    let mut msg = Message::default();
    msg.add(false, false, note);
    let formatted = msg.text();
    match reply {
        Reply::Nothing => Reply::Context { text: formatted },
        Reply::Context { mut text } => {
            text.push('\n');
            text.push_str(&formatted);
            Reply::Context { text }
        }
        other => other,
    }
}

pub(super) fn drain_deferred_notes(state: &mut DirState, agent: &str, message: &mut Message) {
    let mut kept = Vec::new();
    for note in std::mem::take(&mut state.session.deferred_notes) {
        if note.agent == agent {
            message.add(false, false, &note.text);
        } else {
            kept.push(note);
        }
    }
    state.session.deferred_notes = kept;
}
