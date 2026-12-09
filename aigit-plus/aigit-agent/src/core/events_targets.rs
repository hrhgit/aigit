//! Target directory resolution for `on-event`, reusing the live [`DirState`]
//! list returned by [`super::state::prune_missing`].

use super::events::SubscribedEvent;
use super::state::DirState;
use aigit_plugin_kit::aigit::parse_change_dir;
use aigit_plugin_kit::center;
use aigit_plugin_kit::fsutil::DirMap;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Resolve which existing directories the batch concerns, map each referenced
/// change id to its known work directory(s), and record each directory's
/// currently open change when `aigit dirs` was queried.
#[allow(clippy::type_complexity)]
pub(super) fn resolve_targets(
    cwd: &Path,
    known: Vec<DirState>,
    events: &[Value],
) -> Result<
    (
        Vec<String>,
        HashMap<String, BTreeSet<String>>,
        HashMap<String, Option<String>>,
    ),
    String,
> {
    let known_map: DirMap<String> = known
        .iter()
        .map(|s| (PathBuf::from(&s.dir), s.dir.clone()))
        .collect();
    let mut change_dirs: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut current_open: HashMap<String, Option<String>> = HashMap::new();
    for s in &known {
        if let Some(c) = &s.repo.change {
            change_dirs
                .entry(c.clone())
                .or_default()
                .insert(s.dir.clone());
        }
    }

    let mut changes = BTreeSet::new();
    let mut everyone = false;
    for ev in events {
        let kind = ev["kind"].as_str().and_then(SubscribedEvent::parse);
        if matches!(
            kind,
            Some(SubscribedEvent::MainAdvanced | SubscribedEvent::Reverted)
        ) {
            everyone = true;
        }
        if let Some(c) = ev["change"].as_str() {
            changes.insert(c.to_string());
        }
        if kind == Some(SubscribedEvent::LandingsDropped) {
            for carrier in ev["data"]["carriers"].as_array().into_iter().flatten() {
                if let Some(c) = carrier["change"].as_str() {
                    changes.insert(c.to_string());
                }
            }
        }
    }

    // Any change no state file has seen yet: ask aigit once for open dirs, then
    // batch-resolve any already-closed changes via `kit::center::latest`.
    if changes.iter().any(|c| !change_dirs.contains_key(c)) {
        let out = center::command_json(cwd, &["dirs"])
            .map_err(|e| format!("没能读取目录列表（{}）：{}", e.code, e.message))?;
        for d in out["dirs"].as_array().into_iter().flatten() {
            let Some(dir) = d["dir"].as_str() else {
                continue;
            };
            let Some(target_dir) = known_map.get(Path::new(dir)).cloned() else {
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
        let missing: Vec<&str> = changes
            .iter()
            .filter(|c| !change_dirs.contains_key(*c))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            resolve_closed_changes(cwd, &missing, &known_map, &mut change_dirs)?;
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
        out
    };
    Ok((targets.into_iter().collect(), change_dirs, current_open))
}

fn resolve_closed_changes(
    cwd: &Path,
    missing: &[&str],
    known_map: &DirMap<String>,
    change_dirs: &mut HashMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let out = center::latest(cwd, missing, false)
        .map_err(|e| format!("没能读取已关闭改动（{}）：{}", e.code, e.message))?;
    for item in out["changes"].as_array().into_iter().flatten() {
        if item["ok"] != true {
            continue;
        }
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        // Only match local, still-existing directories (`gone == false`); remote
        // changes (`gone: null`, another machine with the same path) are ignored.
        if let Ok(path) = parse_change_dir(&item["dir"])
            && let Some(target_dir) = known_map.get(Path::new(&path)).cloned()
        {
            change_dirs
                .entry(id.to_string())
                .or_default()
                .insert(target_dir);
        }
    }
    Ok(())
}
