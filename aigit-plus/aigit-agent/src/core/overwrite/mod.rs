//! A whole-file write that dropped main's new content the agent had not read.
//!
//! The write is never stopped. Its result says which lines were dropped and
//! whose they were; what is still missing from the real file when the turn
//! ends is handed over once more, and only once. Landing does not wait for it.

mod diff;

use super::caught_up;
use super::delivery::note::{Arrived, CORE, FileHunk, Note, RecipientSpec};
use super::origin::{self, Origin};
use super::place::Place;
use super::state::{DirState, Session};
use super::texts;
use crate::contract::Tool;
pub(super) use diff::{Lost, edits_in};
use serde::{Deserialize, Serialize};

const FIRST: &str = "overwrote";
const AGAIN: &str = "overwrote-again";

/// One file whose unread content from main a whole-file write dropped.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Overwrite {
    pub(super) agent: String,
    path: String,
    arrived: Arrived,
    /// The stretches the agent had not read (empty: the whole file).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unread: Vec<FileHunk>,
    /// The landings on main that brought the dropped lines.
    pub(super) by: Vec<Origin>,
    /// The turn-end reminder has been hung for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    asked: bool,
}

fn key(kind: &str, agent: &str) -> String {
    format!("{kind}:{agent}")
}

pub(super) fn is_first(note: &Note) -> bool {
    note.from == CORE
        && note
            .key
            .strip_prefix(FIRST)
            .is_some_and(|k| k.starts_with(':'))
}

/// The landings behind the files `note` names, for its background details.
pub(super) fn sources(state: &DirState, note: &Note) -> Vec<Origin> {
    let mut found: Vec<Origin> = Vec::new();
    for w in &state.session.overwrites {
        if note.key == key(FIRST, &w.agent) && note.paths.contains(&w.path) {
            for origin in &w.by {
                if !found.iter().any(|o| o.id == origin.id) {
                    found.push(origin.clone());
                }
            }
        }
    }
    found
}

/// After a whole-file write, before anything else moves the files: replace
/// the plain caught-up words for the files written with what was dropped.
/// Nothing dropped, nothing said.
pub(super) fn observe(
    state: &mut DirState,
    place: &Place,
    agent: &str,
    tool: &Tool,
    files: &[String],
) {
    let written: Vec<String> = tool
        .whole_file_writes
        .iter()
        .filter_map(|path| place.relative(path))
        .filter(|path| files.contains(path))
        .collect();
    if written.is_empty() {
        return;
    }
    let mut dropped = Vec::new();
    for (path, arrived, unread) in caught_up::unread(state, agent, &written) {
        match diff::lost(place, &path, &arrived, &unread) {
            // The caught-up note still says main changed the file.
            Err(e) => aigit_plugin_kit::warn!("aigit-agent: 算不出 {path} 盖掉了什么：{e}"),
            Ok(lost) => {
                caught_up::settle_path(state, agent, &path);
                if let Some(lost) = lost {
                    let by = origin::behind(place, &arrived, &path, &lost);
                    dropped.push((
                        texts::overwrote(&path, &lost, &commits(&by, &arrived), &arrived.main),
                        Overwrite {
                            agent: agent.to_owned(),
                            path,
                            arrived,
                            unread,
                            by,
                            asked: false,
                        },
                    ));
                }
            }
        }
    }
    if dropped.is_empty() {
        return;
    }
    let first = key(FIRST, agent);
    // Parallel writes before the host can carry words share one note.
    let (mut paths, mut said) = state
        .note(CORE, &first)
        .filter(|note| !note.finished())
        .map(|note| (note.paths.clone(), vec![note.text.clone()]))
        .unwrap_or_default();
    for (text, overwrite) in dropped {
        paths.push(overwrite.path.clone());
        said.push(text);
        state.session.overwrites.push(overwrite);
    }
    hang(state, agent, first, false, paths, said.join("\n"));
}

/// The end of a turn: what is still missing is asked for once.
pub(super) fn at_turn_end(state: &mut DirState, place: &Place, agent: &str) {
    if state.session.overwrites.iter().any(|w| w.agent == agent) {
        state.withdraw(CORE, &key(FIRST, agent));
        ask(state, place, agent, true);
    }
}

/// Reminders still waiting to be handed over follow the files as they are now.
pub(super) fn refresh(state: &mut DirState, place: &Place) {
    let mut agents: Vec<String> = state
        .session
        .overwrites
        .iter()
        .filter(|w| w.asked)
        .map(|w| w.agent.clone())
        .collect();
    agents.sort();
    agents.dedup();
    for agent in agents {
        ask(state, place, &agent, false);
    }
}

/// Hang, update or take back `agent`'s reminder from the real files. `new`
/// also takes in the overwrites it does not name yet.
fn ask(state: &mut DirState, place: &Place, agent: &str, new: bool) {
    let again = key(AGAIN, agent);
    let waiting = state
        .note(CORE, &again)
        .is_some_and(|note| !note.finished());
    let mut said = Vec::new();
    let all = std::mem::take(&mut state.session.overwrites);
    for mut w in all {
        if w.agent != agent || (!w.asked && !new) {
            state.session.overwrites.push(w);
            continue;
        }
        // Handed over already: only once.
        if w.asked && !waiting {
            continue;
        }
        let lost = match diff::lost(place, &w.path, &w.arrived, &w.unread) {
            Ok(None) => continue,
            Ok(Some(lost)) => lost,
            // Not checked is not "still there": ask, naming the whole file.
            Err(e) => {
                aigit_plugin_kit::warn!("aigit-agent: 没能核对 {}：{e}", w.path);
                Lost::default()
            }
        };
        // Some of it may be back: name only the landings behind the rest.
        w.by = origin::behind(place, &w.arrived, &w.path, &lost);
        said.push(texts::overwrote_again(
            &w.path,
            &lost,
            &commits(&w.by, &w.arrived),
            &w.arrived.main,
            &w.by.iter().filter_map(Origin::title).collect::<Vec<_>>(),
        ));
        w.asked = true;
        state.session.overwrites.push(w);
    }
    if said.is_empty() {
        state.withdraw(CORE, &again);
    } else {
        hang(state, agent, again, true, Vec::new(), said.join("\n"));
    }
}

fn commits(by: &[Origin], arrived: &Arrived) -> Vec<String> {
    if by.is_empty() {
        vec![arrived.main.clone()]
    } else {
        by.iter().map(|o| o.id.clone()).collect()
    }
}

fn hang(
    state: &mut DirState,
    agent: &str,
    key: String,
    todo: bool,
    paths: Vec<String>,
    text: String,
) {
    let to = RecipientSpec::one(state.session.recipient(agent).unwrap_or(agent));
    let mut note = Note::new(to, CORE, &key, todo, paths, text);
    note.slot = Some(Session::actor_slot(agent));
    state.put(note, false);
}
