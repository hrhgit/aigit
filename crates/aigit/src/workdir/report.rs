//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
//!
//! `ReportMode::Status` is strictly read-only on `aigit-work.json` and takes
//! `main`, `base`, `behind`, `status`, and `mirror` from a single `main` snapshot.
use super::origin::{dir_id, open_for_dir_at};
use super::queue_ops::queue_alarms;
use super::{Outcome, WorkDir, ask, items, reverted, reverted_status, view};
use crate::center::Center;
use crate::{mainhook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use aigit_core::platform::test_pause;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// How `report_with` reads events and updates local one-shot state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportMode {
    /// `aigit status`: strictly read-only on `aigit-work.json`.
    Status,
    /// `aigit publish`: persists dirty local state; reads only already-flushed events.
    Publish,
    /// `aigit sync` / `aigit land`: advances cursor, clears `caught_up_from` & `catch_up_error`, consumes `last_landed`.
    Sync,
}

/// `aigit status [--no-plugins]`: gather workdir (or bare center), mirror, hook,
/// notes, overdue queue alarms, and (after releasing the workdir lock) plugin
/// status reports. In a bare repository, returns the center portion (main,
/// queue, alarms, plugins) with workdir fields set to `null`.
pub fn status_command(center: &Center, dir: &Path, no_plugins: bool) -> Result<Value> {
    let (mut r, plugin_cwd) = match WorkDir::open(center, dir) {
        Ok(mut wd) => {
            let mut r = report_with(center, &mut wd, Outcome::default(), ReportMode::Status)?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(center, main.as_deref())?;
            if let Some(hook) = mainhook::status(center, &wd.root)? {
                r["main_hook"] = hook;
            }
            (r, wd.root.clone())
        }
        Err(e) if e.code == "not_a_workdir" && center.git.config_bool("core.bare", false) => {
            let info = center.main_info(true)?;
            let mirror = mirror::state_at(center, Some(&info.main))?;
            let queue = view::cli_queue(&ask(center, json!({"op": "queue", "all": false}))?);
            let r = json!({
                "workdir": Value::Null,
                "branch": Value::Null,
                "main": info.main,
                "machine": info.machine,
                "merge_rules": info.merge_rules,
                "base": Value::Null,
                "head": Value::Null,
                "behind": Value::Null,
                "mirror": mirror,
                "queue": queue["entries"],
                "status": Value::Null,
                "reverted": [],
                "events": [],
            });
            (r, center.git.common.clone())
        }
        Err(e) => return Err(e),
    };
    let main = r["main"].as_str().map(str::to_string);
    r["main_note"] =
        notes::on_main(center, main.as_deref()).unwrap_or_else(|e| json!({"error": e.message}));
    r["queue_alarms"] = json!(queue_alarms(center, center.last_wanted())?);
    // Release the workdir lock before invoking plugins so any plugin
    // inspecting this workdir cannot deadlock on it.
    let (plugins, plugin_path_warnings) = if no_plugins || plugin_status::in_plugin_status() {
        (json!([]), json!([]))
    } else {
        (
            plugin_status::collect(center, &plugin_cwd)?,
            plugin_status::path_warnings(center),
        )
    };
    r["plugins"] = plugins;
    r["plugin_path_warnings"] = plugin_path_warnings;
    Ok(r)
}

struct ReportNotes {
    caught_up_from: Option<String>,
    caught_up_to: Option<String>,
    catch_up_error: Option<String>,
    last_landed: Value,
}

/// Enrich a locally remembered `last_landed` entry with live landing status
/// from the center (`reverted` and optional newer `relanded` commit).
///
/// Fast path (F51): if the same-command open-changes cache is populated, a
/// reverted `last_landed` change was reopened to `open` and is already in cache;
/// an absent entry is still closed (not reverted), avoiding an extra `op: "changes"`.
fn format_last_landed(center: &Center, last: Option<&super::state::LastLanded>) -> Value {
    let Some(ll) = last else {
        return Value::Null;
    };
    let mut out = json!(ll);
    let item = if let Some(cached) = center.cached_open_item(&ll.change) {
        Some(cached)
    } else if center.cached_open_for_dir("", None).is_some() {
        // Cache is populated for this command and `ll.change` is not open -> still landed.
        None
    } else {
        ask(
            center,
            json!({
                "op": "changes",
                "ids": [&ll.change],
                "with": ["landings"],
                "on_disk": true,
            }),
        )
        .ok()
        .and_then(|resp| resp["changes"].as_array().and_then(|a| a.first()).cloned())
        .filter(|i| i["ok"] == true)
    };
    let Some(item) = item else {
        return out;
    };
    let reverted = items(&item["landings"])
        .find(|l| l["main_commit"].as_str() == Some(ll.main.as_str()))
        .and_then(|l| l["reverted"].as_str())
        .map(str::to_string);
    out["reverted"] = json!(reverted);
    if reverted.is_some()
        && let Some(new_main) = item["last_landing"]["main_commit"]
            .as_str()
            .filter(|m| !m.is_empty())
    {
        out["relanded"] = json!(new_main);
    }
    out
}

fn compute_notes(
    center: &Center,
    wd: &mut WorkDir,
    has_change: bool,
    main: &str,
    at_main: bool,
    mode: ReportMode,
) -> ReportNotes {
    let merging = wd.state.merging.is_some();
    if mode == ReportMode::Sync {
        let caught_up_from = wd.state.caught_up_from.take();
        let caught_up_to = wd.state.caught_up_to.take();
        let taken_landed = wd.state.last_landed.take();
        let cleared_err = wd.state.catch_up_error.clear();
        if caught_up_from.is_some()
            || caught_up_to.is_some()
            || cleared_err
            || taken_landed.is_some()
        {
            wd.state_dirty.set(true);
        }
        return ReportNotes {
            caught_up_from,
            caught_up_to,
            catch_up_error: None,
            last_landed: if has_change {
                Value::Null
            } else {
                format_last_landed(center, taken_landed.as_ref())
            },
        };
    }
    let (caught_up_from, caught_up_to) = if mode == ReportMode::Publish {
        if ((at_main && !merging) || !wd.state.catch_up_error.matches_main(main))
            && wd.state.catch_up_error.clear()
        {
            wd.state_dirty.set(true);
        }
        if has_change && wd.state.last_landed.take().is_some() {
            wd.state_dirty.set(true);
        }
        let from = wd.state.caught_up_from.take();
        let to = wd.state.caught_up_to.take();
        if from.is_some() || to.is_some() {
            wd.state_dirty.set(true);
        }
        (from, to)
    } else {
        (
            wd.state.caught_up_from.clone(),
            wd.state.caught_up_to.clone(),
        )
    };
    let last_landed = if has_change {
        Value::Null
    } else {
        format_last_landed(center, wd.state.last_landed.as_ref())
    };
    ReportNotes {
        caught_up_from,
        caught_up_to,
        catch_up_error: wd
            .state
            .catch_up_error
            .visible(main, at_main, merging)
            .map(str::to_string),
        last_landed,
    }
}

/// Whether a `rejected` event should still be shown for a change whose status
/// is `status`: only when the change's latest landing request (`last_entry`)
/// is `rejected` for the change's CURRENT latest version and that version has
/// not landed (matching `aigit-agent::core::outcome::active_rejection`).
pub(crate) fn show_rejection(status: &Value, event: &Value) -> bool {
    if matches!(event["data"]["kind"].as_str(), Some("revert" | "rollback")) {
        return true;
    }
    let Some(cur_version) = status["version"]["commit"]
        .as_str()
        .filter(|v| !v.is_empty())
    else {
        return false;
    };
    if status["last_landed"]["version"].as_str() == Some(cur_version)
        || items(&status["landed"])
            .any(|l| l["reverted"].is_null() && l["version"].as_str() == Some(cur_version))
    {
        return false;
    }
    let state = status["last_entry_state"]
        .as_str()
        .or_else(|| status["queue"]["state"].as_str());
    if state != Some("rejected") {
        return false;
    }
    if let Some(q_ver) = status["queue"]["version"]
        .as_str()
        .filter(|v| !v.is_empty())
        && q_ver != cur_version
    {
        return false;
    }
    if let Some(ev_ver) = event["data"]["version"].as_str().filter(|v| !v.is_empty())
        && ev_ver != cur_version
    {
        return false;
    }
    match (
        event["data"]["entry"].as_i64(),
        status["queue"]["entry"].as_i64(),
    ) {
        (Some(ev_id), Some(last_id)) => ev_id == last_id,
        _ => true,
    }
}

/// The change and its events after this directory's cursor, from one kernel
/// `op:"changes"` read. Only `ReportMode::Sync` advances the cursor.
fn change_report(
    center: &Center,
    wd: &mut WorkDir,
    change: &str,
    mode: ReportMode,
) -> Result<(Value, Vec<Value>)> {
    let since = wd.state.cursor;
    let on_disk = mode == ReportMode::Publish;
    let req = json!({
        "op": "changes",
        "ids": [change],
        "with": ["conflicts", "landings", "queue"],
        "events": {"since": since, "limit": 200, "on_disk": on_disk, "exclude": ["main_advanced", "dir_connected"]},
    });
    let resp = ask(center, req)?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok((Value::Null, vec![]));
    };
    if item["ok"] != true {
        if item["error"] == "not_found" {
            return Ok((Value::Null, vec![]));
        }
        return Err(view::item_err(item));
    }
    let (machine, merge_rules) = center.center_meta()?;
    let status = view::cli_status(item, &resp["main"], &machine, &merge_rules);
    if mode == ReportMode::Sync
        && let Some(next) = resp["next"].as_i64()
        && next > since
    {
        wd.state.cursor = next;
        wd.state_dirty.set(true);
    }
    let news = items(&resp["events"])
        .filter(|e| e["kind"] != "rejected" || show_rejection(&status, e))
        .cloned()
        .collect();
    Ok((status, news))
}

/// If `head` is an `Aigit-Catch-Up` merge commit, compute the newest own commit
/// and total count of this directory's own commits on the first-parent line
/// that are not yet on `main` (computed on the fly from trailer + `HEAD^1`,
/// never persisted). Stops at commits reachable from `main`, clean catch-up
/// merges whose tree already matched their `main` parent, and commits recorded
/// as `versions.head` of a live landing. Returns `{"first": null, "count": 0}`
/// when every commit under the catch-up merge is already on `main`.
fn commits_under_catch_up(center: &Center, head: &str, main: &str) -> Result<Value> {
    if head == main {
        return Ok(Value::Null);
    }
    let head_info = center.git.commit_info(head)?;
    if head_info.parents.len() < 2
        || head_info
            .trailers(aigit_core::trailers::CATCH_UP)
            .is_empty()
    {
        return Ok(Value::Null);
    }
    let mut chain: Vec<(String, bool)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cur = head_info.sha.clone();
    let mut first_step = Some(head_info);
    while seen.insert(cur.clone()) {
        if cur == main || center.git.is_ancestor(&cur, main)? {
            break;
        }
        let info = match first_step.take() {
            Some(i) => i,
            None => center.git.commit_info(&cur)?,
        };
        let is_catch_up = !info.trailers(aigit_core::trailers::CATCH_UP).is_empty();
        if is_catch_up
            && let Some(p2) = info.parents.get(1)
            && center.git.tree_of(p2).ok().as_deref() == Some(info.tree.as_str())
            && center.git.is_ancestor(p2, main).unwrap_or(false)
        {
            break;
        }
        chain.push((info.sha, !is_catch_up));
        let Some(parent) = info.parents.first() else {
            break;
        };
        cur = parent.clone();
    }
    if !chain.is_empty() {
        let shas: Vec<&str> = chain.iter().map(|(s, _)| s.as_str()).collect();
        let landed = live_landed_heads(center, &shas)?;
        if let Some(pos) = chain.iter().position(|(s, _)| landed.contains(s)) {
            chain.truncate(pos);
        }
    }
    let own: Vec<&str> = chain
        .iter()
        .filter(|(_, is_own)| *is_own)
        .map(|(s, _)| s.as_str())
        .collect();
    if own.is_empty() {
        return Ok(json!({
            "first": Value::Null,
            "count": 0,
        }));
    }
    Ok(json!({
        "first": own[0],
        "count": own.len(),
    }))
}

/// Subset of `heads` matching `versions.head` of at least one live (unreverted)
/// landing on main, computed via one `op: "changes"` (`heads`, `with: ["landings"]`).
fn live_landed_heads(center: &Center, heads: &[&str]) -> Result<HashSet<String>> {
    let resp = ask(
        center,
        json!({
            "op": "changes",
            "heads": heads,
            "with": ["landings"],
            "on_disk": true,
        }),
    )?;
    let wanted: HashSet<&str> = heads.iter().copied().collect();
    let mut landed = HashSet::new();
    for item in items(&resp["changes"]) {
        for l in items(&item["landings"]) {
            if l["reverted"].is_null()
                && let Some(h) = l["head"].as_str()
                && wanted.contains(h)
            {
                landed.insert(h.to_string());
            }
        }
    }
    Ok(landed)
}

/// Build the change status and unread events from an already-fetched
/// `op: "publish"` response (`ReportMode::Publish` only), querying only
/// `op: "events"` (`on_disk: true`) instead of repeating `op: "changes"`.
fn change_report_from_publish(
    center: &Center,
    wd: &WorkDir,
    change: &str,
    item: &Value,
) -> Result<(Value, Vec<Value>)> {
    let (machine, merge_rules) = center.center_meta()?;
    let status = view::cli_status(item, &item["main"], &machine, &merge_rules);
    let resp = ask(
        center,
        json!({
            "op": "events",
            "change": change,
            "since": wd.state.cursor,
            "limit": 200,
            "on_disk": true,
            "exclude": ["main_advanced", "dir_connected"],
        }),
    )?;
    let news = items(&resp["events"])
        .filter(|e| e["kind"] != "rejected" || show_rejection(&status, e))
        .cloned()
        .collect();
    Ok((status, news))
}

/// Suppress peer conflicts whose peer change belongs to this very same work
/// directory (e.g. a queued old reopened change, F47 / Req 7).
/// Uses `cached_reverted_for_dir` first (0 extra kernel requests when 0 reverts).
fn strip_self_dir_conflicts(center: &Center, wd: &WorkDir, main: &str, status: &mut Value) {
    let Some(list) = status["conflicts"].as_array() else {
        return;
    };
    if !list.iter().any(|c| c["with"].is_string()) {
        return;
    }
    let Some(me) = dir_id(&wd.gitdir) else {
        return;
    };
    let open = match center.cached_reverted_for_dir(&me, main) {
        Some(cached) => cached,
        None => match open_for_dir_at(center, &me, Some(main)) {
            Ok((_, items)) => items,
            Err(_) => return,
        },
    };
    let self_ids: HashSet<String> = open
        .iter()
        .filter_map(|i| i["id"].as_str().map(str::to_string))
        .collect();
    if self_ids.is_empty() {
        return;
    }
    if let Some(arr) = status["conflicts"].as_array_mut() {
        arr.retain(|c| c["with"].as_str().is_none_or(|cid| !self_ids.contains(cid)));
    }
}

/// Build the unified work report for `status`, `publish`, `sync`, and `land`.
/// Holds `aigit-work.lock` throughout so `status` never observes a torn snapshot (F43).
pub(super) fn report_with(
    center: &Center,
    wd: &mut WorkDir,
    mut out: Outcome,
    mode: ReportMode,
) -> Result<Value> {
    test_pause("report");
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let published_item = out.published_item.take();
    let (mut status, events, main, machine, merge_rules) = match &change {
        Some(change) => {
            let (st, ev) = match (mode, published_item.as_ref()) {
                (ReportMode::Publish, Some(item))
                    if item["main"].as_str().is_some_and(|m| !m.is_empty()) =>
                {
                    change_report_from_publish(center, wd, change, item)?
                }
                _ => change_report(center, wd, change, mode)?,
            };
            let main = st["main"].as_str().filter(|m| !m.is_empty());
            let machine = st["machine"].as_str().filter(|m| !m.is_empty());
            let merge_rules = st["merge_rules"].as_str().filter(|m| !m.is_empty());
            if let (Some(m), Some(mid), Some(mr)) = (main, machine, merge_rules) {
                (
                    st.clone(),
                    ev,
                    m.to_string(),
                    mid.to_string(),
                    mr.to_string(),
                )
            } else {
                let info = center.main_info(true)?;
                let m = main.unwrap_or(&info.main).to_string();
                let mid = machine.unwrap_or(&info.machine).to_string();
                let mr = merge_rules.unwrap_or(&info.merge_rules).to_string();
                (st, ev, m, mid, mr)
            }
        }
        None => {
            let info = center.main_info(true)?;
            (
                Value::Null,
                vec![],
                info.main,
                info.machine,
                info.merge_rules,
            )
        }
    };
    strip_self_dir_conflicts(center, wd, &main, &mut status);
    let base = wd.base_against(center, &main)?;
    if mode != ReportMode::Sync
        && out.conflicts.is_empty()
        && base != main
        && wd.state.unresolved.is_empty()
        && wd.state.merging.is_none()
    {
        out.conflicts = reverted::base_adjust_conflict_paths(center, wd, &base, &main)?;
    }
    let reverted_list = reverted_status::collect_for_workdir(center, wd, &base, &main)?;
    let notes = compute_notes(center, wd, change.is_some(), &main, base == main, mode);
    if mode != ReportMode::Status {
        wd.save_if_dirty()?;
    }
    let (head, branch) = wd.position()?;
    let under_catch_up = if mode == ReportMode::Publish {
        Value::Null
    } else {
        commits_under_catch_up(center, &head, &main)?
    };
    Ok(json!({
        "workdir": wd.root.to_string_lossy(),
        "branch": branch,
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "base": base,
        "head": head,
        "behind": base != main,
        "merged": out.merged,
        "caught_up_from": notes.caught_up_from,
        "caught_up_to": notes.caught_up_to,
        "catch_up_error": notes.catch_up_error,
        "following": wd.state.following.as_ref().map(|f| f.main.clone()),
        "merging": wd.state.merging.as_ref().map(|m| m.main.clone()),
        "published": out.published,
        "pending": out.conflicts,
        "unresolved": wd.state.unresolved,
        "closed": out.closed.map(|c| c.1),
        "last_landed": notes.last_landed,
        "commits_under_catch_up": under_catch_up,
        "status": status,
        "reverted": reverted_list,
        "events": events,
    }))
}
