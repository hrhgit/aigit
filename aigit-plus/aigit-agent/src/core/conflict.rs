//! Conflicts: who is told, and how.
//!
//! - With main: a todo hung on the files in conflict, asking for a merge of
//!   main: said when the agent first changes each of them, and handed over
//!   at the end of the turn while the conflict is still there (`turn.rs`).
//!   Landing moments while it is there do not land and are counted; the
//!   third time an alarm. More files in conflict make it a new conflict,
//!   counted and said from the start.
//! - With another change not landed yet: a note hung on the files both
//!   change, only for the side that started later.

use super::look::Look;
use super::run::{Aigit, now};
use super::state::{DirState, MainConflict};
use super::word::{CORE, MAIN, Word};
use super::words;

pub const FIRST: &str = "main-conflict";
pub const AGAIN: &str = "main-conflict-again";

/// Bring the remembered conflict with main up to date with `look`.
pub fn track_main(state: &mut DirState, look: &Look) {
    track_main_paths(state, look.main_conflict.clone());
}

/// Bring the remembered conflict with main up to date with `paths` (empty
/// clears the conflict and its alarm).
pub fn track_main_paths(state: &mut DirState, mut paths: Vec<String>) {
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        state.repo.main_conflict = None;
        state.clear_alarm("conflict");
        state.withdraw(CORE, FIRST);
        state.withdraw(CORE, AGAIN);
        return;
    }
    let text = words::main_conflict(&paths);
    let first = Word::new(CORE, FIRST, true, paths.clone(), text);
    match &mut state.repo.main_conflict {
        // The same conflict, maybe with fewer files: what is held names the
        // files as they are now; what was said of them stays said.
        Some(known) if paths.iter().all(|p| known.paths.contains(p)) => {
            known.paths = paths;
            if state.word(CORE, FIRST).is_some() {
                state.put(first, true);
            }
            if state.word(CORE, AGAIN).is_some() {
                again(state);
            }
        }
        _ => {
            state.repo.main_conflict = Some(MainConflict {
                paths,
                since: now(),
                ..MainConflict::default()
            });
            state.clear_alarm("conflict");
            state.withdraw(CORE, AGAIN);
            state.withdraw(CORE, FIRST);
            state.put(first, false);
        }
    }
}

/// The end of a turn with the conflict still there: ask for the merge, unless
/// the first word, not said yet and deliverable to this turn's owner (`mine`),
/// asks for it already.
pub fn at_turn_end(state: &mut DirState, mine: impl Fn(Option<&str>) -> bool) {
    if state.repo.main_conflict.is_none() {
        return;
    }
    let first_waits = state
        .word(CORE, FIRST)
        .is_some_and(|w| w.said.is_none() && mine(w.owner.as_deref()));
    if !first_waits {
        again(state);
    }
}

/// The reminder: a todo with no files, for the end of the turn.
fn again(state: &mut DirState) {
    let Some(conflict) = &state.repo.main_conflict else {
        return;
    };
    let text = words::main_conflict_again(&conflict.paths);
    let mut word = Word::new(CORE, AGAIN, true, Vec::new(), text);
    word.owner = Some(MAIN.into());
    state.put(word, false);
}

/// A landing moment while there is a conflict with main: no landing; count
/// it, nothing is said. Returns whether landing is blocked.
pub fn blocked(state: &mut DirState) -> bool {
    let Some(conflict) = state.repo.main_conflict.as_mut() else {
        return false;
    };
    conflict.count += 1;
    let (paths, count) = (conflict.paths.clone(), conflict.count);
    state.repo.blocked += 1;
    if count >= 3 {
        state.raise("conflict", words::alarm_conflict(&paths, count));
    }
    true
}

/// The agent changed `files`: for each other change it conflicts with on
/// one of them, a note on all the files they share, if this change started
/// later. Notes on conflicts that went away are taken back.
pub fn peers(state: &mut DirState, aigit: &Aigit, look: &Look, files: &[String]) {
    let keep: Vec<String> = look
        .peers
        .iter()
        .map(|(w, _)| format!("peer:{w}"))
        .collect();
    state
        .inbox
        .words
        .retain(|w| w.from != CORE || !w.key.starts_with("peer:") || keep.contains(&w.key));
    let Some(own) = look.change.clone() else {
        return;
    };
    for (with, paths) in &look.peers {
        let key = format!("peer:{with}");
        let mut paths = paths.clone();
        paths.sort();
        let held = state.word(CORE, &key).is_some();
        if !held
            && (!paths.iter().any(|p| files.contains(p))
                || !started_later(state, aigit, &own, with))
        {
            continue;
        }
        let mut word = Word::new(CORE, &key, false, paths.clone(), words::peer(&paths));
        word.keep = true;
        state.put(word, true);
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
    if let Some(seq) = state.repo.opened.get(change) {
        return Some(*seq);
    }
    let out = aigit
        .json(&["events", "--change", change, "--since", "0", "--limit", "1"])
        .ok()?;
    let first = out["events"].as_array()?.first()?;
    let seq = (first["kind"] == "opened").then(|| first["seq"].as_i64())??;
    while state.repo.opened.len() >= 64 {
        let Some(oldest) = state
            .repo
            .opened
            .iter()
            .min_by_key(|(_, seq)| **seq)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        state.repo.opened.remove(&oldest);
    }
    state.repo.opened.insert(change.to_string(), seq);
    Some(seq)
}
