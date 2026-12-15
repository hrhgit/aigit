//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
//!
//! Without recovering interrupted writes or settling `merging`/`following`,
//! `ReportMode::Status` reports `main`, `base`, `behind`, `status`, and `mirror`
//! from a single `main` snapshot.
use super::caught_steps::CaughtStepView;
use super::{Outcome, WorkDir, items, reverted_status, unpublished, view};
use crate::center::Center;
use crate::queue::alarms as queue_alarms;
use crate::{mainhook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use aigit_core::platform::test_pause;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// How `report_with` reads events and updates local one-shot state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReportMode {
    /// `aigit status`: do not consume notices or advance the event cursor.
    Status,
    /// `aigit publish`: persists dirty local state; reads only already-flushed events.
    Publish,
    /// `aigit sync` / `aigit land`: advances cursor, clears `caught_up_from` & `catch_up_error`, consumes `last_landed`.
    Sync,
}

/// `aigit status [--no-plugins] [--all-reverted]`: gather workdir (or bare
/// center), mirror, hook, notes, overdue queue alarms, and (after releasing
/// the workdir lock) plugin status reports. In a bare repository, returns the
/// center portion (main, queue, alarms, plugins) with workdir fields set to
/// `null`. `all_reverted` lists every reverted landing, not just the newest.
pub fn status_command(
    center: &Center,
    dir: &Path,
    no_plugins: bool,
    all_reverted: bool,
) -> Result<Value> {
    let (mut r, plugin_cwd) = match WorkDir::open_readonly(center, dir) {
        Ok(mut wd) => {
            let limit = (!all_reverted).then_some(reverted_status::SHOWN);
            let out = Outcome::default();
            let r = report_listing(center, &mut wd, out, ReportMode::Status, limit)?;
            (r, wd.root)
        }
        Err(e) if e.code == "not_a_workdir" && center.git.config_bool("core.bare", false) => {
            let info = center.main_info(true)?;
            let mirror = mirror::state_at(center, Some(&info.main))?;
            let queue = view::cli_queue(&center.ask(json!({"op": "queue", "all": false}))?);
            let r = json!({
                "workdir": Value::Null,
                "dir_id": Value::Null,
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
                "unpublished": Value::Null,
                "unfinished_write": false,
                "unfinished_write_detail": null,
                "reverted": [], "reverted_total": 0, "reverted_superseded": 0, "reverted_skipped": 0, "missed_landing": null,
                "events": [],
            });
            (r, center.git.common.clone())
        }
        Err(e) => return Err(e),
    };
    if let Some(hook) = mainhook::status(center, &plugin_cwd)? {
        r["main_hook"] = hook;
    }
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
    catch_up_error: Option<String>,
    catch_up_blocked: Option<super::state_slots::CatchUpBlocked>,
    last_landed: Value,
}

/// Enrich a locally remembered `last_landed` entry with live landing status
/// from the center (`reverted` and optional newer `relanded` commit).
fn format_last_landed(history: &[Value], last: Option<&super::state::LastLanded>) -> Value {
    let Some(ll) = last else {
        return Value::Null;
    };
    let mut out = json!(ll);
    let Some(item) = history.iter().find(|item| item["id"] == ll.change) else {
        return Value::Null;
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
    history: &[Value],
    wd: &mut WorkDir,
    has_change: bool,
    main: &str,
    at_main: bool,
    mode: ReportMode,
) -> ReportNotes {
    let merging = wd.state.merging.is_some();
    if mode == ReportMode::Sync {
        let taken_landed = wd.state.last_landed.take();
        let cleared_err = wd.state.catch_up_error.clear();
        let cleared_blocked = wd.state.catch_up_blocked.clear();
        if cleared_err || cleared_blocked || taken_landed.is_some() {
            wd.state_dirty.set(true);
        }
        return ReportNotes {
            catch_up_error: None,
            catch_up_blocked: None,
            last_landed: if has_change {
                Value::Null
            } else {
                format_last_landed(history, taken_landed.as_ref())
            },
        };
    }
    if mode == ReportMode::Publish {
        if ((at_main && !merging) || !wd.state.catch_up_error.matches_main(main))
            && wd.state.catch_up_error.clear()
        {
            wd.state_dirty.set(true);
        }
        if at_main && !merging && wd.state.catch_up_blocked.clear() {
            wd.state_dirty.set(true);
        }
    }
    let last_landed = if has_change {
        Value::Null
    } else {
        format_last_landed(history, wd.state.last_landed.as_ref())
    };
    if mode == ReportMode::Publish
        && (has_change || last_landed["reverted"].is_string())
        && wd.state.last_landed.take().is_some()
    {
        wd.state_dirty.set(true);
    }
    ReportNotes {
        catch_up_error: wd
            .state
            .catch_up_error
            .visible(main, at_main, merging)
            .map(str::to_string),
        catch_up_blocked: wd
            .state
            .catch_up_blocked
            .visible(center, main, at_main)
            .cloned(),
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
    let resp = center.ask(req)?;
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
    let resp = center.ask(json!({
        "op": "changes",
        "heads": heads,
        "with": ["landings"],
        "on_disk": true,
    }))?;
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
    let resp = center.ask(json!({
        "op": "events",
        "change": change,
        "since": wd.state.cursor,
        "limit": 200,
        "on_disk": true,
        "exclude": ["main_advanced", "dir_connected"],
    }))?;
    let news = items(&resp["events"])
        .filter(|e| e["kind"] != "rejected" || show_rejection(&status, e))
        .cloned()
        .collect();
    Ok((status, news))
}

/// Writing commands retain the directory lock through the report and any
/// subsequent work (e.g. `land` enqueuing the version it just published).
pub(super) fn report_with(
    center: &Center,
    wd: &mut WorkDir,
    out: Outcome,
    mode: ReportMode,
) -> Result<Value> {
    report_listing(center, wd, out, mode, Some(reverted_status::SHOWN))
}

/// `report_with`, listing at most `reverted_limit` reverted landings.
fn report_listing(
    center: &Center,
    wd: &mut WorkDir,
    mut out: Outcome,
    mode: ReportMode,
    reverted_limit: Option<usize>,
) -> Result<Value> {
    test_pause("report");
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let published_item = out.published_item.take();
    let (status, events, main, machine, merge_rules) =
        report_main_context(center, wd, change.as_deref(), published_item.as_ref(), mode)?;
    let unfinished_write = wd.has_pending_write(center)?;
    let unfinished_detail = if unfinished_write {
        wd.pending_diagnosis(center)
    } else {
        Value::Null
    };
    let base = wd.reported_base_against(center, &main, unfinished_write)?;
    let history = reverted_status::history(center, &wd.gitdir)?;
    // Freeze the checkout and mirror together. The catch-up walk also asks
    // which heads are live: a later `land` could change that answer.
    let snapshot = if mode == ReportMode::Status {
        let dir_id = super::origin::dir_id(&wd.gitdir);
        let position = wd.position()?;
        let under_catch_up = commits_under_catch_up(center, &position.0, &main)?;
        let mirror = mirror::state_at(center, Some(&main))?;
        wd.lock = None;
        Some((dir_id, position, under_catch_up, mirror))
    } else {
        None
    };
    let steps = super::follow_steps::FollowSteps::from_history(center, &history, &base, &main)?;
    let rev = reverted_status::Reports::new(center, std::iter::once(history.as_slice()))?.list(
        center,
        &history,
        reverted_limit,
    )?;
    let caught_up_steps = caught_steps(center, wd, mode)?;
    let caught_up_from = caught_up_steps.first().map(|s| s.base.as_str());
    let caught_up_to = caught_up_steps.last().map(|s| s.main.as_str());
    let notes = compute_notes(
        center,
        &history,
        wd,
        change.is_some(),
        &main,
        base == main,
        mode,
    );
    let (dir_id, (head, branch), under_catch_up, mirror) = match snapshot {
        Some((dir_id, position, under, mirror)) => (dir_id, position, under, Some(mirror)),
        None => {
            wd.save_if_dirty()?;
            let dir_id = super::origin::dir_id(&wd.gitdir);
            let position = wd.position()?;
            let under = if mode == ReportMode::Publish {
                Value::Null
            } else {
                commits_under_catch_up(center, &position.0, &main)?
            };
            (dir_id, position, under, None)
        }
    };
    let mut report = json!({
        "workdir": wd.root.to_string_lossy(),
        "dir_id": dir_id,
        "branch": branch,
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "base": base,
        "head": head,
        "behind": base != main,
        "missed_landing": steps.missed(),
        "merged": out.merged,
        "caught_up_from": caught_up_from,
        "caught_up_to": caught_up_to,
        "caught_up_steps": caught_up_steps.iter().map(|s| [&s.base, &s.main, &s.before_tree, &s.after_tree]).collect::<Vec<_>>(),
        "caught_up_step_list": caught_up_steps,
        "catch_up_error": notes.catch_up_error,
        "catch_up_blocked": notes.catch_up_blocked.as_ref().map(|b| &b.files[..]).unwrap_or(&[]),
        "catch_up_blocked_conflict": notes.catch_up_blocked.as_ref().is_some_and(|b| b.conflict),
        "catch_up_blocked_uncommitted": notes.catch_up_blocked.as_ref().is_some_and(|b| b.uncommitted),
        "following": wd.state.following.as_ref().map(|f| f.main.clone()),
        "merging": wd.state.merging.as_ref().map(|m| m.main.clone()),
        "unfinished_write": unfinished_write,
        "unfinished_write_detail": unfinished_detail,
        "published": out.published,
        "pending": out.conflicts,
        "unresolved": wd.state.unresolved,
        "closed": out.closed.map(|c| c.1),
        "last_landed": notes.last_landed,
        "commits_under_catch_up": under_catch_up,
        "status": status,
        "reverted": rev.items, "reverted_total": rev.total, "reverted_superseded": rev.superseded, "reverted_skipped": rev.skipped,
        "events": events,
    });
    if let Some(mirror) = mirror {
        report["mirror"] = mirror;
        let unpub = unpublished::detect(
            center,
            &wd.state,
            &head,
            &base,
            &main,
            &report["status"],
            &history,
        )?;
        report["unpublished"] = unpub.to_json();
    }
    Ok(report)
}

fn report_main_context(
    center: &Center,
    wd: &mut WorkDir,
    change: Option<&str>,
    published_item: Option<&Value>,
    mode: ReportMode,
) -> Result<(Value, Vec<Value>, String, String, String)> {
    let Some(change) = change else {
        let info = center.main_info(true)?;
        return Ok((
            Value::Null,
            vec![],
            info.main,
            info.machine,
            info.merge_rules,
        ));
    };
    let (st, ev) = match (mode, published_item) {
        (ReportMode::Publish, Some(item))
            if item["main"].as_str().is_some_and(|m| !m.is_empty()) =>
        {
            change_report_from_publish(center, wd, change, item)?
        }
        _ => change_report(center, wd, change, mode)?,
    };
    let main = st["main"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let machine = st["machine"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let merge_rules = st["merge_rules"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    if let (Some(m), Some(mid), Some(mr)) = (main.clone(), machine.clone(), merge_rules.clone()) {
        return Ok((st, ev, m, mid, mr));
    }
    let info = center.main_info(true)?;
    Ok((
        st,
        ev,
        main.unwrap_or(info.main),
        machine.unwrap_or(info.machine),
        merge_rules.unwrap_or(info.merge_rules),
    ))
}

fn caught_steps(
    center: &Center,
    wd: &mut WorkDir,
    mode: ReportMode,
) -> Result<Vec<CaughtStepView>> {
    let rows = wd
        .state
        .caught_up_steps
        .iter()
        .map(|s| s.report(center))
        .collect::<Result<_>>()?;
    if mode != ReportMode::Status && !wd.state.caught_up_steps.is_empty() {
        wd.state.caught_up_steps.clear();
        wd.state_dirty.set(true);
    }
    Ok(rows)
}
