//! Main brought into the directory: a per-agent note hung on files that agent
//! had already read or written before the new main arrived, whose content in
//! the directory then changed; said when that agent edits one of them without
//! re-reading it first, and cleared silently when that agent reads the file
//! whole (S-04, S-13).

use super::brought::brought_for;
use super::config::Config;
use super::look::Look;
use super::place::Place;
use super::record::diff;
use super::run::{git, now};
use super::state::DirState;
use super::word::{CORE, MAIN, PerFile, Word};
use super::words;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const CAUGHT_UP: &str = "caught-up";
const SUB_PREFIX: &str = "caught-up:";

/// Word key for `agent`'s caught-up note (`"caught-up"` for main,
/// `"caught-up:<agent>"` for a subagent).
pub fn key_for(agent: &str) -> String {
    if agent == MAIN {
        CAUGHT_UP.to_string()
    } else {
        format!("{SUB_PREFIX}{agent}")
    }
}

/// Whether `key` is a caught-up note key (main or any subagent).
pub fn is_key(key: &str) -> bool {
    key == CAUGHT_UP || key.starts_with(SUB_PREFIX)
}

/// Withdraw all caught-up notes (main and subagents).
pub fn withdraw_all(state: &mut DirState) {
    state
        .inbox
        .words
        .retain(|w| !(w.from == CORE && is_key(&w.key)));
}

/// Only files an agent had already seen before this main arrived and whose
/// content in the directory changed (excluding the directory's own work via
/// `brought.rs`): files that already had main's new content when the agent
/// first read them are never reported. Stretches not yet said for that agent
/// merge into one note while preserving previously queued `due` files (S-13).
pub fn caught_up(state: &mut DirState, place: &Place, look: &Look) {
    if state.session.ended.is_some() {
        withdraw_all(state);
        return;
    }
    // Skip computing new caught-up notes while this directory is idle without
    // active work (exact same predicate used by `status` to hide dormant
    // `caught-up`). Keep `caught_told` untouched so a resumed turn still sees
    // what changed in files it previously read.
    let view = look.landing_view();
    if state.is_idle_without_work(Some(&view), now(), || Config::load_for(place).alarm_after) {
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
    if state.session.seen.values().all(BTreeMap::is_empty) {
        state.repo.caught_told = Some((from, base));
        return;
    }
    let changed = diff(place, &start, &base);
    if changed.is_empty() {
        state.repo.caught_told = Some((from, base));
        return;
    }
    let groups = collect_agent_groups(place, state, &start, &base, &changed);
    if groups.shared.is_empty() {
        state.repo.caught_told = Some((from, base));
        return;
    }
    let computed = compute_spots(place, state, &base, groups.shared);
    state.repo.caught_told = Some((from, base));
    for (agent, pairs) in groups.per_agent {
        let mut spots = BTreeMap::new();
        for (eff_start, path) in pairs {
            if let Some(spot) = computed.get(&(eff_start, path.clone())) {
                spots.insert(path, spot.clone());
            }
        }
        if !spots.is_empty() {
            upsert_agent_caught_up(state, &agent, spots);
        }
    }
}

struct AgentGroups {
    per_agent: BTreeMap<String, Vec<(String, String)>>,
    shared: BTreeMap<String, BTreeSet<String>>,
}

/// For each agent whose `seen` overlaps `changed`, resolve each path's
/// effective start commit (`eff_start`), sharing git merge-base caches across
/// all agents and deduplicating `(eff_start, path)` work into `shared`.
fn collect_agent_groups(
    place: &Place,
    state: &DirState,
    start: &str,
    base: &str,
    changed: &[String],
) -> AgentGroups {
    let mut base_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut newer_cache: HashMap<String, bool> = HashMap::new();
    let mut per_agent: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut shared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (agent, seen_map) in &state.session.seen {
        if seen_map.is_empty() {
            continue;
        }
        for path in changed {
            let Some(seen_head) = seen_map.get(path) else {
                continue;
            };
            let Some(eff_start) = resolve_eff_start(
                place,
                start,
                base,
                seen_head,
                &mut base_cache,
                &mut newer_cache,
            ) else {
                continue;
            };
            shared
                .entry(eff_start.clone())
                .or_default()
                .insert(path.clone());
            per_agent
                .entry(agent.clone())
                .or_default()
                .push((eff_start, path.clone()));
        }
    }
    AgentGroups { per_agent, shared }
}

/// Resolve the earliest main commit after `seen_head` still relevant to
/// `start..base`; returns `None` when `seen_head` is already at/after `base`.
fn resolve_eff_start(
    place: &Place,
    start: &str,
    base: &str,
    seen_head: &str,
    base_cache: &mut HashMap<String, Option<String>>,
    newer_cache: &mut HashMap<String, bool>,
) -> Option<String> {
    if seen_head == base {
        return None;
    }
    let seen_base = if seen_head == start {
        Some(start.to_string())
    } else {
        base_cache
            .entry(seen_head.to_string())
            .or_insert_with(|| git(&place.root, &["merge-base", seen_head, base]).ok())
            .clone()
    }?;
    if seen_base == base {
        return None;
    }
    if seen_base == start {
        return Some(start.to_string());
    }
    let newer = *newer_cache.entry(seen_base.clone()).or_insert_with(|| {
        git(
            &place.root,
            &["merge-base", "--is-ancestor", start, &seen_base],
        )
        .is_ok()
    });
    Some(if newer { seen_base } else { start.to_string() })
}

/// Compute changed-line spots per `(eff_start, path)`. Always verifies
/// `merge-base --is-ancestor <eff_start> <before>` for EVERY group (S-04) so a
/// stale `state.repo.recorded` from an earlier main never triggers false
/// `merge-tree` conflicts. When `before` is valid for a group and already has
/// the exact same tree as `base` (e.g. after catching up to this directory's
/// own landing), short-circuits without running `merge-tree`/`diff` (L-11).
fn compute_spots(
    place: &Place,
    state: &DirState,
    base: &str,
    shared_groups: BTreeMap<String, BTreeSet<String>>,
) -> HashMap<(String, String), String> {
    let mut before = None;
    let mut same_tree = false;
    if let Some(v) = state.repo.recorded.as_deref() {
        let rev_args = [
            "rev-parse",
            "-q",
            &format!("{v}^{{commit}}"),
            &format!("{v}^{{tree}}"),
            &format!("{base}^{{tree}}"),
        ];
        if let Ok(out) = git(&place.root, &rev_args) {
            let mut lines = out.lines();
            if let (Some(_commit), Some(v_tree), Some(b_tree), None) =
                (lines.next(), lines.next(), lines.next(), lines.next())
            {
                before = Some(v.to_string());
                same_tree = v_tree == b_tree;
            }
        }
    }
    let known_version_base = state
        .repo
        .version
        .as_deref()
        .filter(|v| Some(*v) == before.as_deref())
        .and(state.repo.version_base.as_deref());
    let mut computed = HashMap::new();
    for (eff_start, path_set) in shared_groups {
        let paths: Vec<String> = path_set.into_iter().collect();
        let group_before = before.as_deref().filter(|v| {
            known_version_base == Some(eff_start.as_str())
                || git(&place.root, &["merge-base", "--is-ancestor", &eff_start, v]).is_ok()
        });
        if group_before.is_some() && same_tree {
            continue;
        }
        for (path, spot) in brought_for(place, &eff_start, group_before, base, &paths) {
            computed.insert((eff_start.clone(), path), spot);
        }
    }
    computed
}

/// Merge new caught-up spots directly into `agent`'s caught-up word in place,
/// preserving any unsaid paths, their queued `due` marks, and `since` from an
/// earlier stretch without withdraw-and-reinsert workarounds.
fn upsert_agent_caught_up(state: &mut DirState, agent: &str, mut spots: BTreeMap<String, String>) {
    let key = key_for(agent);
    if let Some(i) = state.find(CORE, &key) {
        let mut word = std::mem::take(&mut state.inbox.words[i]);
        let old_spots = word.per_file.as_ref().map(|pf| &pf.spots);
        let mut kept_old = false;
        for p in word.paths.iter().filter(|p| !word.told.contains(p)) {
            kept_old = true;
            let spot = old_spots
                .and_then(|m| m.get(p))
                .cloned()
                .unwrap_or_default();
            spots.entry(p.clone()).or_insert(spot);
        }
        let old_told = std::mem::take(&mut word.told);
        let files: Vec<String> = spots.keys().cloned().collect();
        word.text = words::caught_up(&files, &spots);
        word.paths = files;
        word.due
            .retain(|p| !old_told.contains(p) && spots.contains_key(p));
        word.said = None;
        word.waking_until = None;
        if !kept_old {
            word.since = now();
        }
        word.owner = Some(agent.to_string());
        word.read_clears = true;
        word.per_file = Some(PerFile {
            template: words::CAUGHT_UP_TEMPLATE.into(),
            spots,
        });
        state.apply_last_files_due(&mut word);
        state.inbox.words[i] = word;
        return;
    }
    let files: Vec<String> = spots.keys().cloned().collect();
    let text = words::caught_up(&files, &spots);
    let mut word = Word::new(CORE, &key, false, files, text);
    word.owner = Some(agent.to_string());
    word.read_clears = true;
    word.per_file = Some(PerFile {
        template: words::CAUGHT_UP_TEMPLATE.into(),
        spots,
    });
    state.put(word, false);
}
