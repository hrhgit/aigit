//! Main brought into the directory: a note hung on files the current session
//! had already read or written before the new main arrived, whose content in
//! the directory then changed; said when the agent edits one of them without
//! re-reading it first, and cleared silently when the agent reads the file.

use super::brought::brought_for;
use super::look::Look;
use super::place::Place;
use super::record::diff;
use super::run::git;
use super::state::DirState;
use super::word::{CORE, PerFile, Word};
use super::words;
use std::collections::{BTreeMap, HashMap};

pub const CAUGHT_UP: &str = "caught-up";

/// Only files the agent had already seen before this main arrived and whose
/// content in the directory changed (excluding the agent's own work via
/// `brought.rs`): files that already had main's new content when the agent
/// first read them are never reported. Stretches not yet said all go into one
/// note: files left from the last one, and the new (where in a file is the
/// newest stretch's, when both have it).
pub fn caught_up(state: &mut DirState, place: &Place, look: &Look) {
    if state.session.ended.is_some() {
        state.withdraw(CORE, CAUGHT_UP);
        return;
    }
    // Skip computing new caught-up notes while the session is idle with no
    // open change (e.g. finished worktrees on hosts without SessionEnd). Keep
    // `caught_told` untouched so a resumed turn in the same session still sees
    // what changed in files it previously read.
    if state.session.idle.is_some() && look.change.is_none() {
        return;
    }
    let (Some(from), Some(base)) = (look.caught_up_from.clone(), look.base.clone()) else {
        state.repo.caught_told = None;
        return;
    };
    let start = match &state.repo.caught_told {
        Some((told_from, told_to)) if *told_from == from => told_to.clone(),
        _ => from.clone(),
    };
    if start == base {
        return;
    }
    if state.session.seen.is_empty() {
        state.repo.caught_told = Some((from, base));
        return;
    }
    let candidates: Vec<String> = diff(place, &start, &base)
        .into_iter()
        .filter(|p| state.session.seen.contains_key(p))
        .collect();
    if candidates.is_empty() {
        state.repo.caught_told = Some((from, base));
        return;
    }
    let groups = group_by_start(place, state, &start, &base, candidates);
    if groups.is_empty() {
        state.repo.caught_told = Some((from, base));
        return;
    }
    // A version git no longer has: compared with main as it was.
    let before = state.repo.recorded.clone().filter(|v| {
        git(
            &place.root,
            &["rev-parse", "--verify", "-q", &format!("{v}^{{commit}}")],
        )
        .is_ok()
    });
    let mut spots = BTreeMap::new();
    for (eff_start, paths) in groups {
        let group_before = before.as_deref().filter(|v| {
            eff_start == start
                || git(&place.root, &["merge-base", "--is-ancestor", &eff_start, v]).is_ok()
        });
        for (path, spot) in brought_for(place, &eff_start, group_before, &base, &paths) {
            spots.insert(path, spot);
        }
    }
    state.repo.caught_told = Some((from, base));
    if spots.is_empty() {
        return;
    }
    if let Some(old) = state.word(CORE, CAUGHT_UP) {
        let old_spots = old.per_file.as_ref().map(|pf| &pf.spots);
        for p in old.paths.iter().filter(|p| !old.told.contains(p)) {
            let spot = old_spots
                .and_then(|m| m.get(p))
                .cloned()
                .unwrap_or_default();
            spots.entry(p.clone()).or_insert(spot);
        }
    }
    let files: Vec<String> = spots.keys().cloned().collect();
    state.withdraw(CORE, CAUGHT_UP);
    let text = words::caught_up(&files, &spots);
    let mut word = Word::new(CORE, CAUGHT_UP, false, files, text);
    word.read_clears = true;
    word.per_file = Some(PerFile {
        template: words::CAUGHT_UP_TEMPLATE.into(),
        spots,
    });
    state.put(word, false);
}

/// Group seen candidate files by the earliest relevant main commit after the
/// agent last saw each file; files seen at or after `base` are omitted.
fn group_by_start(
    place: &Place,
    state: &DirState,
    start: &str,
    base: &str,
    candidates: Vec<String>,
) -> BTreeMap<String, Vec<String>> {
    let mut base_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut newer_cache: HashMap<String, bool> = HashMap::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in candidates {
        let Some(seen_head) = state.session.seen.get(&path) else {
            continue;
        };
        if seen_head == base {
            continue;
        }
        let seen_base = if seen_head == start {
            Some(start.to_string())
        } else {
            base_cache
                .entry(seen_head.clone())
                .or_insert_with(|| git(&place.root, &["merge-base", seen_head, base]).ok())
                .clone()
        };
        let Some(seen_base) = seen_base else {
            continue;
        };
        if seen_base == base {
            continue;
        }
        let eff_start = if seen_base == start {
            start.to_string()
        } else {
            let newer = *newer_cache.entry(seen_base.clone()).or_insert_with(|| {
                git(
                    &place.root,
                    &["merge-base", "--is-ancestor", start, &seen_base],
                )
                .is_ok()
            });
            if newer { seen_base } else { start.to_string() }
        };
        groups.entry(eff_start).or_default().push(path);
    }
    groups
}
