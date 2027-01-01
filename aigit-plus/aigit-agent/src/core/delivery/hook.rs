//! Hook-role delivery entry points: per-hook delivery (`say`, `say_read`),
//! read-only visitor cross-directory delivery (`say_visitor`), and unified
//! one-shot core note delivery (`deliver_notes`).
//!
//! The cost of a call does not grow with what is held: one pass over the
//! notes, no aigit command.

use super::access::{self, Context};
use super::note::{CORE, Note, is_session_self_for, recipient_of};
use super::premise::{PremiseDelivery, Wait, check_premise};
use super::receipt::{Carry, Ticket};
use super::select::{
    add_note, collect_due_mentioned, is_deliverable, matching_untold_paths, record_path_trigger,
};
use crate::contract::{HookEvent, HostBinding, Moment, Reply, ReplyCapabilities};
use crate::core::caught_up::{clear_read_paths, clear_read_ranges};
use crate::core::hook::Call;
use crate::core::origin::Told;
use crate::core::overwrite;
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

/// The same after a call that read `read` whole or `read_ranges` partially:
/// ordinary path-bound notes return the complete note and file group on any
/// read or change to an attached file (once per recipient address, or once
/// per reader for shared notes); notes with `read_clears` (`caught-up`) silently
/// clear files read whole and exclude hunks covered by partial reads.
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
    wait: impl FnMut() -> Wait,
) -> Reply {
    let context = compose(
        state,
        carry.into(),
        event,
        agent,
        changed,
        read,
        read_ranges,
        commit,
        wait,
        None,
    );
    if context.message.is_empty() {
        Reply::Nothing
    } else {
        Reply::Context {
            text: context.message.text(),
        }
    }
}

/// Planned writes, observed file access and delayed replies share one queue.
pub(in crate::core) fn say_files(
    state: &mut DirState,
    call: &Call,
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    commit: bool,
) -> Context {
    compose(
        state,
        call.carry(),
        call.event,
        recipient_of(call.event),
        changed,
        read,
        read_ranges,
        commit,
        || crate::core::config::Config::load_for(&call.place).wait,
        Some(&call.place),
    )
}

#[allow(clippy::too_many_arguments)]
fn compose(
    state: &mut DirState,
    carry: Carry<'_>,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    commit: bool,
    mut wait: impl FnMut() -> Wait,
    place: Option<&Place>,
) -> Context {
    let preview = event.moment == Moment::BeforeTool;
    if !preview {
        state.prune_missing_note_paths();
    }
    let can = carry.replies.context;
    let at = now();
    let self_session = is_session_self_for(event, agent);
    let mut touched = changed.to_vec();
    touched.extend(read.iter().cloned());
    touched.extend(read_ranges.iter().map(|(path, _, _)| path.clone()));
    touched.sort();
    touched.dedup();
    if let Some(place) = place {
        access::queue(state, place, event, &touched);
    }
    let mut context = Context::default();
    let message = &mut context.message;
    let mut peer_hits: Vec<(usize, Vec<String>)> = Vec::new();
    for i in 0..state.inbox.notes.len() {
        let w = &state.inbox.notes[i];
        if !w.for_root(state.session.slot)
            || (preview && w.access.is_none())
            || !w.is_active(&state.repo)
        {
            continue;
        }
        let Some(settle_as) = w.recipient_if_unread(agent, self_session) else {
            continue;
        };
        let session_gen = state.session.session_gen;
        let in_flight = w.is_telling(settle_as, None, session_gen, at);
        let at_boundary =
            (commit || event.moment == Moment::SessionStart) && w.from == CORE && w.todo;
        if event.moment == Moment::SessionStart && !(w.todo && (w.due_next_turn || at_boundary)) {
            continue;
        }
        if w.is_unattached_core_note() {
            if !in_flight && can && add_note(message, w, &[], "") {
                state.mark_said(i, carry.ticket, &[], true, at, settle_as);
            }
            continue;
        }
        let at_tool = w.next_tool && self_session && event.moment == Moment::AfterTool;
        let at_start = w.due_next_turn
            && matches!(
                event.moment,
                Moment::SessionStart | Moment::TurnStart | Moment::BeforeModel
            );
        if at_start || (w.todo && (at_tool || at_boundary)) {
            if !in_flight {
                deliver_boundary_note(state, i, carry, settle_as, at, &mut wait, message);
            }
            continue;
        }
        // Peer routing uses the core key. Metadata alone only affects settlement.
        let is_peer = peer::is_peer_note(w);
        let paths = if is_peer || w.read_clears {
            changed
        } else {
            &touched
        };
        let current = !matching_untold_paths(w, paths).is_empty();
        // Requests wait for the file, a boundary or the model call. A plain
        // note whose reply was lost has no other moment coming: say it now.
        let resume = can
            && !preview
            && (!w.todo || event.moment == Moment::BeforeModel)
            && w.before_model.contains(settle_as);
        if w.access.is_none() && !current && !resume {
            apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
            continue;
        }
        if current && (!can || in_flight) && event.moment == Moment::AfterTool {
            state.inbox.notes[i]
                .before_model
                .insert(settle_as.to_string());
        }
        if is_peer {
            collect_peer_hit(state, i, changed, can, settle_as, at, &mut peer_hits);
            continue;
        }
        let line = message.notes.len();
        let sources = if overwrite::is_first(&state.inbox.notes[i]) {
            overwrite::sources(state, &state.inbox.notes[i])
        } else {
            Vec::new()
        };
        deliver_path_note(
            state,
            i,
            settle_as,
            &touched,
            changed,
            read,
            read_ranges,
            carry,
            in_flight,
            resume,
            at,
            &mut wait,
            message,
        );
        if message.notes.len() > line {
            let group = state.inbox.notes[i].access.as_ref().and_then(|id| {
                let mut groups = state.session.origins.iter();
                groups.find(|group| &group.id == id).cloned()
            });
            let sources = group.into_iter().chain(sources);
            context.details.extend(sources.map(|group| (line, group)));
        }
    }
    flush_peer_hits(state, &peer_hits, carry.ticket, agent, at, message);
    if !context.details.is_empty() {
        context.told = Told::load(state, recipient_of(event));
    }
    access::settle(state);
    state.tidy();
    context
}

fn deliver_boundary_note(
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
    let note = &state.inbox.notes[i];
    let paths = if note.todo { &[][..] } else { &note.paths };
    if add_note(message, note, paths, suffix) {
        state.mark_said(i, carry.ticket, &[], true, at, agent);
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
    touched: &[String],
    changed: &[String],
    read: &[String],
    read_ranges: &[(String, usize, usize)],
    carry: Carry<'_>,
    in_flight: bool,
    resume: bool,
    at: u64,
    wait: &mut impl FnMut() -> Wait,
    message: &mut Message,
) {
    let note = &state.inbox.notes[i];
    let per_file = note.read_clears;
    // A path access starts a pending delivery. Once it is pending, a later
    // read must not move the premise's reference tree again. Only a new edit
    // can establish a newer source version for the sender to confirm.
    let missed;
    let triggered = if per_file || !note.due.is_empty() {
        changed
    } else if resume {
        // Another reader's receipt settled the files this one never heard of.
        missed = note.paths.clone();
        &missed
    } else {
        touched
    };
    // One reply at a time, except for notes settled file by file: other files
    // of theirs still go out now.
    if !record_path_trigger(state, i, triggered)
        || (in_flight && !per_file)
        || !carry.replies.context
    {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    }
    let PremiseDelivery::Ready(suffix) = check_premise(state, &state.inbox.notes[i], wait, at)
    else {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    };
    let mentioned = if per_file {
        untold_due(state, i, agent, at)
    } else {
        state.inbox.notes[i].paths.clone()
    };
    if mentioned.is_empty() || !add_note(message, &state.inbox.notes[i], &mentioned, suffix) {
        apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
        return;
    }
    state.mark_said(i, carry.ticket, &mentioned, !per_file, at, agent);
    apply_read_clears(&mut state.inbox.notes[i], read, read_ranges, changed);
}

/// Due files of a note settled file by file that no reply in flight tells yet.
fn untold_due(state: &DirState, i: usize, reader: &str, at: u64) -> Vec<String> {
    let note = &state.inbox.notes[i];
    let session_gen = state.session.session_gen;
    let mut due = collect_due_mentioned(note);
    due.retain(|path| !note.is_telling(reader, Some(path), session_gen, at));
    due
}

#[allow(clippy::too_many_arguments)]
fn collect_peer_hit(
    state: &mut DirState,
    i: usize,
    changed: &[String],
    carry: bool,
    reader: &str,
    at: u64,
    peer_hits: &mut Vec<(usize, Vec<String>)>,
) {
    if !record_path_trigger(state, i, changed) || !carry {
        return;
    }
    let mentioned = untold_due(state, i, reader, at);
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
            let paths: Vec<String> = group
                .files
                .iter()
                .filter(|path| state.inbox.notes[idx].paths.contains(path))
                .cloned()
                .collect();
            if !paths.is_empty() {
                state.mark_said(idx, ticket, &paths, false, at, agent);
            }
        }
    }
}

/// Report notes directly hung on files written by a visitor without consuming
/// or otherwise changing the target directory's notes.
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
        if w.access.is_some() || !w.hears_actor(agent, false) || !is_deliverable(state, w, at) {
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
            peer_hits.push((idx, hit));
        } else {
            matched.push((idx, w.paths.clone(), suffix));
        }
    }
    let mut message = Message::default();
    for (idx, paths, suffix) in matched {
        if !add_note(&mut message, &state.inbox.notes[idx], &paths, suffix) {
            break;
        }
    }
    for group in peer::group_peer_hits(&state.dir, &state.inbox.notes, &peer_hits) {
        if !message.add(false, false, &group.text) {
            break;
        }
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
/// originating session. Visitor reports never change target note state.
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
            aigit_plugin_kit::warn!("aigit-agent: {e}");
            return inline_warnings(call.replies, reply, notes);
        }
    };
    let state = &mut locked.state;
    state.session.select_event(call.event);
    if !session::owns_visit(&state.session, call.event, binding) {
        return inline_warnings(call.replies, reply, notes);
    }
    let agent = recipient_of(call.event);
    let can = call.replies.context && matches!(reply, Reply::Nothing | Reply::Context { .. });
    let at = now();
    let mut message = Message::default();
    call.ticket.bind(origin);
    for text in notes {
        let i = state.queue_unattached_note(agent, text.clone());
        let note = &state.inbox.notes[i];
        if can && is_deliverable(state, note, at) && add_note(&mut message, note, &[], "") {
            state.mark_said(i, Some(call.ticket), &[], true, at, agent);
        }
    }
    if let Err(e) = locked.save(false) {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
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
