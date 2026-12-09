//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
//!
//! `ReportMode::Status` is strictly read-only on `aigit-work.json` and takes
//! `main`, `base`, `behind`, `status`, and `mirror` from a single `main` snapshot.
use super::{Outcome, WorkDir, ask, items};
use crate::{compat, mainhook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use aigit_core::overdue;
use aigit_core::store::{Store, test_pause};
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
pub fn status_command(store: &Store, dir: &Path, no_plugins: bool) -> Result<Value> {
    let (mut r, plugin_cwd) = match WorkDir::open(store, dir) {
        Ok(mut wd) => {
            let mut r = report_with(store, &mut wd, Outcome::default(), ReportMode::Status)?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(store, main.as_deref())?;
            if let Some(hook) = mainhook::status(store, &wd.root)? {
                r["main_hook"] = hook;
            }
            (r, wd.root.clone())
        }
        Err(e) if e.code == "not_a_workdir" && store.git.config_bool("core.bare", false) => {
            let main = store.reconcile()?;
            let machine = store.machine_id()?;
            let merge_rules = store.policy()?.fingerprint.clone();
            let mirror = mirror::state_at(store, Some(&main))?;
            let queue = ask(store, json!({"op": "queue", "all": false}))?;
            let r = json!({
                "workdir": Value::Null,
                "branch": Value::Null,
                "main": main,
                "machine": machine,
                "merge_rules": merge_rules,
                "base": Value::Null,
                "head": Value::Null,
                "behind": Value::Null,
                "mirror": mirror,
                "queue": queue["entries"],
                "status": Value::Null,
                "events": [],
                "carried": [],
            });
            (r, store.git.common.clone())
        }
        Err(e) => return Err(e),
    };
    let main = r["main"].as_str().map(str::to_string);
    r["main_note"] =
        notes::on_main(store, main.as_deref()).unwrap_or_else(|e| json!({"error": e.message}));
    let limits = overdue::Limits::of(store);
    r["queue_alarms"] = json!(overdue::alarms(store, limits)?);
    // Release the workdir lock before invoking plugins so any plugin
    // inspecting this workdir cannot deadlock on it.
    r["plugins"] = if no_plugins || plugin_status::in_plugin_status() {
        json!([])
    } else {
        plugin_status::collect(store, &plugin_cwd)?
    };
    Ok(r)
}

struct ReportNotes {
    caught_up_from: Option<String>,
    caught_up_to: Option<String>,
    catch_up_error: Option<String>,
    last_landed: Value,
}

fn compute_notes(
    wd: &mut WorkDir,
    has_change: bool,
    main: &str,
    at_main: bool,
    mode: ReportMode,
) -> ReportNotes {
    let merging = wd.state.merging.is_some();
    match mode {
        ReportMode::Status => ReportNotes {
            caught_up_from: wd.state.caught_up_from.clone(),
            caught_up_to: wd.state.caught_up_to.clone(),
            catch_up_error: wd
                .state
                .catch_up_error
                .visible(main, at_main, merging)
                .map(str::to_string),
            last_landed: if has_change {
                Value::Null
            } else {
                json!(wd.state.last_landed)
            },
        },
        ReportMode::Publish => {
            if ((at_main && !merging) || !wd.state.catch_up_error.matches_main(main))
                && wd.state.catch_up_error.clear()
            {
                wd.state_dirty.set(true);
            }
            let last_landed = if has_change {
                if wd.state.last_landed.take().is_some() {
                    wd.state_dirty.set(true);
                }
                Value::Null
            } else {
                // No-op background `publish` (no edits, no new change) leaves
                // `last_landed` intact until `sync`/`land` or a new change replaces it.
                json!(wd.state.last_landed)
            };
            ReportNotes {
                caught_up_from: wd.state.caught_up_from.clone(),
                caught_up_to: wd.state.caught_up_to.clone(),
                catch_up_error: wd
                    .state
                    .catch_up_error
                    .visible(main, at_main, merging)
                    .map(str::to_string),
                last_landed,
            }
        }
        ReportMode::Sync => {
            let caught_up_from = wd.state.caught_up_from.take();
            let caught_up_to = wd.state.caught_up_to.take();
            if caught_up_from.is_some() || caught_up_to.is_some() {
                wd.state_dirty.set(true);
            }
            if wd.state.catch_up_error.clear() {
                wd.state_dirty.set(true);
            }
            let last_landed = if has_change {
                if wd.state.last_landed.take().is_some() {
                    wd.state_dirty.set(true);
                }
                Value::Null
            } else {
                let taken = wd.state.last_landed.take();
                if taken.is_some() {
                    wd.state_dirty.set(true);
                }
                json!(taken)
            };
            ReportNotes {
                caught_up_from,
                caught_up_to,
                catch_up_error: None,
                last_landed,
            }
        }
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
/// `op:"status"` read. Only `ReportMode::Sync` advances the cursor.
fn change_report(
    store: &Store,
    wd: &mut WorkDir,
    change: &str,
    mode: ReportMode,
) -> Result<(Value, Vec<Value>)> {
    let since = wd.state.cursor;
    let on_disk = mode == ReportMode::Publish;
    let req = json!({
        "op": "status", "change": change,
        "events": {"since": since, "limit": 200, "on_disk": on_disk, "exclude": ["main_advanced", "dir_connected"]},
    });
    let mut status = match ask(store, req) {
        Ok(st) => st,
        Err(e) if e.code == "not_found" => return Ok((Value::Null, vec![])),
        Err(e) => return Err(e),
    };
    let events = match status.as_object_mut() {
        Some(map) => {
            let next = map.remove("next").and_then(|n| n.as_i64());
            if mode == ReportMode::Sync
                && let Some(next) = next
                && next > since
            {
                wd.state.cursor = next;
                wd.state_dirty.set(true);
            }
            map.remove("events").unwrap_or_default()
        }
        None => Value::Null,
    };
    let news = items(&events)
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
fn commits_under_catch_up(store: &Store, head: &str, main: &str) -> Result<Value> {
    if head == main {
        return Ok(Value::Null);
    }
    let head_info = store.git.commit_info(head)?;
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
        if cur == main || store.git.is_ancestor(&cur, main)? {
            break;
        }
        let info = match first_step.take() {
            Some(i) => i,
            None => store.git.commit_info(&cur)?,
        };
        let is_catch_up = !info.trailers(aigit_core::trailers::CATCH_UP).is_empty();
        if is_catch_up
            && let Some(p2) = info.parents.get(1)
            && store.git.tree_of(p2).ok().as_deref() == Some(info.tree.as_str())
            && store.git.is_ancestor(p2, main).unwrap_or(false)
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
        let landed = store.live_landed_heads(&shas)?;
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

/// Build the unified work report for `status`, `publish`, `sync`, and `land`.
pub(super) fn report_with(
    store: &Store,
    wd: &mut WorkDir,
    out: Outcome,
    mode: ReportMode,
) -> Result<Value> {
    test_pause("report");
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    if mode == ReportMode::Status {
        wd.let_go();
    }
    let (status, events, main, machine, merge_rules) = match &change {
        Some(change) => {
            let (st, ev) = change_report(store, wd, change, mode)?;
            let main = match st["main"].as_str() {
                Some(m) if !m.is_empty() => m.to_string(),
                _ => store.reconcile()?,
            };
            let machine = match st["machine"].as_str() {
                Some(m) if !m.is_empty() => m.to_string(),
                _ => store.machine_id()?,
            };
            let merge_rules = match st["merge_rules"].as_str() {
                Some(m) if !m.is_empty() => m.to_string(),
                _ => store.policy()?.fingerprint.clone(),
            };
            (st, ev, main, machine, merge_rules)
        }
        None => (
            Value::Null,
            vec![],
            store.reconcile()?,
            store.machine_id()?,
            store.policy()?.fingerprint.clone(),
        ),
    };
    let base = wd.base_against(store, &main)?;
    let notes = compute_notes(wd, change.is_some(), &main, base == main, mode);
    if mode != ReportMode::Status {
        wd.save_if_dirty()?;
    }
    let (head, branch) = wd.position()?;
    let mut heads = vec![head.clone()];
    heads.extend(wd.state.merging.as_ref().map(|m| m.main.clone()));
    let carried = aigit_core::dropped::carried(store, &heads, &main)?;
    let under_catch_up = if mode == ReportMode::Publish {
        Value::Null
    } else {
        commits_under_catch_up(store, &head, &main)?
    };
    let mut value = json!({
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
        "events": events,
        "carried": carried,
    });
    if let Some(map) = value.as_object_mut() {
        compat::add_legacy_report_fields(map);
    }
    Ok(value)
}
