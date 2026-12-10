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

use super::note::{CORE, MAIN, Note, PerFile};
use super::place;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{DirState, MainConflict};
use super::texts;
use aigit_plugin_kit::aigit::parse_change_dir;
use aigit_plugin_kit::center::Client;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const FIRST: &str = "main-conflict";
pub const AGAIN: &str = "main-conflict-again";

/// Bring the remembered conflict with main up to date with `snap`.
pub fn track_main(state: &mut DirState, snap: &Snapshot) {
    track_main_paths(state, snap.main_conflict.clone());
}

/// Bring the remembered conflict with main up to date with `paths` (empty
/// clears the conflict and its alarm).
pub fn track_main_paths(state: &mut DirState, mut paths: Vec<String>) {
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        state.repo.main_conflict = None;
        state.withdraw(CORE, FIRST);
        state.withdraw(CORE, AGAIN);
        return;
    }
    let text = texts::main_conflict(&paths);
    let mut first = Note::new(CORE, FIRST, true, paths.clone(), text);
    // Keep `main-conflict` after delivery so its `blocked` count stays available
    // for dynamically computing the `conflict` alarm until the conflict clears.
    first.keep = true;
    match &mut state.repo.main_conflict {
        // The same conflict, maybe with fewer files: undelivered notes name the
        // files as they are now; what was delivered of them stays delivered.
        Some(known) if paths.iter().all(|p| known.paths.contains(p)) => {
            known.paths = paths;
            if state.note(CORE, FIRST).is_some() {
                state.put(first, true);
            }
            if state.note(CORE, AGAIN).is_some() {
                again(state);
            }
        }
        _ => {
            state.repo.main_conflict = Some(MainConflict {
                paths,
                since: now(),
                ..MainConflict::default()
            });
            state.withdraw(CORE, AGAIN);
            state.withdraw(CORE, FIRST);
            state.put(first, false);
        }
    }
}

/// The end of a turn with the conflict still there: ask for the merge, unless
/// the first note, not delivered yet and deliverable to this turn's owner (`mine`),
/// asks for it already.
pub fn at_turn_end(state: &mut DirState, mine: impl Fn(Option<&str>) -> bool) {
    if state.repo.main_conflict.is_none() {
        return;
    }
    let first_waits = state
        .note(CORE, FIRST)
        .is_some_and(|w| !w.finished() && mine(w.owner.as_deref()));
    if !first_waits {
        again(state);
    }
}

/// The reminder: a todo with no files, for the end of the turn.
fn again(state: &mut DirState) {
    let Some(conflict) = &state.repo.main_conflict else {
        return;
    };
    let text = texts::main_conflict_again(&conflict.paths);
    let mut note = Note::new(CORE, AGAIN, true, Vec::new(), text);
    note.owner = Some(MAIN.into());
    state.put(note, false);
}

/// A landing moment while there is a conflict with main: no landing; count
/// it on the `main-conflict` note (the `conflict` alarm is computed dynamically
/// once `blocked >= 3`). Returns whether landing is blocked.
pub fn blocked(state: &mut DirState) -> bool {
    let Some(conflict) = state.repo.main_conflict.as_mut() else {
        return false;
    };
    conflict.count += 1;
    let count = conflict.count;
    state.repo.blocked += 1;
    if let Some(i) = state.find(CORE, FIRST) {
        state.inbox.notes[i].blocked = state.inbox.notes[i].blocked.saturating_add(1).max(count);
    }
    true
}

/// The agent changed `files`: for each other change it conflicts with on
/// one of them, a note on all the files they share, if this change started
/// later. Notes on conflicts that went away are taken back.
pub fn peers(state: &mut DirState, aigit: &Client, snap: &Snapshot, files: &[String]) {
    let mut same_dir_peers: BTreeSet<String> = state
        .landing
        .reverted
        .iter()
        .map(|r| r.change.clone())
        .collect();
    if let Some(own) = snap.change.as_deref()
        && !snap.peers.is_empty()
    {
        if let Some(seq) = snap.change_opened_seq {
            cache_opened(state, own, seq);
        }
        for peer in &snap.peers {
            if let Some(seq) = peer.opened_seq {
                cache_opened(state, &peer.with, seq);
            }
        }
        // One batched `changes` query resolves both `dir` (to suppress peers that
        // belong to this directory itself, e.g. a reverted old change) and any
        // uncached `opened_seq`. Runs only when `snap.peers` is non-empty.
        let mut query_ids: Vec<&str> = Vec::new();
        if !state.repo.opened.contains_key(own) {
            query_ids.push(own);
        }
        for peer in &snap.peers {
            if !same_dir_peers.contains(&peer.with) && !query_ids.contains(&peer.with.as_str()) {
                query_ids.push(&peer.with);
            }
        }
        if !query_ids.is_empty()
            && let Err(e) = fetch_peer_info_batch(state, aigit, &query_ids, &mut same_dir_peers)
        {
            eprintln!("aigit-agent: 没能查询改动信息（{}）：{}", e.code, e.message);
        }
    }
    let visible_peers: Vec<_> = snap
        .peers
        .iter()
        .filter(|p| !same_dir_peers.contains(&p.with))
        .collect();
    let keep: Vec<String> = visible_peers
        .iter()
        .map(|p| format!("peer:{}", p.with))
        .collect();
    state
        .inbox
        .notes
        .retain(|w| w.from != CORE || !w.key.starts_with("peer:") || keep.contains(&w.key));
    let Some(own) = snap.change.clone() else {
        return;
    };
    for peer in visible_peers {
        let key = format!("peer:{}", peer.with);
        let mut paths = peer.paths.clone();
        paths.sort();
        let existing = state.note(CORE, &key).is_some();
        if !existing
            && (!paths.iter().any(|p| files.contains(p)) || !started_later(state, &own, &peer.with))
        {
            continue;
        }
        let mut note = Note::new(CORE, &key, false, paths.clone(), texts::peer(&paths));
        note.keep = true;
        note.per_file = Some(PerFile {
            template: texts::PEER_TEMPLATE.into(),
            spots: BTreeMap::new(),
            hunks: BTreeMap::new(),
        });
        state.put(note, true);
    }
}

/// This change started after the other one. Unknown order: say it did, so
/// that someone is told.
fn started_later(state: &DirState, own: &str, other: &str) -> bool {
    match (state.repo.opened.get(own), state.repo.opened.get(other)) {
        (Some(a), Some(b)) => a > b,
        _ => true,
    }
}

fn fetch_peer_info_batch(
    state: &mut DirState,
    aigit: &Client,
    ids: &[&str],
    same_dir_peers: &mut BTreeSet<String>,
) -> aigit_plugin_kit::Result<()> {
    let out = aigit.changes(ids, false)?;
    for item in out["changes"].as_array().into_iter().flatten() {
        if item["ok"] != true {
            continue;
        }
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        if let Some(seq) = item["opened_seq"].as_i64() {
            cache_opened(state, id, seq);
        }
        if let Ok(path) = parse_change_dir(&item["dir"])
            && place::same_dir(Path::new(&path), Path::new(&state.dir))
        {
            same_dir_peers.insert(id.to_string());
        }
    }
    Ok(())
}

fn cache_opened(state: &mut DirState, change: &str, seq: i64) {
    if state.repo.opened.contains_key(change) {
        return;
    }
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
}
