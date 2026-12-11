//! Visitor cross-directory delivery and unified one-shot core note delivery,
//! split from `deliver.rs` to keep each file focused on one responsibility.

use super::deliver::{compose, stale_suffix};
use super::note::{CORE, Note, path_matches};
use super::peer;
use super::place::Place;
use super::premise::Wait;
use super::run::now;
use super::state::{self, DirState};
use crate::contract::{HookEvent, Host, Reply};
use std::path::Path;

/// Read-only delivery for a visitor cross-directory write: report active
/// notes directly hung on `changed` files when the host can carry `Context`,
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
    let workdir = Path::new(&state.dir);
    let check_exists = workdir.is_dir();
    let mut matched: Vec<(&Note, Vec<String>, &'static str)> = Vec::new();
    let mut peer_hits: Vec<(usize, Vec<String>)> = Vec::new();
    for (idx, w) in state.inbox.notes.iter().enumerate() {
        if w.finished()
            || w.read_clears
            || w.is_waking(at)
            || super::outcome::is_suppressed_by_main_conflict(state, w)
            || (state.awaits(w) && state.is_unconfirmed(w, wait(), at))
        {
            continue;
        }
        let hit: Vec<String> = w
            .paths
            .iter()
            .filter(|target| {
                changed.iter().any(|f| path_matches(f, target))
                    && !w.told.contains(target)
                    && (!w.prunes_missing_paths()
                        || !check_exists
                        || std::fs::symlink_metadata(workdir.join(target)).is_ok())
            })
            .cloned()
            .collect();
        if !hit.is_empty() {
            if peer::is_peer_note(w) {
                peer_hits.push((idx, hit));
            } else {
                matched.push((w, hit, stale_suffix(state, w)));
            }
        }
    }
    let mut message = compose(
        matched
            .iter()
            .map(|(w, files, suffix)| (*w, files.as_slice(), *suffix)),
    );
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

/// Unified delivery for one-shot core notes (`main_warnings`) on `Visitor` and
/// `OutsideMainWrite` calls: renders through `Note` + `compose` immediately when
/// `host` can carry `Context`, otherwise persists them as unattached `Note`s in
/// `origin_place`'s `inbox.notes` so `agent` hears them on its next hook that
/// can carry `Context` (e.g. `agy` `BeforeModel` / `TurnStart`).
pub fn deliver_notes(
    host: &dyn Host,
    event: &HookEvent,
    reply: Reply,
    origin_place: Option<&Place>,
    agent: &str,
    notes: &[String],
) -> Reply {
    if notes.is_empty() {
        return reply;
    }
    if host.can_reply(
        event,
        &Reply::Context {
            text: String::new(),
        },
    ) {
        let items: Vec<Note> = notes
            .iter()
            .enumerate()
            .map(|(i, text)| Note::new(CORE, &format!("note:{i}"), false, Vec::new(), text.clone()))
            .collect();
        let formatted = compose(items.iter().map(|w| (w, [].as_slice(), ""))).text();
        return match reply {
            Reply::Nothing => Reply::Context { text: formatted },
            Reply::Context { mut text } => {
                text.push('\n');
                text.push_str(&formatted);
                Reply::Context { text }
            }
            other => other,
        };
    }
    if let Some(origin) = origin_place {
        let dir = origin.root.to_string_lossy().into_owned();
        if let Ok(mut locked) = state::lock_light(&origin.data(), &dir)
            && locked.state.session.ended.is_none()
        {
            for note in notes {
                locked.state.queue_unattached_note(agent, note.clone());
            }
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
            }
        }
    }
    reply
}
