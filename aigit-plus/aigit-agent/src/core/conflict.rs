//! Conflicts: who is told, and how.
//!
//! - With main: a todo hung on the files in conflict, asking for a merge of
//!   main: said when the agent first changes each of them, and handed over
//!   at the end of the turn while the conflict is still there (`turn.rs`).
//!   Landing moments while it is there do not land and are counted; the
//!   third time an alarm. More files in conflict make it a new conflict,
//!   counted and said from the start.
//! - With another change not landed yet: a note hung on the files both
//!   change. Within a center tell the later starter, across centers use the
//!   same stable ordering of change IDs on both sides.

use super::delivery::note::{CORE, Note, PerFile};
use super::peer::{self, InspectResult, PeerMeta};
use super::place::Place;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{DirState, MainConflict};
use super::texts;
use aigit_plugin_kit::center::Client;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
        super::landing::withdraw_conflict_land_failed(state);
        return;
    }
    let text = texts::main_conflict(&paths);
    let first = Note::new(
        state.responsible(&paths),
        CORE,
        FIRST,
        true,
        paths.clone(),
        text,
    );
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
pub fn at_turn_end(state: &mut DirState, mine: impl Fn(&Note) -> bool) {
    if state.repo.main_conflict.is_none() {
        return;
    }
    let first_waits = state
        .note(CORE, FIRST)
        .is_some_and(|w| !w.finished() && mine(w));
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
    let note = Note::new(
        state.responsible(&conflict.paths),
        CORE,
        AGAIN,
        true,
        Vec::new(),
        text,
    );
    state.put(note, false);
}

/// A landing moment while there is a conflict with main: no landing; count it
/// on `repo.main_conflict` (the `conflict` alarm is computed dynamically once
/// `count >= 3`). Returns whether landing is blocked.
pub fn blocked(state: &mut DirState) -> bool {
    let Some(conflict) = state.repo.main_conflict.as_mut() else {
        return false;
    };
    conflict.count = conflict.count.saturating_add(1);
    state.repo.blocked = state.repo.blocked.saturating_add(1);
    true
}

/// The agent changed `files`: for each other change it conflicts with on
/// one of them, a note on all the files they share, if this change started
/// later and the peer's commits are not already contained in our `HEAD`.
/// Notes on conflicts that went away (or became contained) are taken back.
pub fn peers(
    state: &mut DirState,
    place: &Place,
    aigit: &Client,
    snap: &Snapshot,
    files: &[String],
) {
    let visible_peers = &snap.peers;
    let Some(own) = snap.change.clone() else {
        state.inbox.notes.retain(|w| !peer::is_peer_note(w));
        return;
    };
    if visible_peers.is_empty() {
        state.inbox.notes.retain(|w| !peer::is_peer_note(w));
        return;
    }

    if let Some(seq) = snap.change_opened_seq {
        cache_opened(state, &own, seq);
    }
    for p in visible_peers {
        if let Some(seq) = p.opened_seq {
            cache_opened(state, &p.with, seq);
        }
    }

    let query_ids = peer_query_ids(state, &own, visible_peers, files);
    let mut by_id: HashMap<String, Value> = HashMap::new();
    if !query_ids.is_empty() {
        match fetch_changes_batch(state, aigit, &query_ids) {
            Ok(found) => by_id = found,
            Err(e) => aigit_plugin_kit::warn!(
                code = e.code,
                "aigit-agent: 没能查询对方改动（{}）：{}",
                e.code,
                e.message
            ),
        }
    }

    let my_head = snap
        .head
        .clone()
        .or_else(|| state.repo.head.clone())
        .or_else(|| place.head_fast());
    let at = now();
    let mut alarm_after: Option<u64> = None;
    let mut keep: BTreeSet<String> = BTreeSet::new();
    let mut active_notes: Vec<(String, Vec<String>, PeerMeta)> = Vec::new();
    for p in visible_peers {
        let key = peer::key_for(&p.with);
        let existing = state.note(CORE, &key).is_some();
        let touched = p.paths.iter().any(|path| files.contains(path));
        let peer = by_id.get(&p.with);
        let remote = peer
            .and_then(|ch| ch["dir"]["machine"].as_str())
            .zip(snap.machine.as_deref())
            .is_some_and(|(other, local)| !other.is_empty() && other != local);
        if !existing && (!touched || !notify_side(state, &own, &p.with, remote)) {
            continue;
        }
        if let InspectResult::Visible(meta) = peer::inspect(
            place,
            my_head.as_deref(),
            &p.with,
            peer,
            at,
            &mut alarm_after,
        ) {
            let mut paths = p.paths.clone();
            paths.sort();
            paths.dedup();
            keep.insert(key.clone());
            active_notes.push((key, paths, meta));
        }
    }

    state
        .inbox
        .notes
        .retain(|w| !peer::is_peer_note(w) || keep.contains(&w.key));
    put_peer_notes(state, active_notes);
}

fn peer_query_ids<'a>(
    state: &DirState,
    own: &'a str,
    visible_peers: &'a [super::snapshot::PeerConflict],
    files: &[String],
) -> Vec<&'a str> {
    let mut query_ids: Vec<&'a str> = Vec::new();
    let mut need_own = false;
    for p in visible_peers {
        let key = peer::key_for(&p.with);
        let existing = state.note(CORE, &key).is_some();
        let touched = p.paths.iter().any(|path| files.contains(path));
        if !existing && !touched {
            continue;
        }
        // A lower local opened_seq can just mean that the peer arrived
        // over the network. Query its directory before choosing a side.
        if !state.repo.opened.contains_key(own) {
            need_own = true;
        }
        if !query_ids.contains(&p.with.as_str()) {
            query_ids.push(&p.with);
        }
    }
    if need_own && !query_ids.contains(&own) {
        query_ids.push(own);
    }
    query_ids
}

fn put_peer_notes(state: &mut DirState, active_notes: Vec<(String, Vec<String>, PeerMeta)>) {
    if active_notes.is_empty() {
        return;
    }
    let all_dirs = peer::collect_dirs(&state.dir, active_notes.iter().map(|(_, _, m)| m));
    let notes_to_put: Vec<Note> = active_notes
        .iter()
        .map(|(key, paths, meta)| {
            let template = texts::peer_group_template(&[meta], &all_dirs);
            let text = texts::fill_at(&template, paths, &BTreeMap::new());
            let mut note = Note::new(
                state.responsible(paths),
                CORE,
                key,
                false,
                paths.clone(),
                text,
            );
            note.keep = true;
            note.peer = Some(meta.clone());
            note.per_file = Some(PerFile {
                template,
                spots: BTreeMap::new(),
                hunks: BTreeMap::new(),
            });
            note
        })
        .collect();
    for note in notes_to_put {
        state.put(note, true);
    }
}

/// Local event sequences only order work started at the same center.
/// A remote change can arrive as its latest version, with no first version.
fn notify_side(state: &DirState, own: &str, other: &str, remote: bool) -> bool {
    if remote {
        return own > other;
    }
    match (state.repo.opened.get(own), state.repo.opened.get(other)) {
        (Some(a), Some(b)) => a > b,
        _ => true,
    }
}

fn fetch_changes_batch(
    state: &mut DirState,
    aigit: &Client,
    ids: &[&str],
) -> aigit_plugin_kit::Result<HashMap<String, Value>> {
    let out = aigit.changes(ids, false)?;
    let mut found = HashMap::new();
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
        found.insert(id.to_string(), item.clone());
    }
    Ok(found)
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
