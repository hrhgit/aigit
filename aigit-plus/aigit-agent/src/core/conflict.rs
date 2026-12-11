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
            Err(e) => eprintln!("aigit-agent: 没能查询对方改动（{}）：{}", e.code, e.message),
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
        let key = format!("{}{}", peer::KEY_PREFIX, p.with);
        let existing = state.note(CORE, &key).is_some();
        let touched = p.paths.iter().any(|path| files.contains(path));
        if !existing && (!touched || !started_later(state, &own, &p.with)) {
            continue;
        }
        if let InspectResult::Visible(meta) = peer::inspect(
            place,
            my_head.as_deref(),
            &p.with,
            by_id.get(&p.with),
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
        let key = format!("{}{}", peer::KEY_PREFIX, p.with);
        let existing = state.note(CORE, &key).is_some();
        let touched = p.paths.iter().any(|path| files.contains(path));
        if !existing && !touched {
            continue;
        }
        if !existing
            && state.repo.opened.contains_key(own)
            && state.repo.opened.contains_key(&p.with)
            && !started_later(state, own, &p.with)
        {
            continue;
        }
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
    let mut all_dirs_set: BTreeSet<String> = BTreeSet::new();
    if !state.dir.is_empty() {
        all_dirs_set.insert(state.dir.clone());
    }
    for (_, _, meta) in &active_notes {
        if let Some(d) = meta.dir.as_deref().filter(|d| !d.is_empty()) {
            all_dirs_set.insert(d.to_string());
        }
    }
    let all_dirs_owned: Vec<String> = all_dirs_set.into_iter().collect();
    let all_dirs: Vec<&str> = all_dirs_owned.iter().map(String::as_str).collect();

    for (key, paths, meta) in active_notes {
        let template = texts::peer_group_template(&[&meta], &all_dirs);
        let text = texts::fill_at(&template, &paths, &BTreeMap::new());
        let mut note = Note::new(CORE, &key, false, paths, text);
        note.keep = true;
        note.peer = Some(meta);
        note.per_file = Some(PerFile {
            template,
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
