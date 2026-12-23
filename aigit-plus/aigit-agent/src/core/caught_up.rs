//! Main caught up into the directory: a per-agent note hung on files that agent
//! had already read or written before the new main arrived, whose content in
//! the directory then changed; delivered when that agent edits one of them
//! without re-reading it first, and cleared silently when that agent reads the
//! file whole.

use super::caught_up_diff::{
    FileSpot, StepSpot, caught_up_spots, subtract_read_range, where_text_for_file_hunks,
};
use super::config::Config;
use super::delivery::note::{CORE, MAIN, Note, PerFile, path_matches};
use super::place::Place;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::DirState;
use super::texts;
use std::collections::{BTreeMap, HashMap};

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

/// Pure in-memory plan computed by [`plan_caught_up`] (using git I/O) and
/// applied by [`apply_caught_up`] (under lock, zero external commands).
#[derive(Debug, Default)]
pub enum CaughtUpPlan {
    #[default]
    Noop,
    WithdrawAll,
    ClearTold,
    Advance {
        origins: Vec<super::origin::Origin>,
        told: Option<(String, String)>,
        per_agent: BTreeMap<String, BTreeMap<String, Vec<StepSpot>>>,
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
    let mut per_agent: BTreeMap<String, BTreeMap<String, Vec<StepSpot>>> = BTreeMap::new();
    let mut errors = Vec::new();
    let mut seen_before = HashMap::new();
    let paths = state
        .session
        .seen
        .values()
        .flat_map(|seen| seen.keys().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let steps = &snap.caught_up_steps;
    let begin = steps
        .iter()
        .rposition(|s| s.main == start)
        .map_or(0, |i| i + 1);
    let origins = super::origin::followed(state, place, &steps[begin..]);
    let changed_steps = if paths.is_empty() {
        &[][..]
    } else {
        &steps[begin..]
    };
    for step in changed_steps {
        let (old_main, new_main, old_tree, new_tree) = (
            step.base.as_str(),
            step.main.as_str(),
            step.before_tree.as_str(),
            step.after_tree.as_str(),
        );
        if old_tree == new_tree {
            continue;
        }
        match caught_up_spots(place, old_tree, new_tree, &paths) {
            Ok(spots) => {
                for (agent, seen) in &state.session.seen {
                    for (path, spot) in &spots {
                        if let Some(head) = seen.get(path)
                            && (head == old_main
                                || *seen_before.entry((head, new_main)).or_insert_with(|| {
                                    match place.git_code(&[
                                        "merge-base",
                                        "--is-ancestor",
                                        new_main,
                                        head,
                                    ]) {
                                        Ok((code, _)) => code == 1,
                                        Err(e) => {
                                            errors.push(e);
                                            false
                                        }
                                    }
                                }))
                        {
                            per_agent
                                .entry(agent.clone())
                                .or_default()
                                .entry(path.clone())
                                .or_default()
                                .push(spot.clone());
                        }
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    let told = errors.is_empty().then_some((from, base));
    CaughtUpPlan::Advance {
        origins,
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
            origins,
            told,
            per_agent,
            errors,
        } => {
            super::origin::apply(&mut state.session, origins);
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

fn fold_steps(initial: Option<FileSpot>, steps: Vec<StepSpot>) -> Option<FileSpot> {
    let mut it = steps.into_iter();
    let mut acc = match initial {
        Some(spot) => spot,
        None => it.next()?.spot,
    };
    for step in it {
        acc.apply_step(&step);
    }
    Some(acc)
}

/// Merge new caught-up steps directly into `agent`'s caught-up note in place,
/// preserving any undelivered paths and hunks (shifted across newer line
/// edits), their queued `due` marks, and `since` from an earlier stretch.
fn upsert_agent_caught_up(
    state: &mut DirState,
    agent: &str,
    mut step_map: BTreeMap<String, Vec<StepSpot>>,
) {
    let key = key_for(agent);
    if let Some(i) = state.find(CORE, &key) {
        let mut note = std::mem::take(&mut state.inbox.notes[i]);
        let old_pf = note.per_file.as_ref();
        let mut kept_old = false;
        let mut file_spots: BTreeMap<String, FileSpot> = BTreeMap::new();
        for p in note.paths.iter().filter(|p| !note.told.contains(p)) {
            kept_old = true;
            let prior = FileSpot {
                text: old_pf
                    .and_then(|pf| pf.spots.get(p))
                    .cloned()
                    .unwrap_or_default(),
                hunks: old_pf
                    .and_then(|pf| pf.hunks.get(p))
                    .cloned()
                    .unwrap_or_default(),
            };
            let steps = step_map.remove(p).unwrap_or_default();
            if let Some(merged) = fold_steps(Some(prior), steps) {
                file_spots.insert(p.clone(), merged);
            }
        }
        for (p, steps) in step_map {
            if let Some(merged) = fold_steps(None, steps) {
                file_spots.insert(p, merged);
            }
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
        note.pending = None;
        if !kept_old {
            note.since = now();
        }
        note.to_ids([agent.to_string()]);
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
    let file_spots: BTreeMap<String, FileSpot> = step_map
        .into_iter()
        .filter_map(|(p, steps)| Some((p, fold_steps(None, steps)?)))
        .collect();
    let (spots, hunks) = split_file_spots(file_spots);
    let files: Vec<String> = spots.keys().cloned().collect();
    let text = texts::caught_up(&files, &spots);
    let mut note = Note::new(CORE, &key, false, files, text);
    note.to_ids([agent.to_string()]);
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
    BTreeMap<String, Vec<super::delivery::note::FileHunk>>,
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
