//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
use super::{Outcome, WorkDir, ask, items};
use crate::{githook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use aigit_core::overdue;
use aigit_core::store::{Store, test_pause};
use serde_json::{Value, json};
use std::path::Path;

/// `aigit status [--no-plugins]`: gather workdir, mirror, hook, notes, overdue
/// queue alarms, and (after releasing the workdir lock) plugin status reports.
pub fn status_command(store: &Store, dir: &Path, no_plugins: bool) -> Result<Value> {
    let (mut r, wd_root) = {
        let mut wd = WorkDir::open(store, dir)?;
        let mut r = report_with(store, &mut wd, Outcome::default(), false, false)?;
        r["mirror"] = mirror::state(store)?;
        if let Some(hook) = githook::status(store, &wd.root)? {
            r["main_hook"] = hook;
        }
        (r, wd.root.clone())
    };
    // Only words for people: not being able to read them fails nothing.
    let main = r["main"].as_str().map(str::to_string);
    r["main_note"] =
        notes::on_main(store, main.as_deref()).unwrap_or_else(|e| json!({"error": e.message}));
    // Requests in line too long, as they are now (`overdue.rs`).
    let limits = overdue::Limits::of(store);
    r["queue_alarms"] = json!(overdue::alarms(store, limits)?);
    // Release the workdir lock before invoking plugins so any plugin
    // inspecting this workdir cannot deadlock on it.
    r["plugins"] = if no_plugins || plugin_status::in_plugin_status() {
        json!([])
    } else {
        plugin_status::collect(store, &wd_root)?
    };
    Ok(r)
}

struct OneShotNotes {
    caught_up_from: Option<String>,
    catch_up_error: Option<String>,
    last_landed: Value,
    dirty: bool,
}

fn take_one_shot_notes(
    wd: &mut WorkDir,
    has_change: bool,
    at_main: bool,
    read: bool,
    on_disk: bool,
) -> OneShotNotes {
    // Said by every report until one that reads (`sync`, `land`) has said it.
    let caught_up_from = wd.state.caught_up_from.clone();
    let mut dirty = read && caught_up_from.is_some();
    if dirty {
        wd.state.caught_up_from = None;
    }
    if (read || (at_main && wd.state.merging.is_none())) && wd.state.catch_up_error.take().is_some()
    {
        dirty = true;
    }
    let catch_up_error = wd.state.catch_up_error.clone();
    let last_landed = if has_change {
        if wd.state.last_landed.take().is_some() {
            dirty = true;
        }
        Value::Null
    } else if !on_disk {
        let taken = wd.state.last_landed.take();
        if taken.is_some() {
            dirty = true;
        }
        json!(taken)
    } else {
        json!(wd.state.last_landed)
    };
    OneShotNotes {
        caught_up_from,
        catch_up_error,
        last_landed,
        dirty,
    }
}

/// Whether a `rejected` event should still be shown for a change whose status
/// is `status`: only when the change's latest landing request (`last_entry`)
/// is itself `rejected` (and matches this event's entry when known), never by
/// scanning a bounded event window. Non-`land` (`revert`/`rollback`)
/// rejections are kept.
pub(crate) fn show_rejection(status: &Value, event: &Value) -> bool {
    if matches!(event["data"]["kind"].as_str(), Some("revert" | "rollback")) {
        return true;
    }
    let state = status["last_entry_state"]
        .as_str()
        .or_else(|| status["queue"]["state"].as_str());
    if state != Some("rejected") {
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

/// The change and its events after this directory's place, from one
/// kernel read (`status` with `events`: one snapshot, so the two never
/// disagree). Only `sync` and `land` (`read`) move the place: the others
/// (`status`, `publish`) show what is new since without taking it as seen,
/// and `publish` (`on_disk`) only what is already on the disk, waiting on
/// none. A landing rejection is shown only while the change's latest landing
/// request (`last_entry`) is still `rejected` (`show_rejection`).
fn change_report(
    store: &Store,
    wd: &mut WorkDir,
    change: &str,
    read: bool,
    on_disk: bool,
) -> Result<(Value, Vec<Value>)> {
    let since = wd.state.cursor;
    let req = json!({
        "op": "status", "change": change,
        "events": {"since": since, "limit": 200, "on_disk": on_disk, "exclude": ["main_advanced", "dir_connected"]},
    });
    let mut status = ask(store, req)?;
    let events = match status.as_object_mut() {
        Some(map) => {
            let next = map.remove("next").and_then(|n| n.as_i64());
            if read && let Some(next) = next {
                wd.state.cursor = next.max(since);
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

/// What the directory and its change look like now.
/// `read`: advance the event cursor and clear `caught_up_from` (`sync`/`land`).
/// `on_disk`: read only already-flushed events without fsync (`publish`).
/// Neither (`status`): reads only; the directory is let go before the center
/// is asked, so making the numbers it hands out durable holds nobody up.
pub(super) fn report_with(
    store: &Store,
    wd: &mut WorkDir,
    out: Outcome,
    read: bool,
    on_disk: bool,
) -> Result<Value> {
    test_pause("report");
    let main = store.reconcile()?;
    let base = wd.base(store)?;
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let notes = take_one_shot_notes(wd, change.is_some(), base == main, read, on_disk);
    if notes.dirty {
        wd.save()?;
    }
    if !read && !on_disk {
        wd.let_go();
    }
    let (status, events) = match &change {
        Some(change) => {
            let cursor = wd.state.cursor;
            let (st, ev) = change_report(store, wd, change, read, on_disk)?;
            if wd.state.cursor != cursor {
                wd.save()?;
            }
            (st, ev)
        }
        None => (Value::Null, vec![]),
    };
    // Landings main was put back from with git that this directory took in
    // (HEAD, or a main it is part way through taking in): its next landing
    // brings them back.
    let (head, branch) = wd.position()?;
    let mut heads = vec![head.clone()];
    heads.extend(wd.state.merging.as_ref().map(|m| m.main.clone()));
    let carried = aigit_core::dropped::carried(store, &heads, &main)?;
    Ok(json!({
        "workdir": wd.root.to_string_lossy(),
        "branch": branch,
        "main": main,
        "machine": store.machine_id()?,
        "merge_rules": store.merge_rules_fingerprint()?,
        "base": base,
        // The commit HEAD is at: a plugin reads it here instead of asking git.
        "head": head,
        "behind": base != main,
        "merged": out.merged,
        "caught_up_from": notes.caught_up_from,
        "catch_up_error": notes.catch_up_error,
        // A program asked to bring this main in (`aigit.followCommand`)
        // that nobody has yet looked at the files after.
        "following": wd.state.following.as_ref().map(|f| f.main.clone()),
        // Main already written into the files (`aigit merge` / interrupted sync),
        // waiting for HEAD and git's index to finish catching up.
        "merging": wd.state.merging.as_ref().map(|m| m.main.clone()),
        "published": out.published,
        "pending": out.pending,
        "unresolved": wd.state.unresolved,
        "closed": out.closed.map(|c| c.1),
        "last_landed": notes.last_landed,
        "status": status,
        "events": events,
        "carried": carried,
        // From when the center took a directory off the branch main. It no
        // longer does; kept for programs that read it. Can go when the
        // output is next given a new version.
        "parked": false,
    }))
}
