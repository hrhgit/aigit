//! Post-crossing settlement of reopened reverted changes (`docs/plan-revert.md` §2, Req 5):
//! rebinding idle directories, publishing content on the new baseline FIRST,
//! then closing absorbed old changes after a fresh unlanded check.
use super::origin::{dir_id, open_for_dir_at, open_for_dir_fresh};
use super::reverted::{has_crossed, live_landings_of, sort_newest_by_ancestry};
use super::{Describe, WorkDir, ask, is_in_line, items};
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Whether every landing of `item` is reverted AND `base` has crossed every
/// revert commit (Req 1 & Req 5; never treats `!is_ancestor(landing, base)` as crossed, F17).
fn all_reverts_crossed(center: &Center, item: &Value, base: &str) -> Result<bool> {
    let landings = items(&item["landings"]).collect::<Vec<_>>();
    if landings.is_empty() || !landings.iter().all(|l| l["reverted"].is_string()) {
        return Ok(false);
    }
    for l in landings {
        let rev = l["reverted"].as_str().unwrap_or("");
        if !has_crossed(center, rev, base)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Close one old change ONLY after verifying via a fresh `op: "changes"` read
/// that it is still open, not queued/waiting, and has no live landing (Req 5, F18).
fn close_if_still_unlanded(center: &Center, cid: &str, reason: &str) -> Result<bool> {
    let resp = ask(
        center,
        json!({"op": "changes", "ids": [cid], "with": ["landings"], "on_disk": true}),
    )?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(false);
    };
    if item["ok"] != true || item["state"] != "open" {
        return Ok(false);
    }
    if item["last_entry_state"].as_str().is_some_and(is_in_line) {
        return Ok(false);
    }
    let has_live = item["last_landing"].is_object()
        || items(&item["landings"]).any(|l| l["reverted"].is_null());
    if has_live {
        return Ok(false);
    }
    match ask(
        center,
        json!({"op": "close", "change": cid, "reason": reason, "expect": {"queued": false}}),
    ) {
        Ok(ans) => Ok(ans["state"] != "open"),
        Err(e) if e.code == "changed" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Close a detached change that gained a live landing now crossed by `base` (Case 6a, F41).
fn close_if_live_landed(center: &Center, cid: &str) -> Result<bool> {
    let resp = ask(
        center,
        json!({"op": "changes", "ids": [cid], "with": ["landings"], "on_disk": true}),
    )?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(false);
    };
    if item["ok"] != true
        || item["state"] != "open"
        || item["last_entry_state"].as_str().is_some_and(is_in_line)
    {
        return Ok(false);
    }
    let has_live = item["last_landing"].is_object()
        || items(&item["landings"]).any(|l| l["reverted"].is_null());
    if !has_live {
        return Ok(false);
    }
    match ask(
        center,
        json!({"op": "close", "change": cid, "reason": "landed", "expect": {"queued": false}}),
    ) {
        Ok(ans) => Ok(ans["state"] != "open"),
        Err(e) if e.code == "changed" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Rebind `wd` to a crossed reverted change while preserving `next_title` (F42).
pub(super) fn rebind_reverted(wd: &mut WorkDir, cid: &str, item: &Value) {
    let keep_next_title = wd.state.next_title.clone();
    wd.forget();
    wd.state.next_title = keep_next_title;
    wd.state.change = Some(cid.to_string());
    wd.state.last_landed = None;
    if let Some(landed_ver) = items(&item["landings"])
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find_map(|l| l["version"].as_str().filter(|v| !v.is_empty()))
    {
        wd.state.last_version = Some(landed_ver.to_string());
        if item["latest"]["commit"].as_str() == Some(landed_ver) {
            wd.state.last_tree = item["latest"]["tree"].as_str().map(str::to_string);
            wd.state.last_base = item["latest"]["base"].as_str().map(str::to_string);
            wd.state.last_head = item["latest"]["head"].as_str().map(str::to_string);
        }
    }
    wd.state_dirty.set(true);
}

/// Find the newest crossed reverted change (by git ancestry) among `detached`
/// for read-only binding recovery (F40, F52). Does NOT close anything.
pub(super) fn pick_crossed_reverted_for_load(
    center: &Center,
    detached: &[Value],
    base: &str,
) -> Option<Value> {
    let mut crossed: Vec<(String, Value)> = Vec::new();
    for item in detached {
        if !all_reverts_crossed(center, item, base).unwrap_or(false) {
            continue;
        }
        let newest_landing = items(&item["landings"])
            .filter_map(|l| l["main_commit"].as_str())
            .last()
            .unwrap_or("")
            .to_string();
        crossed.push((newest_landing, item.clone()));
    }
    let sorted = sort_newest_by_ancestry(center, crossed, |(l, _)| l);
    sorted.into_iter().next().map(|(_, item)| item)
}

struct PartitionedOpen {
    open_ids: HashSet<String>,
    crossed_reverted: Vec<(String, Value)>,
}

fn partition_open_changes(
    center: &Center,
    wd: &mut WorkDir,
    open: &[Value],
    base: &str,
) -> Result<PartitionedOpen> {
    let mut open_ids: HashSet<String> = HashSet::new();
    let mut crossed_reverted: Vec<(String, Value)> = Vec::new();
    for item in open {
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        open_ids.insert(cid.to_string());
        let has_live = item["last_landing"].is_object()
            || items(&item["landings"]).any(|l| l["reverted"].is_null());
        if has_live {
            if item["dir"]["attached"] != true
                && live_landings_of(item)
                    .iter()
                    .any(|(mc, _)| has_crossed(center, mc, base).unwrap_or(false))
            {
                if wd.state.change.as_deref() == Some(cid) {
                    wd.forget();
                    wd.save()?;
                }
                let _ = close_if_live_landed(center, cid)?;
            }
            continue;
        }
        if all_reverts_crossed(center, item, base)? {
            let newest_l = items(&item["landings"])
                .filter_map(|l| l["main_commit"].as_str())
                .last()
                .unwrap_or("")
                .to_string();
            crossed_reverted.push((newest_l, item.clone()));
        }
    }
    Ok(PartitionedOpen {
        open_ids,
        crossed_reverted,
    })
}

fn survivor_based_on_reverted(
    center: &Center,
    open: &[Value],
    crossed_reverted: &[(String, Value)],
    survivor_id: &str,
) -> bool {
    let Some(lb) = open
        .iter()
        .find(|i| i["id"].as_str() == Some(survivor_id))
        .and_then(|i| i["latest"]["base"].as_str())
    else {
        return false;
    };
    crossed_reverted
        .iter()
        .flat_map(|(_, item)| items(&item["landings"]))
        .filter(|l| l["reverted"].is_string())
        .filter_map(|l| l["main_commit"].as_str())
        .any(|mc| has_crossed(center, mc, lb).unwrap_or(false))
}

/// Post-crossing settlement (Req 5): runs ONLY in writing paths after `base`
/// moved and no unresolved merge is active (`merging.is_none() && unresolved.is_empty()`).
pub(super) fn settle_crossed_reverts(
    center: &Center,
    wd: &mut WorkDir,
    tree: &str,
    base: &str,
    describe: &Describe,
) -> Result<Option<(String, Value)>> {
    if wd.state.merging.is_some() || !wd.state.unresolved.is_empty() {
        return Ok(None);
    }
    let Some(me) = dir_id(&wd.gitdir) else {
        return Ok(None);
    };
    let (_, open) = open_for_dir_fresh(center, &me)?;
    if open.is_empty() {
        return Ok(None);
    }

    let PartitionedOpen {
        open_ids,
        crossed_reverted,
    } = partition_open_changes(center, wd, &open, base)?;
    if crossed_reverted.is_empty() {
        return Ok(None);
    }
    let crossed_reverted = sort_newest_by_ancestry(center, crossed_reverted, |(l, _)| l);

    let (survivor_id, was_bound) = match wd.state.change.clone() {
        Some(cur) if open_ids.contains(&cur) => {
            if wd.state.last_landed.take().is_some() {
                wd.state_dirty.set(true);
            }
            (cur, true)
        }
        _ => {
            let first = &crossed_reverted[0].1;
            let cid = first["id"].as_str().unwrap_or("").to_string();
            rebind_reverted(wd, &cid, first);
            wd.save()?;
            (cid, false)
        }
    };
    let others: Vec<String> = crossed_reverted
        .iter()
        .filter_map(|(_, item)| {
            let cid = item["id"].as_str()?;
            let queued = item["last_entry_state"].as_str().is_some_and(is_in_line);
            (cid != survivor_id && !queued).then(|| cid.to_string())
        })
        .collect();

    if tree == center.git.tree_of(base)? {
        for old_cid in others {
            let _ = close_if_still_unlanded(center, &old_cid, "empty")?;
        }
        wd.save_if_dirty()?;
        return Ok(None);
    }

    if others.is_empty()
        && !(was_bound
            && survivor_based_on_reverted(center, &open, &crossed_reverted, &survivor_id))
    {
        wd.save_if_dirty()?;
        return Ok(None);
    }

    // Publish survivor on `base` FIRST so content is safely recorded on the new
    // baseline before closing any absorbed old changes (Req 5, F16, F18, F28).
    let published = wd.publish(center, tree, base, describe, None, None)?;
    if !others.is_empty() {
        for old_cid in &others {
            if !wd.state.absorbed_reverts.contains(old_cid) {
                wd.state.absorbed_reverts.push(old_cid.clone());
            }
        }
        wd.save()?;
        for old_cid in others {
            let _ = close_if_still_unlanded(center, &old_cid, "closed")?;
        }
    }
    Ok(published)
}

/// On `aigit abandon`: also close any detached reopened reverted changes of this
/// workdir (even before crossing their revert commits, F30).
pub(super) fn close_reverted_on_abandon(
    center: &Center,
    wd: &WorkDir,
    skip_id: Option<&str>,
) -> Result<()> {
    let Some(me) = dir_id(&wd.gitdir) else {
        return Ok(());
    };
    let (_, open) = open_for_dir_fresh(center, &me)?;
    for item in open {
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        if skip_id == Some(cid) || item["last_entry_state"].as_str().is_some_and(is_in_line) {
            continue;
        }
        let has_live = item["last_landing"].is_object()
            || items(&item["landings"]).any(|l| l["reverted"].is_null());
        if !has_live && items(&item["landings"]).any(|l| l["reverted"].is_string()) {
            let _ = close_if_still_unlanded(center, cid, "abandoned")?;
        }
    }
    Ok(())
}

/// Check whether `wd` has any open change with a reverted landing (or detached
/// live landing) so `reached_main` avoids snapshotting idle dirs on 0 reverts (F49).
pub(super) fn has_any_open_reverted(center: &Center, wd: &WorkDir, main: &str) -> Result<bool> {
    let Some(me) = dir_id(&wd.gitdir) else {
        return Ok(false);
    };
    let open = match center.cached_reverted_for_dir(&me, main) {
        Some(list) => list,
        None => open_for_dir_at(center, &me, Some(main))?.1,
    };
    Ok(open.iter().any(|item| {
        items(&item["landings"]).any(|l| l["reverted"].is_string())
            || (item["dir"]["attached"] != true
                && (item["last_landing"].is_object()
                    || items(&item["landings"]).any(|l| l["reverted"].is_null())))
    }))
}
