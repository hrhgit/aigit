//! Target directory resolution and missing-worktree pruning for `on-event`
//! (M-01): scans lightweight per-directory metadata once instead of reading
//! full state files twice.

use super::run::Aigit;
use super::state::{self, DirMeta};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Remove stale state files for deleted worktrees that have no pending todos
/// or active alarms; clear any stale `stirred` flag on deleted dirs that still
/// hold unresolved work so they never trigger phantom `waiting` alarms.
/// Returns the remaining live directories' metadata to avoid a second scan.
pub(super) fn prune_missing(data: &Path) -> Vec<DirMeta> {
    let home = state::home(data);
    state::prune_stale_temps(&home, state::STALE_TMP_AGE);
    state::prune_stale_temps(&home.join("dirs"), state::STALE_TMP_AGE);
    state::prune_stale_temps(&home.join("reads"), state::STALE_TMP_AGE);
    let mut live = Vec::new();
    for m in state::all_meta(data) {
        if Path::new(&m.dir).is_dir() {
            live.push(m);
            continue;
        }
        let Ok(mut locked) = state::lock_light(data, &m.dir) else {
            continue;
        };
        if Path::new(&locked.state.dir).is_dir() {
            live.push(m);
            continue;
        }
        let has_unfinished = locked.state.inbox.words.iter().any(|w| w.todo && !w.done())
            || !locked.state.inbox.alarms.is_empty();
        if !has_unfinished {
            let _ = locked.remove(data);
        } else if locked.state.inbox.stirred.take().is_some() {
            let _ = locked.save(true);
        }
    }
    live
}

/// Resolve which existing directories the batch concerns, map each referenced
/// change id to its known work directory(s), and record each directory's
/// currently open change when `aigit dirs` was queried.
#[allow(clippy::type_complexity)]
pub(super) fn resolve_targets(
    cwd: &Path,
    known: Vec<DirMeta>,
    events: &[Value],
) -> (
    Vec<String>,
    HashMap<String, BTreeSet<String>>,
    HashMap<String, Option<String>>,
) {
    let known_dirs: BTreeSet<&str> = known.iter().map(|s| s.dir.as_str()).collect();
    let known_real: HashMap<PathBuf, String> = known
        .iter()
        .filter_map(|s| Some((Path::new(&s.dir).canonicalize().ok()?, s.dir.clone())))
        .collect();
    let mut change_dirs: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut entry_dirs: HashMap<i64, BTreeSet<String>> = HashMap::new();
    let mut current_open: HashMap<String, Option<String>> = HashMap::new();
    for s in &known {
        if let Some(c) = &s.change {
            change_dirs
                .entry(c.clone())
                .or_default()
                .insert(s.dir.clone());
        }
        for &entry in &s.request_entries {
            entry_dirs.entry(entry).or_default().insert(s.dir.clone());
        }
    }

    let mut changes = BTreeSet::new();
    let mut entries = BTreeSet::new();
    let mut everyone = false;
    for ev in events {
        let kind = ev["kind"].as_str().unwrap_or("");
        if matches!(kind, "main_advanced" | "reverted") {
            everyone = true;
        }
        if let Some(c) = ev["change"].as_str() {
            changes.insert(c.to_string());
        }
        if let Some(id) = ev["data"]["entry"].as_i64() {
            entries.insert(id);
        }
        if kind == "landings_dropped" {
            for carrier in ev["data"]["carriers"].as_array().into_iter().flatten() {
                if let Some(c) = carrier["change"].as_str() {
                    changes.insert(c.to_string());
                }
            }
        }
    }

    // Any change no state file has seen yet: ask aigit once for open dirs, then
    // batch-resolve any already-closed changes via `latest` (with `show` fallback).
    if changes.iter().any(|c| !change_dirs.contains_key(c)) {
        let aigit = Aigit::new(cwd);
        if let Ok(out) = aigit.json(&["dirs"]) {
            for d in out["dirs"].as_array().into_iter().flatten() {
                let Some(dir) = d["dir"].as_str() else {
                    continue;
                };
                let Some(target_dir) = match_known_dir(dir, &known_dirs, &known_real) else {
                    continue;
                };
                let open_change = d["change"].as_str().map(str::to_string);
                if let Some(c) = open_change.as_deref()
                    && changes.contains(c)
                {
                    change_dirs
                        .entry(c.to_string())
                        .or_default()
                        .insert(target_dir.clone());
                }
                current_open.insert(target_dir, open_change);
            }
        }
        let missing: Vec<&str> = changes
            .iter()
            .filter(|c| !change_dirs.contains_key(*c))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            resolve_closed_changes(&aigit, &missing, &known_dirs, &known_real, &mut change_dirs);
        }
    }

    let targets: BTreeSet<String> = if everyone {
        known.into_iter().map(|s| s.dir).collect()
    } else {
        let mut out = BTreeSet::new();
        for c in &changes {
            if let Some(ds) = change_dirs.get(c) {
                out.extend(ds.iter().cloned());
            }
        }
        for id in &entries {
            if let Some(ds) = entry_dirs.get(id) {
                out.extend(ds.iter().cloned());
            }
        }
        out
    };
    (targets.into_iter().collect(), change_dirs, current_open)
}

fn match_known_dir(
    dir: &str,
    known_dirs: &BTreeSet<&str>,
    known_real: &HashMap<PathBuf, String>,
) -> Option<String> {
    if known_dirs.contains(dir) {
        Some(dir.to_string())
    } else {
        Path::new(dir)
            .canonicalize()
            .ok()
            .and_then(|real| known_real.get(&real).cloned())
    }
}

fn origin_path(dir_val: &Value) -> Option<&str> {
    dir_val["path"]
        .as_str()
        .or_else(|| dir_val["dir"].as_str())
        .or_else(|| dir_val.as_str())
}

fn resolve_closed_changes(
    aigit: &Aigit,
    missing: &[&str],
    known_dirs: &BTreeSet<&str>,
    known_real: &HashMap<PathBuf, String>,
    change_dirs: &mut HashMap<String, BTreeSet<String>>,
) {
    match aigit.request(&json!({"op": "latest", "ids": missing})) {
        Ok(out) => {
            for item in out["changes"].as_array().into_iter().flatten() {
                if item["ok"] != true {
                    continue;
                }
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                if let Some(path) = origin_path(&item["dir"])
                    && let Some(target_dir) = match_known_dir(path, known_dirs, known_real)
                {
                    change_dirs
                        .entry(id.to_string())
                        .or_default()
                        .insert(target_dir);
                }
            }
        }
        Err(e) if e.starts_with("usage:") => {
            for id in missing {
                if let Ok(out) = aigit.json(&["show", id])
                    && let Some(path) = origin_path(&out["dir"])
                    && let Some(target_dir) = match_known_dir(path, known_dirs, known_real)
                {
                    change_dirs
                        .entry((*id).to_string())
                        .or_default()
                        .insert(target_dir);
                }
            }
        }
        Err(_) => {}
    }
}
