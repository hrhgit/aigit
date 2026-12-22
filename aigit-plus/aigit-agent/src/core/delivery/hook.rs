//! Hook-role delivery entry points: per-hook delivery (`say`, `say_read`),
//! read-only visitor cross-directory delivery (`say_visitor`), and unified
//! one-shot core note delivery (`deliver_notes`).
//!
//! The cost of a call does not grow with what is held: one pass over the
//! notes, no aigit command.

use super::note::{CORE, Note, agent_of};
use super::premise::{PremiseDelivery, Wait, check_premise};
use super::receipt::{Carry, Ticket};
use super::select::{
    Audience, add_note, collect_due_mentioned, is_active, is_deliverable,
    matching_untold_paths, record_path_trigger,
};
use crate::contract::{HookEvent, HostBinding, Moment, Reply, ReplyCapabilities};
use crate::core::caught_up::{clear_read_paths, clear_read_ranges};
use crate::core::hook::Call;
use crate::core::peer;
use crate::core::place::Place;
use crate::core::run::now;
use crate::core::session;
use crate::core::state::{self, DirState};
use crate::core::texts::Message;
use std::path::Path;

/// At a moment that can carry words (after a tool, before a model call, at
/// the start of a turn): the words `agent` hears whose files changed, and
/// those due. When the host cannot carry words at this moment,
/// or a word waits for its teller to confirm it (`premise.rs`), the touched
/// files wait as due. `wait` is evaluated lazily only when a word actually
/// awaits confirmation (M-08).
pub(in crate::core) fn say<'t>(
    state: &mut DirState,
    carry: impl Into<Carry<'t>>,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    wait: impl FnMut() -> Wait,
) -> Reply {
    say_read(state, carry, event, agent, changed, &[], &[], false, wait)
}

/// The same, after a call that also read `read` whole or `read_ranges` partially:
/// words with `read_clears` (`caught-up`) silently clear files the owning agent
/// just read whole, and exclude hunks covered by partial reads (clearing the file
/// when all hunks are covered). What goes out is settled through
/// `DirState::mark_said`: held until the native write is confirmed.
#[allow(clippy::too_many_arguments)]
pub(in crate::core) fn say_read<'t>(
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
    let can = carry.replies.context;
    let at = now();
    let audience = Audience::of(state, event, agent, at);
    let mut touched = changed.to_vec();
    touched.extend(read.iter().cloned());
    touched.extend(read_ranges.iter().map(|(path, _, _)| path.clone()));
    touched.sort();
    touched.dedup();
    let mut message = Message::default();
    let mut peer_hits: Vec<(usize, Vec<String>)> = Vec::new();
    for i in 0..state.inbox.notes.len() {
        let w = &state.inbox.notes[i];
        if !is_active(state, w) || !audience.hears(state, w) {
            continue;
        }
        let in_flight = w.in_flight(state.session.session_gen, at);
        let at_boundary =
            (commit || event.moment == Moment::SessionStart) && w.from == CORE && w.todo;
        if event.moment == Moment::SessionStart && !(w.todo && (w.due_next_turn || at_boundary)) {
            continue;
        }
        if w.is_unattached_core_note() {
            if !in_flight && can && add_note(&mut message, w, &[], "") {
                state.mark_said(i, carry.ticket, &[], true, at, Some(agent));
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
            if !in_flight {
                deliver_boundary_todo(state, i, carry, agent, at, &mut wait, &mut message);
            }
            continue;
        }
        if peer::is_peer_note(w) {
            collect_peer_hit(state, i, changed, can, in_flight, &mut peer_hits);
            continue;
        }
        deliver_path_note(
            state,
            i,
            agent,
            changed,
            changed,
            read,
            read_ranges,
            carry,
            in_flight,
            at,
            &mut wait,
            &mut message,
        );
    }
    flush_peer_hits(state, &peer_hits, carry.ticket, agent, at, &mut message);
    state.tidy();
    if message.is_empty() {
        Reply::Nothing
    } else {
        Reply::Context {
            text: message.text(),
        }
    }
}

fn deliver_boundary_todo(
    state: &mut DirState,
    i: usize,
    carry: Carry<'_>,
    agent: &str,
    at: u64,
    wait: &mut impl FnMut() -> Wait,
    message: &mut Message,
) {
    if !carry.replies.context {
        return;
    }
    let PremiseDelivery::Ready(suffix) = check_premise(state, &state.inbox.notes[i], wait, at)
    else {
        return;
    };
    if add_note(message, &state.inbox.notes[i], &[], suffix) {
        state.mark_said(i, carry.ticket, &[], true, at, Some(agent));
    }
}

fn apply_read_clears(
    note: &mut Note,
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    changed: &[String],
) {
    if !note.read_clears {
        return;
    }
    if !read.is_empty() {
        clear_read_paths(note, read, changed);
    }
    if !read_ranges.is_empty() {
        clear_read_ranges(note, read_ranges, changed);
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_path_note(
    state: &mut DirState,
    i: usize,
    agent: &str,
    triggered: &[String],
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    carry: Carry<'_>,
    in_flight: bool,
    at: u64,
    wait: &mut impl FnMut() -> Wait,
    message: &mut Message,
) {
    if !record_path_trigger(state, i, triggered) || in_flight {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    }
    if state.inbox.notes[i].owner.is_none() {
        state.inbox.notes[i].owner = Some(agent.to_string());
    }
    if !carry.replies.context {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    }
    let PremiseDelivery::Ready(suffix) = check_premise(state, &state.inbox.notes[i], wait, at)
    else {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    };
    let mentioned = collect_due_mentioned(&state.inbox.notes[i]);
    if mentioned.is_empty() || !add_note(message, &state.inbox.notes[i], &mentioned, suffix) {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    }
    let whole = state.inbox.notes[i].todo || state.inbox.notes[i].once;
    state.mark_said(i, carry.ticket, &mentioned, whole, at, Some(agent));
    apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
}

fn collect_peer_hit(
    state: &mut DirState,
    i: usize,
    changed: &[String],
    carry: bool,
    in_flight: bool,
    peer_hits: &mut Vec<(usize, Vec<String>)>,
) {
    if !record_path_trigger(state, i, changed) || in_flight {
        return;
    }
    let w = &mut state.inbox.notes[i];
    if !carry {
        return;
    }
    let mentioned = w.paths.clone();
    if !mentioned.is_empty() {
        peer_hits.push((i, mentioned));
    }
}

fn flush_peer_hits(
    state: &mut DirState,
    peer_hits: &[(usize, Vec<String>)],
    ticket: Option<&Ticket>,
    agent: &str,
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
            let paths = state.inbox.notes[idx].paths.clone();
            state.mark_said(idx, ticket, &paths, true, at, Some(agent));
        }
    }
}

/// Deliver notes directly hung on files read or changed by a visitor, while
/// honoring the note's address and recording that recipient's read.
pub(in crate::core) fn say_visitor(
    state: &mut DirState,
    agent: &str,
    replies: ReplyCapabilities,
    touched: &[String],
    mut wait: impl FnMut() -> Wait,
) -> Reply {
    if touched.is_empty() || !replies.context {
        return Reply::Nothing;
    }
    let at = now();
    let workdir = Path::new(&state.dir);
    let check_exists = workdir.is_dir();
    let mut matched: Vec<(usize, Vec<String>, &'static str)> = Vec::new();
    let mut peer_hits: Vec<(usize, Vec<String>)> = Vec::new();
    for (idx, w) in state.inbox.notes.iter().enumerate() {
        if !w.to.matches(agent) || w.was_read_by(agent) || !is_deliverable(state, w, at) {
            continue;
        }
        let mut hit = matching_untold_paths(w, touched);
        if w.prunes_missing_paths() && check_exists {
            hit.retain(|target| std::fs::symlink_metadata(workdir.join(target)).is_ok());
        }
        if hit.is_empty() {
            continue;
        }
        let PremiseDelivery::Ready(suffix) = check_premise(state, w, &mut wait, at) else {
            continue;
        };
        if peer::is_peer_note(w) {
            peer_hits.push((idx, w.paths.clone()));
        } else {
            matched.push((idx, w.paths.clone(), suffix));
        }
    }
    let mut message = Message::default();
    let mut delivered = Vec::new();
    for (idx, paths, suffix) in matched {
        if add_note(&mut message, &state.inbox.notes[idx], &paths, suffix) {
            delivered.push((idx, paths));
        } else {
            break;
        }
    }
    for group in peer::group_peer_hits(&state.dir, &state.inbox.notes, &peer_hits) {
        if !message.add(false, false, &group.text) {
            break;
        }
        for idx in group.note_indices {
            delivered.push((idx, state.inbox.notes[idx].paths.clone()));
        }
    }
    for (idx, paths) in delivered {
        state.mark_said(idx, None, &paths, true, at, Some(agent));
    }
    if message.is_empty() {
        Reply::Nothing
    } else {
        Reply::Context {
            text: message.text(),
        }
    }
}

/// The target lock has been released. Main-checkout warnings belong to the
/// originating session. Notes delivered from the target directory were
/// already marked read by their addressed visitor.
pub(in crate::core) fn deliver_notes(
    call: &Call,
    reply: Reply,
    origin: Option<&Place>,
    binding: Option<&HostBinding>,
    notes: &[String],
) -> Reply {
    if notes.is_empty() {
        return reply;
    }
    let Some(origin) = origin else {
        return inline_warnings(call.replies, reply, notes);
    };
    let dir = origin.root.to_string_lossy();
    let mut locked = match state::lock_light(&origin.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return inline_warnings(call.replies, reply, notes);
        }
    };
    let state = &mut locked.state;
    if !session::owns_visit(&state.session, call.event, binding) {
        return inline_warnings(call.replies, reply, notes);
    }
    let agent = agent_of(call.event);
    let can = call.replies.context && matches!(reply, Reply::Nothing | Reply::Context { .. });
    let at = now();
    let mut message = Message::default();
    call.ticket.bind(origin);
    for text in notes {
        let i = state.queue_unattached_note(&agent, text.clone());
        let note = &state.inbox.notes[i];
        if can && is_deliverable(state, note, at) && add_note(&mut message, note, &[], "") {
            state.mark_said(i, Some(call.ticket), &[], true, at, Some(&agent));
        }
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    append_warnings(reply, message)
}

/// Without a verified origin there is no safe inbox for a later retry.
pub(in crate::core) fn inline_warnings(
    replies: ReplyCapabilities,
    reply: Reply,
    notes: &[String],
) -> Reply {
    let mut message = Message::default();
    if replies.context {
        for text in notes {
            if !message.add(false, false, text) {
                break;
            }
        }
    }
    append_warnings(reply, message)
}

fn append_warnings(reply: Reply, message: Message) -> Reply {
    if message.is_empty() {
        return reply;
    }
    match reply {
        Reply::Nothing => Reply::Context {
            text: message.text(),
        },
        Reply::Context { mut text } => {
            text.push('\n');
            text.push_str(&message.text());
            Reply::Context { text }
        }
        other => other,
    }
}
