//! Conflicts: who is told, and how.
//!
//! - With main: an interrupt when it first shows up, asking for a merge of
//!   main. At every landing moment while it is still there: no landing, a
//!   reminder, one more on the count; the third time an alarm. More files
//!   in conflict make it a new conflict, counted from the start.
//! - With another change not landed yet: only a note, only when the agent
//!   writes one of the files, and only to the side that started later.
//! - Before a file in conflict with main is edited: refused once.

use super::look::Look;
use super::run::{Aigit, now};
use super::state::{DirState, MainConflict, PeerTold};
use super::words;

const FIRST: &str = "main-conflict";
const AGAIN: &str = "main-conflict-again";

/// Bring the remembered conflict with main up to date with `look`.
pub fn track_main(state: &mut DirState, look: &Look) {
    let paths = look.main_conflict.clone();
    if paths.is_empty() {
        state.main_conflict = None;
        state.clear_alarm("conflict");
        state.unsay(FIRST);
        state.unsay(AGAIN);
        return;
    }
    match &mut state.main_conflict {
        // The same conflict, maybe with fewer files.
        Some(known) if paths.iter().all(|p| known.paths.contains(p)) => {
            known.paths = paths.clone();
            known.denied.retain(|p| paths.contains(p));
        }
        _ => {
            state.main_conflict = Some(MainConflict {
                paths: paths.clone(),
                since: now(),
                ..MainConflict::default()
            });
            state.clear_alarm("conflict");
            state.unsay(AGAIN);
            state.say(FIRST, true, words::main_conflict(&paths));
        }
    }
    // What waits to be said names the files as they are now.
    if state.said.iter().any(|s| s.key == FIRST) {
        state.say(FIRST, true, words::main_conflict(&paths));
    }
    if state.said.iter().any(|s| s.key == AGAIN) {
        state.say(AGAIN, true, words::main_conflict_again(&paths));
    }
}

/// A landing moment while there is a conflict with main: no landing; remind
/// and count. Returns whether landing is blocked.
pub fn blocked(state: &mut DirState) -> bool {
    let Some(conflict) = state.main_conflict.as_mut() else {
        return false;
    };
    conflict.count += 1;
    let (paths, count) = (conflict.paths.clone(), conflict.count);
    state.blocked += 1;
    // Not said yet that it is there: saying that is the reminder.
    if !state.said.iter().any(|s| s.key == FIRST) {
        state.say(AGAIN, true, words::main_conflict_again(&paths));
    }
    if count >= 3 {
        state.raise("conflict", words::alarm_conflict(&paths, count));
    }
    true
}

/// Before writing `writes`: refuse once if one of them is in conflict with
/// main and its editing has not been refused yet. The refusal says what the
/// first interrupt would have said.
pub fn deny(state: &mut DirState, writes: &[String]) -> Option<String> {
    let conflict = state.main_conflict.as_mut()?;
    let hit: Vec<String> = writes
        .iter()
        .filter(|w| conflict.paths.contains(w) && !conflict.denied.contains(w))
        .cloned()
        .collect();
    if hit.is_empty() {
        return None;
    }
    conflict.denied.extend(hit.iter().cloned());
    state.unsay(FIRST);
    Some(words::deny(&hit))
}

/// The agent writes (or is about to write) `writes`: a note for each other
/// change it conflicts with on those files, if this change started later
/// and the files have not been mentioned.
pub fn peers(state: &mut DirState, aigit: &Aigit, look: &Look, writes: &[String]) {
    state
        .peers_told
        .retain(|told| look.peers.iter().any(|(with, _)| *with == told.with));
    let keep: Vec<String> = look
        .peers
        .iter()
        .map(|(w, _)| format!("peer:{w}"))
        .collect();
    state
        .said
        .retain(|s| !s.key.starts_with("peer:") || keep.contains(&s.key));
    let Some(own) = look.change.clone() else {
        return;
    };
    for (with, paths) in &look.peers {
        let told: Vec<String> = state
            .peers_told
            .iter()
            .find(|t| t.with == *with)
            .map(|t| t.paths.clone())
            .unwrap_or_default();
        let hit: Vec<String> = paths
            .iter()
            .filter(|p| writes.contains(p) && !told.contains(p))
            .cloned()
            .collect();
        if hit.is_empty() || !started_later(state, aigit, &own, with) {
            continue;
        }
        let mut all = told;
        all.extend(hit);
        all.sort();
        state.peers_told.retain(|t| t.with != *with);
        state.peers_told.push(PeerTold {
            with: with.clone(),
            paths: all.clone(),
        });
        state.say(&format!("peer:{with}"), false, words::peer(&all));
    }
}

/// This change started after the other one. Unknown order: say it did, so
/// that someone is told.
fn started_later(state: &mut DirState, aigit: &Aigit, own: &str, other: &str) -> bool {
    match (opened(state, aigit, own), opened(state, aigit, other)) {
        (Some(a), Some(b)) => a > b,
        _ => true,
    }
}

/// The number of a change's `opened` event: the order changes started in.
fn opened(state: &mut DirState, aigit: &Aigit, change: &str) -> Option<i64> {
    if let Some(seq) = state.opened.get(change) {
        return Some(*seq);
    }
    let out = aigit
        .json(&["events", "--change", change, "--since", "0", "--limit", "1"])
        .ok()?;
    let first = out["events"].as_array()?.first()?;
    let seq = (first["kind"] == "opened").then(|| first["seq"].as_i64())??;
    if state.opened.len() > 64 {
        state.opened.clear();
    }
    state.opened.insert(change.to_string(), seq);
    Some(seq)
}
