//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
use super::{Outcome, WorkDir, ask, data_version, has_stale_for};
use crate::{githook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use aigit_core::overdue;
use aigit_core::store::{Store, test_pause};
use serde_json::{Value, json};
use std::path::Path;

/// `aigit status [--no-plugins]`: gather workdir, mirror, hook, notes, overdue
/// queue alarms, and (after releasing the workdir lock) plugin status reports.
pub fn status_command(store: &Store, dir: &Path, no_plugins: bool) -> Result<Value> {
    let (mut r, wd_root, flush_to) = {
        let mut wd = WorkDir::open(store, dir)?;
        let (mut r, flush_to) = report_status(store, &mut wd)?;
        r["mirror"] = mirror::state(store)?;
        if let Some(hook) = githook::status(store, &wd.root)? {
            r["main_hook"] = hook;
        }
        (r, wd.root.clone(), flush_to)
    };
    if let Some(seq) = flush_to {
        store.durable_to(seq)?;
    }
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

/// What the directory and its change look like now, for `aigit status`.
/// Returns the JSON report plus an optional event sequence watermark that must
/// be flushed via `Store::durable_to` after the workdir lock is released (only
/// when visible events for this directory are still above `events_durable`).
pub fn report_status(store: &Store, wd: &mut WorkDir) -> Result<(Value, Option<i64>)> {
    report_with(store, wd, Outcome::default(), false, false)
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

fn fetch_change_report(
    store: &Store,
    wd: &mut WorkDir,
    out: &mut Outcome,
    change: &str,
    main: &str,
    read: bool,
    on_disk: bool,
) -> Result<(Value, Vec<Value>, Option<i64>, bool)> {
    let reuse = out.status.as_ref().is_some_and(|snap| {
        snap.value["change"]["id"].as_str() == Some(change)
            && snap.value["main"].as_str() == Some(main)
            && data_version(store) == snap.dv_before
            && aigit_core::events::last_event(store).ok() == Some(snap.seq_after)
            && !has_stale_for(store, change)
    });
    let status = if reuse {
        out.status.take().unwrap().value
    } else {
        ask(store, json!({"op": "status", "change": change}))?
    };
    if !read && !on_disk {
        // Read-only `status`: fetch visible events without advancing any
        // global cursor or writing SQLite while holding `aigit-work.lock`.
        let (peeked, flush_to) = aigit_core::events::peek_events(
            store,
            wd.state.cursor,
            change,
            200,
            &["main_advanced"],
        )?;
        return Ok((status, peeked, flush_to, false));
    }
    // High-frequency `publish` (`on_disk: true`) skips fsync; `sync`/`land`
    // (`read: true`) flush and advance the directory cursor.
    let ev = ask(
        store,
        json!({
            "op": "events",
            "since": wd.state.cursor,
            "change": change,
            "limit": 200,
            "on_disk": on_disk,
            "exclude": ["main_advanced"],
        }),
    )?;
    let events = ev["events"].as_array().cloned().unwrap_or_default();
    let mut cursor_moved = false;
    if read {
        wd.state.cursor = ev["next"].as_i64().unwrap_or(wd.state.cursor);
        cursor_moved = true;
    }
    Ok((status, events, None, cursor_moved))
}

/// What the directory and its change look like now.
/// `read`: advance the event cursor and clear `caught_up_from` (`sync`/`land`).
/// `on_disk`: read only already-flushed events without fsync (`publish`).
pub(super) fn report_with(
    store: &Store,
    wd: &mut WorkDir,
    mut out: Outcome,
    read: bool,
    on_disk: bool,
) -> Result<(Value, Option<i64>)> {
    test_pause("report");
    let main = store.reconcile()?;
    let base = wd.base(store)?;
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let notes = take_one_shot_notes(wd, change.is_some(), base == main, read, on_disk);
    let mut dirty = notes.dirty;
    let (status, events, flush_to) = match &change {
        Some(change) => {
            let (st, ev, flush, moved) =
                fetch_change_report(store, wd, &mut out, change, &main, read, on_disk)?;
            dirty |= moved;
            (st, ev, flush)
        }
        None => (Value::Null, vec![], None),
    };
    if dirty {
        wd.save()?;
    }
    // Landings main was put back from with git that this directory took in
    // (HEAD, or a main it is part way through taking in): its next landing
    // brings them back.
    let head = wd.head()?;
    let mut heads = vec![head.clone()];
    heads.extend(wd.state.merging.as_ref().map(|m| m.main.clone()));
    let carried = aigit_core::dropped::carried(store, &heads, &main)?;
    Ok((
        json!({
            "workdir": wd.root.to_string_lossy(),
            "branch": wd.branch()?,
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
        }),
        flush_to,
    ))
}
