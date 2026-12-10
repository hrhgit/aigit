//! Main caught up into the directory: a per-agent note hung on files that agent
//! had already read or written before the new main arrived, whose content in
//! the directory then changed; delivered when that agent edits one of them
//! without re-reading it first, and cleared silently when that agent reads the
//! file whole.

use super::caught_up_diff::{
    BeforeRef, FileSpot, caught_up_spots, subtract_read_range, where_text_for_file_hunks,
};
use super::config::Config;
use super::note::{CORE, MAIN, Note, PerFile, path_matches};
use super::place::Place;
use super::record::diff;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::DirState;
use super::texts;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const CAUGHT_UP: &str = "caught-up";
const SUB_PREFIX: &str = "caught-up:";

/// Note key for `agent`'s caught-up note (`"caught-up"` for main,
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
        .notes
        .retain(|w| !(w.from == CORE && is_key(&w.key)));
}

/// Remove `excluded` paths (e.g. files holding own active reverted content,
/// Req 7 / F24) from any existing `caught-up` notes so `BeforeTool` never
/// denies writes on a directory's own reverted files.
pub fn strip_paths(state: &mut DirState, excluded: &BTreeSet<String>) {
    if excluded.is_empty() {
        return;
    }
    state.inbox.notes.retain_mut(|w| {
        if w.from != CORE || !is_key(&w.key) {
            return true;
        }
        w.paths.retain(|p| !excluded.contains(p));
        w.told.retain(|p| !excluded.contains(p));
        w.due.retain(|p| !excluded.contains(p));
        if let Some(pf) = w.per_file.as_mut() {
            pf.spots.retain(|p, _| !excluded.contains(p));
            pf.hunks.retain(|p, _| !excluded.contains(p));
        }
        !w.paths.is_empty()
    });
}

/// Pure in-memory plan computed by [`plan_caught_up`] (using git I/O) and
/// applied by [`apply_caught_up`] (under lock, zero external commands).
#[derive(Debug, Default)]
pub enum CaughtUpPlan {
    #[default]
    Noop,
    WithdrawAll,
    ClearTold,
    Advance {
        told: Option<(String, String)>,
        per_agent: BTreeMap<String, BTreeMap<String, FileSpot>>,
        errors: Vec<String>,
    },
}

/// Compute caught-up changes without mutating `state` (safe to run outside a
/// directory lock).
pub fn plan_caught_up(
    state: &DirState,
    place: &Place,
    snap: &Snapshot,
    alarm_after: impl FnOnce() -> u64,
) -> CaughtUpPlan {
    if state.session.ended.is_some() {
        return CaughtUpPlan::WithdrawAll;
    }
    let view = snap.landing_view();
    if state.is_idle_without_work(Some(&view), now(), alarm_after) {
        return CaughtUpPlan::Noop;
    }
    let (Some(from), Some(base)) = (snap.caught_up_from.clone(), snap.base.clone()) else {
        return CaughtUpPlan::ClearTold;
    };
    let start = match &state.repo.caught_told {
        Some((told_from, told_to)) if *told_from == from => told_to.clone(),
        _ => from.clone(),
    };
    if start == base {
        return CaughtUpPlan::Noop;
    }
    if state.session.seen.values().all(BTreeMap::is_empty) {
        return CaughtUpPlan::Advance {
            told: Some((from, base)),
            per_agent: BTreeMap::new(),
            errors: Vec::new(),
        };
    }
    let rev_files = super::reverted::active_files(&snap.reverted);
    let changed: Vec<String> = diff(place, &start, &base)
        .into_iter()
        .filter(|p| !rev_files.contains(p))
        .collect();
    if changed.is_empty() {
        return CaughtUpPlan::Advance {
            told: Some((from, base)),
            per_agent: BTreeMap::new(),
            errors: Vec::new(),
        };
    }
    let groups = collect_agent_groups(place, state, &start, &base, &changed);
    if groups.shared.is_empty() {
        return CaughtUpPlan::Advance {
            told: Some((from, base)),
            per_agent: BTreeMap::new(),
            errors: Vec::new(),
        };
    }
    let (computed, errors) = compute_spots(place, state, &base, groups.shared);
    let mut per_agent = BTreeMap::new();
    for (agent, pairs) in groups.per_agent {
        let mut spots = BTreeMap::new();
        for (eff_start, path) in pairs {
            if let Some(spot) = computed.get(&(eff_start, path.clone())) {
                spots.insert(path, spot.clone());
            }
        }
        if !spots.is_empty() {
            per_agent.insert(agent, spots);
        }
    }
    let told = errors.is_empty().then_some((from, base));
    CaughtUpPlan::Advance {
        told,
        per_agent,
        errors,
    }
}

/// Apply a precomputed [`CaughtUpPlan`] purely in memory (zero `git`/`aigit` calls).
pub fn apply_caught_up(state: &mut DirState, plan: CaughtUpPlan) {
    match plan {
        CaughtUpPlan::Noop => {}
        CaughtUpPlan::WithdrawAll => withdraw_all(state),
        CaughtUpPlan::ClearTold => state.repo.caught_told = None,
        CaughtUpPlan::Advance {
            told,
            per_agent,
            errors,
        } => {
            for err in errors {
                eprintln!("aigit-agent: {err}");
            }
            if let Some(pair) = told {
                state.repo.caught_told = Some(pair);
            }
            for (agent, spots) in per_agent {
                upsert_agent_caught_up(state, &agent, spots);
            }
        }
    }
}

/// Only files an agent had already seen before this main arrived and whose
/// content in the directory changed (excluding the directory's own work via
/// `caught_up_diff.rs`).
pub fn caught_up(state: &mut DirState, place: &Place, snap: &Snapshot) {
    let plan = plan_caught_up(state, place, snap, || Config::load_for(place).alarm_after);
    apply_caught_up(state, plan);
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
            .or_insert_with(|| place.git(&["merge-base", seen_head, base]).ok())
            .clone()
    }?;
    if seen_base == base {
        return None;
    }
    if seen_base == start {
        return Some(start.to_string());
    }
    let newer = *newer_cache.entry(seen_base.clone()).or_insert_with(|| {
        place
            .git(&["merge-base", "--is-ancestor", start, &seen_base])
            .is_ok()
    });
    Some(if newer { seen_base } else { start.to_string() })
}

/// Compute changed-line spots per `(eff_start, path)`. Combines `rev-parse` and
/// parent inspection into a single `git show -s --format=%H%x1f%T%x1f%P` call,
/// skipping `merge-base --is-ancestor` whenever `eff_start` is an immediate
/// parent of `before` (the normal version-commit case). When `before` was
/// recorded on an older main `v_base` preceding `eff_start`, uses
/// [`BeforeRef::Rebased`] so the directory's own landed work is still excluded.
fn compute_spots(
    place: &Place,
    state: &DirState,
    base: &str,
    shared_groups: BTreeMap<String, BTreeSet<String>>,
) -> (HashMap<(String, String), FileSpot>, Vec<String>) {
    let mut before = None;
    let mut same_tree = false;
    let mut before_parents: Vec<String> = Vec::new();
    if let Some(v) = state.repo.recorded.as_deref()
        && let Ok(out) = place.git(&["show", "-s", "--format=%H%x1f%T%x1f%P", v, base])
    {
        let mut lines = out.lines();
        if let (Some(v_line), Some(b_line), None) = (lines.next(), lines.next(), lines.next()) {
            let mut vp = v_line.splitn(3, '\x1f');
            let mut bp = b_line.splitn(3, '\x1f');
            if let (Some(_v_sha), Some(v_tree), Some(v_pars), Some(_b_sha), Some(b_tree), Some(_)) = (
                vp.next(),
                vp.next(),
                vp.next(),
                bp.next(),
                bp.next(),
                bp.next(),
            ) {
                before = Some(v.to_string());
                same_tree = v_tree == b_tree;
                before_parents = v_pars.split_whitespace().map(str::to_string).collect();
            }
        }
    }
    let known_version_base = state
        .repo
        .version
        .as_deref()
        .filter(|v| Some(*v) == before.as_deref())
        .and(state.repo.version_base.as_deref());
    let mut cached_v_base: Option<Option<String>> = None;
    let mut computed = HashMap::new();
    let mut errors = Vec::new();
    for (eff_start, path_set) in shared_groups {
        let paths: Vec<String> = path_set.into_iter().collect();
        let before_ref = resolve_before_ref(
            place,
            before.as_deref(),
            known_version_base,
            &before_parents,
            &eff_start,
            base,
            &mut cached_v_base,
        );
        if matches!(before_ref, BeforeRef::Direct { .. }) && same_tree {
            continue;
        }
        match caught_up_spots(place, &eff_start, before_ref, base, &paths) {
            Ok(spots) => {
                for (path, spot) in spots {
                    computed.insert((eff_start.clone(), path), spot);
                }
            }
            Err(err) => errors.push(err),
        }
    }
    (computed, errors)
}

fn resolve_before_ref<'a>(
    place: &Place,
    before: Option<&'a str>,
    known_version_base: Option<&str>,
    before_parents: &[String],
    eff_start: &str,
    base: &str,
    cached_v_base: &'a mut Option<Option<String>>,
) -> BeforeRef<'a> {
    let Some(v) = before else {
        return BeforeRef::None;
    };
    if known_version_base == Some(eff_start)
        || before_parents.iter().any(|p| p == eff_start)
        || place
            .git(&["merge-base", "--is-ancestor", eff_start, v])
            .is_ok()
    {
        return BeforeRef::Direct { before: v };
    }
    let v_base = cached_v_base
        .get_or_insert_with(|| place.git(&["merge-base", v, base]).ok())
        .as_deref();
    if let Some(vb) = v_base
        && place
            .git(&["merge-base", "--is-ancestor", vb, eff_start])
            .is_ok()
    {
        return BeforeRef::Rebased {
            v_base: vb,
            before: v,
        };
    }
    BeforeRef::None
}

/// Merge new caught-up spots directly into `agent`'s caught-up note in place,
/// preserving any undelivered paths, their queued `due` marks, and `since` from
/// an earlier stretch without withdraw-and-reinsert workarounds.
fn upsert_agent_caught_up(
    state: &mut DirState,
    agent: &str,
    mut file_spots: BTreeMap<String, FileSpot>,
) {
    let key = key_for(agent);
    if let Some(i) = state.find(CORE, &key) {
        let mut note = std::mem::take(&mut state.inbox.notes[i]);
        let old_pf = note.per_file.as_ref();
        let mut kept_old = false;
        for p in note.paths.iter().filter(|p| !note.told.contains(p)) {
            kept_old = true;
            file_spots.entry(p.clone()).or_insert_with(|| FileSpot {
                text: old_pf
                    .and_then(|pf| pf.spots.get(p))
                    .cloned()
                    .unwrap_or_default(),
                hunks: old_pf
                    .and_then(|pf| pf.hunks.get(p))
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        let (spots, hunks) = split_file_spots(file_spots);
        let old_told = std::mem::take(&mut note.told);
        let files: Vec<String> = spots.keys().cloned().collect();
        note.text = texts::caught_up(&files, &spots);
        note.paths = files;
        note.due
            .retain(|p| !old_told.contains(p) && spots.contains_key(p));
        note.said = None;
        note.waking_until = None;
        if !kept_old {
            note.since = now();
        }
        note.owner = Some(agent.to_string());
        note.read_clears = true;
        note.per_file = Some(PerFile {
            template: texts::CAUGHT_UP_TEMPLATE.into(),
            spots,
            hunks,
        });
        state.apply_last_files_due(&mut note);
        state.inbox.notes[i] = note;
        return;
    }
    let (spots, hunks) = split_file_spots(file_spots);
    let files: Vec<String> = spots.keys().cloned().collect();
    let text = texts::caught_up(&files, &spots);
    let mut note = Note::new(CORE, &key, false, files, text);
    note.owner = Some(agent.to_string());
    note.read_clears = true;
    note.per_file = Some(PerFile {
        template: texts::CAUGHT_UP_TEMPLATE.into(),
        spots,
        hunks,
    });
    state.put(note, false);
}

fn split_file_spots(
    file_spots: BTreeMap<String, FileSpot>,
) -> (
    BTreeMap<String, String>,
    BTreeMap<String, Vec<super::note::FileHunk>>,
) {
    let mut spots = BTreeMap::new();
    let mut hunks = BTreeMap::new();
    for (path, fs) in file_spots {
        spots.insert(path.clone(), fs.text);
        if !fs.hunks.is_empty() {
            hunks.insert(path, fs.hunks);
        }
    }
    (spots, hunks)
}

/// Silently clear files from a `read_clears` (`caught-up`) note when read whole.
pub fn clear_read_paths(w: &mut Note, read: &[String], changed: &[String]) {
    let cleared: Vec<String> = w
        .paths
        .iter()
        .filter(|target| {
            read.iter().any(|f| path_matches(f, target))
                && !changed.iter().any(|f| path_matches(f, target))
                && !w.told.contains(target)
        })
        .cloned()
        .collect();
    for p in cleared {
        w.told.push(p.clone());
        w.due.retain(|d| d != &p);
    }
}

/// Subtract partially-read line ranges from a `read_clears` (`caught-up`) note,
/// clearing any file whose hunks are all covered and recomputing spot text for
/// files with remaining unread hunks.
pub fn clear_read_ranges(w: &mut Note, ranges: &[(String, usize, usize)], changed: &[String]) {
    let Some(pf) = w.per_file.as_mut() else {
        return;
    };
    let mut cleared = Vec::new();
    let mut updated = false;
    for target in &w.paths {
        if w.told.contains(target) || changed.iter().any(|f| path_matches(f, target)) {
            continue;
        }
        let Some(hunks) = pf.hunks.get_mut(target) else {
            continue;
        };
        if hunks.is_empty() {
            continue;
        }
        let mut touched = false;
        for (path, start, end) in ranges {
            if path_matches(path, target) && subtract_read_range(hunks, *start, *end) {
                touched = true;
            }
        }
        if !touched {
            continue;
        }
        updated = true;
        if hunks.is_empty() {
            pf.hunks.remove(target);
            pf.spots.remove(target);
            cleared.push(target.clone());
        } else {
            pf.spots
                .insert(target.clone(), where_text_for_file_hunks(hunks));
        }
    }
    for p in cleared {
        w.told.push(p.clone());
        w.due.retain(|d| d != &p);
    }
    if updated && let Some(pf) = w.per_file.as_ref() {
        let remaining: Vec<String> = w
            .paths
            .iter()
            .filter(|p| !w.told.contains(p))
            .cloned()
            .collect();
        if !remaining.is_empty() {
            w.text = texts::fill_at(&pf.template, &remaining, &pf.spots);
        }
    }
}
