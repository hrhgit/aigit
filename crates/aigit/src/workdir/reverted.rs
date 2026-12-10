//! Single source of truth for a directory's own reverted landings, merge-base
//! adjustment across all catch-up paths, and post-crossing change settlement
//! (`docs/plan-revert.md` §1–§2).
use super::origin::{dir_id, open_for_dir_at};
use super::{WorkDir, ask, items, text};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::{ExistingEntry, TreeEdit, TreeEditor};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

pub(super) use super::reverted_settle::{
    close_reverted_on_abandon, has_any_open_reverted, pick_crossed_reverted_for_load,
    rebind_reverted, settle_crossed_reverts,
};

/// One active reverted landing belonging to the current work directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveRevert {
    pub change: String,
    pub title: String,
    pub version: String,
    pub landing: String,
    pub revert_commit: String,
}

/// One reverted landing belonging to `wd` whose landing commit is already in
/// `base` and whose revert commit is in `base..main`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnRevert {
    pub revert_commit: String,
    pub landing: String,
    pub landing_tree: String,
    pub landing_parent: Option<String>,
}

/// Single definition of "directory baseline `base` has crossed `commit`" (Req 1).
pub(crate) fn has_crossed(center: &Center, commit: &str, base: &str) -> Result<bool> {
    if commit.is_empty() || base.is_empty() {
        return Ok(false);
    }
    if commit == base {
        return Ok(true);
    }
    center.git.is_ancestor(commit, base)
}

/// Collect live (non-reverted) landing commits across `open_items` so a later
/// reland after `revert_commit` (same change or absorbing change) suppresses
/// stale reverted landings (F13).
pub(super) fn live_landings_of(item: &Value) -> Vec<(String, String)> {
    items(&item["landings"])
        .filter(|l| l["reverted"].is_null())
        .filter_map(|l| {
            let mc = l["main_commit"].as_str().filter(|s| !s.is_empty())?;
            let ver = l["version"].as_str().unwrap_or("");
            Some((mc.to_string(), ver.to_string()))
        })
        .collect()
}

/// Active reverted landings of `item`: `reverted` is non-empty, that version
/// has no live landing, and no live landing of `item` (or in `extra_live`)
/// has crossed `revert_commit` (Req 1, F13).
pub(super) fn active_reverts_of(
    center: &Center,
    item: &Value,
    extra_live: &[String],
) -> Result<Vec<ActiveRevert>> {
    let Some(cid) = item["id"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let title = item["title"].as_str().unwrap_or("").to_string();
    let live = live_landings_of(item);
    let live_versions: HashSet<&str> = live
        .iter()
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .collect();
    let mut live_commits: Vec<&str> = live.iter().map(|(mc, _)| mc.as_str()).collect();
    live_commits.extend(extra_live.iter().map(String::as_str));

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for l in items(&item["landings"]) {
        let Some(rev_commit) = l["reverted"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(landing) = l["main_commit"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let version = l["version"].as_str().unwrap_or("");
        if !version.is_empty() && live_versions.contains(version) {
            continue;
        }
        let superseded = live_commits
            .iter()
            .any(|lc| has_crossed(center, rev_commit, lc).unwrap_or(false));
        if superseded || !seen.insert(landing.to_string()) {
            continue;
        }
        out.push(ActiveRevert {
            change: cid.to_string(),
            title: title.clone(),
            version: version.to_string(),
            landing: landing.to_string(),
            revert_commit: rev_commit.to_string(),
        });
    }
    Ok(out)
}

/// Order commits newest-first by git ancestry (topological sort, diamond-DAG
/// safe; ties preserve deterministic reverse order).
pub(super) fn sort_newest_by_ancestry<T>(
    center: &Center,
    items_in: Vec<T>,
    commit_of: impl Fn(&T) -> &str,
) -> Vec<T> {
    let n = items_in.len();
    if n <= 1 {
        return items_in;
    }
    let commits: Vec<String> = items_in.iter().map(|x| commit_of(x).to_string()).collect();
    // Edge `j -> i` means `commits[i]` is a strict ancestor of `commits[j]`,
    // so `j` (newer) must come before `i` (older).
    let mut indeg = vec![0usize; n];
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        for j in 0..n {
            if i != j
                && commits[i] != commits[j]
                && center
                    .git
                    .is_ancestor(&commits[i], &commits[j])
                    .unwrap_or(false)
            {
                edges[j].push(i);
                indeg[i] += 1;
            }
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut used = vec![false; n];
    for _ in 0..n {
        // Pick the highest-index node with indeg == 0 (preserves recency on incomparable commits).
        let next = (0..n)
            .rev()
            .find(|&k| !used[k] && indeg[k] == 0)
            .or_else(|| (0..n).rev().find(|&k| !used[k]));
        let Some(k) = next else { break };
        used[k] = true;
        order.push(k);
        for &older in &edges[k] {
            indeg[older] = indeg[older].saturating_sub(1);
        }
    }
    let mut slots: Vec<Option<T>> = items_in.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|idx| slots[idx].take())
        .collect()
}

/// Query kernel open changes for `wd` that have active reverted landings
/// whose landing is already in `base` and whose revert is in `base..main` (Req 1).
///
/// Zero-revert fast path: returns empty with 0 git calls and 0 extra kernel
/// requests whenever the same-command cache shows no reverted open changes.
pub(crate) fn own_reverts(
    center: &Center,
    wd: &WorkDir,
    base: &str,
    main: &str,
) -> Result<Vec<OwnRevert>> {
    if base == main {
        return Ok(Vec::new());
    }
    let Some(my_dir_id) = dir_id(&wd.gitdir) else {
        return Ok(Vec::new());
    };
    let open = match center.cached_reverted_for_dir(&my_dir_id, main) {
        Some(list) => list,
        None => open_for_dir_at(center, &my_dir_id, Some(main))?.1,
    };
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let mut active = Vec::new();
    for item in &open {
        active.extend(active_reverts_of(center, item, &[])?);
    }
    if active.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut seen_landings = HashSet::new();
    for rev in active {
        if !seen_landings.insert(rev.landing.clone()) {
            continue;
        }
        if !has_crossed(center, &rev.landing, base)?
            || has_crossed(center, &rev.revert_commit, base)?
            || !has_crossed(center, &rev.revert_commit, main)?
        {
            continue;
        }
        let Ok(info) = center.git.commit_info(&rev.landing) else {
            continue;
        };
        out.push(OwnRevert {
            revert_commit: rev.revert_commit,
            landing: rev.landing,
            landing_tree: info.tree,
            landing_parent: info.parents.first().cloned(),
        });
    }
    Ok(sort_newest_by_ancestry(center, out, |r| &r.landing))
}

/// Compute the starting base tree for `base` before subtracting reverted
/// landings, matching kernel `merges::effective_base` directly without issuing
/// a fake `op: "merge"` request (F56).
fn start_base_tree(center: &Center, change: Option<&str>, base: &str) -> Result<String> {
    let raw = center.git.tree_of(base)?;
    let Some(cid) = change else {
        return Ok(raw);
    };
    let item = match center.cached_open_item(cid) {
        Some(found) => Some(found),
        None => ask(
            center,
            json!({"op": "changes", "ids": [cid], "with": ["landings"], "on_disk": true}),
        )
        .ok()
        .and_then(|r| r["changes"].as_array().and_then(|a| a.first()).cloned())
        .filter(|i| i["ok"] == true),
    };
    let Some(last) = item.as_ref().and_then(|i| i["last_landing"].as_object()) else {
        return Ok(raw);
    };
    let Some(landed_main) = last.get("main_commit").and_then(Value::as_str) else {
        return Ok(raw);
    };
    let Some(landed_ver) = last.get("version").and_then(Value::as_str) else {
        return Ok(raw);
    };
    if landed_main.is_empty() || landed_ver.is_empty() || has_crossed(center, landed_main, base)? {
        return Ok(raw);
    }
    let Ok(ver_info) = center.git.commit_info(landed_ver) else {
        return Ok(raw);
    };
    let Some(landed_from) = ver_info.parents.first() else {
        return Ok(raw);
    };
    let merged = center.merge_trees(landed_from, &ver_info.tree, &raw)?;
    Ok(if merged.clean() { merged.tree } else { raw })
}

/// Peel `reverts` off `start_base_tree`. When peeling a reverted landing hits a
/// conflict on path(s) `P` (e.g. `--to` over stacked edits by another dir),
/// NEVER fall back to unadjusted base: keep all cleanly peeled paths and pin
/// each conflicting path `p in P` in the adjusted base to a clean pre-merge
/// blob differing from `ours` and `main` so the final 3-way merge yields clean
/// conflict markers on `P` while preserving every non-conflicting file (Req 4, F15).
pub(crate) fn adjust_base_for_reverts(
    center: &Center,
    start_base_tree: &str,
    ours_tree: &str,
    main_tree: &str,
    reverts: &[OwnRevert],
) -> Result<(String, Vec<String>)> {
    let mut cur = start_base_tree.to_string();
    let mut conflict_paths: BTreeSet<String> = BTreeSet::new();
    let mut editor = TreeEditor::new(&center.git);

    for rev in reverts {
        let before_tree = match rev.landing_parent.as_deref() {
            Some(parent) => center.git.tree_of(parent)?,
            None => center.git.empty_tree()?,
        };
        let merged = center.merge_trees(&rev.landing_tree, &cur, &before_tree)?;
        if merged.clean() {
            cur = merged.tree;
            continue;
        }
        let mut edits = Vec::with_capacity(merged.conflicts.len());
        for path in &merged.conflicts {
            conflict_paths.insert(path.clone());
            let pb = path.as_bytes();
            let ours_e = editor.lookup(ours_tree, pb)?;
            let main_e = editor.lookup(main_tree, pb)?;
            let land_e = editor.lookup(&rev.landing_tree, pb)?;
            let cur_e = editor.lookup(&cur, pb)?;
            // Pick a clean non-marker blob for the adjusted base that differs from
            // both `ours` and `main` whenever possible so the final 3-way merge
            // produces standard `ours` vs `main` conflict markers.
            let chosen = if land_e != ours_e && land_e != main_e {
                land_e
            } else {
                cur_e
            };
            let edit = match chosen {
                Some(ExistingEntry::File { mode, oid }) => TreeEdit::Set { mode, oid },
                _ => TreeEdit::Remove,
            };
            edits.push((pb.to_vec(), edit));
        }
        cur = editor.apply(&merged.tree, &edits)?;
    }
    Ok((cur, conflict_paths.into_iter().collect()))
}

fn plain_merge(
    center: &Center,
    change: Option<&str>,
    tree: &str,
    base: &str,
    theirs: Option<&str>,
) -> Result<Value> {
    let build = |chg: Option<&str>| {
        let mut req = json!({"op": "merge", "change": chg, "tree": tree, "base": base});
        if let Some(t) = theirs {
            req["theirs"] = json!(t);
        }
        ask(center, req)
    };
    match build(change) {
        Ok(m) => Ok(m),
        Err(e) if e.code == "not_found" && change.is_some() => build(None),
        Err(e) => Err(e),
    }
}

/// Shared 3-way merge across ALL paths that advance a workdir onto `main`
/// (`sync`, `catch_up`, `spread`, `follow`, `finalize`, `post-commit`, `align`)
/// (Req 3 & Req 4). Never falls back to unadjusted base; base-adjust conflicts
/// surface as normal main conflicts.
pub(crate) fn merge_with_reverts(
    center: &Center,
    wd: &WorkDir,
    tree: &str,
    base: &str,
    main_hint: &str,
) -> Result<Value> {
    let mut target_main = main_hint.to_string();
    let mut reverts = own_reverts(center, wd, base, &target_main)?;
    if reverts.is_empty() {
        let m = plain_merge(center, wd.state.change.as_deref(), tree, base, None)?;
        let actual_main = text(&m["main"]);
        if actual_main.is_empty() || actual_main == target_main || actual_main == base {
            return Ok(m);
        }
        reverts = own_reverts(center, wd, base, &actual_main)?;
        if reverts.is_empty() {
            return Ok(m);
        }
        target_main = actual_main;
    }

    let start = start_base_tree(center, wd.state.change.as_deref(), base)?;
    let main_tree = center.git.tree_of(&target_main)?;
    let (adjusted_tree, _) = adjust_base_for_reverts(center, &start, tree, &main_tree, &reverts)?;
    let mut m = plain_merge(center, None, tree, &adjusted_tree, Some(&target_main))?;
    m["main"] = json!(target_main);
    Ok(m)
}

fn read_tree_blob(
    center: &Center,
    editor: &mut TreeEditor<'_>,
    tree: &str,
    path: &str,
) -> Result<Option<Vec<u8>>> {
    match editor.lookup(tree, path.as_bytes())? {
        Some(ExistingEntry::File { oid, .. }) => {
            let out = center
                .git
                .exec_bytes(&["cat-file", "blob", &oid], &[], None)?;
            Ok((out.code == 0).then_some(out.stdout))
        }
        _ => Ok(None),
    }
}

/// Read-only conflict preview for `aigit status` when `base != main` and `wd`
/// has uncrossed `own_reverts` whose base adjustment or post-adjustment 3-way
/// merge conflicts with `main` (Req 4, F15).
pub(super) fn base_adjust_conflict_paths(
    center: &Center,
    wd: &WorkDir,
    base: &str,
    main: &str,
) -> Result<Vec<String>> {
    let reverts = own_reverts(center, wd, base, main)?;
    if reverts.is_empty() {
        return Ok(Vec::new());
    }
    let start = start_base_tree(center, wd.state.change.as_deref(), base)?;
    let main_tree = center.git.tree_of(main)?;
    let (adjusted, peel_paths) =
        adjust_base_for_reverts(center, &start, &start, &main_tree, &reverts)?;
    let peel_set: BTreeSet<String> = peel_paths.into_iter().collect();
    let mut all = peel_set.clone();
    if let Ok(m) = center.merge_trees(&adjusted, &start, &main_tree) {
        all.extend(m.conflicts);
    }
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut active = Vec::new();
    for path in all {
        let main_bytes = read_tree_blob(center, &mut editor, &main_tree, &path)?;
        let disk_bytes = std::fs::read(wd.root.join(&path)).ok();
        if disk_bytes == main_bytes {
            continue;
        }
        if !peel_set.contains(&path) {
            let adj_bytes = read_tree_blob(center, &mut editor, &adjusted, &path)?;
            if disk_bytes == adj_bytes {
                continue;
            }
        }
        active.push(path);
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_reverts_filters_out_empty_and_same_version_live_landings() {
        // Pure-JSON check (no git calls needed when live_commits is empty).
        let item = json!({
            "id": "c1",
            "title": "work",
            "landings": [
                {"main_commit": "l1", "version": "v1", "reverted": "r1"},
                {"main_commit": "l2", "version": "v1", "reverted": null}
            ]
        });
        let live = live_landings_of(&item);
        assert_eq!(live, vec![("l2".to_string(), "v1".to_string())]);
    }

    #[test]
    fn live_landings_extracts_only_unreverted_entries() {
        let item = json!({
            "landings": [
                {"main_commit": "l1", "version": "v1", "reverted": "r1"},
                {"main_commit": "l2", "version": "v2", "reverted": null},
                {"main_commit": "", "version": "v3", "reverted": null}
            ]
        });
        assert_eq!(
            live_landings_of(&item),
            vec![("l2".to_string(), "v2".to_string())]
        );
    }
}
