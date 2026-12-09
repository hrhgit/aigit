//! Reporting work-directory state for `aigit status`, `sync`, `land`, and `publish`.
use super::{Outcome, WorkDir, ask, data_version, has_stale_for};
use aigit_core::error::Result;
use aigit_core::store::{Store, test_pause};
use serde_json::{Value, json};

/// What the directory and its change look like now, for `aigit status`.
/// Returns the JSON report plus an optional event sequence watermark that must
/// be flushed via `Store::durable_to` after the workdir lock is released (only
/// when visible events for this directory are still above `events_durable`).
pub fn report_status(store: &Store, wd: &mut WorkDir) -> Result<(Value, Option<i64>)> {
    report_with(store, wd, Outcome::default(), false, false)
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
    let mut status = Value::Null;
    let mut events = vec![];
    let mut flush_to = None;
    // Said by every report until one that reads (`sync`, `land`) has said it.
    let caught_up_from = wd.state.caught_up_from.clone();
    let mut noted = read && caught_up_from.is_some();
    if noted {
        wd.state.caught_up_from = None;
    }
    if (read || (base == main && wd.state.merging.is_none()))
        && wd.state.catch_up_error.take().is_some()
    {
        noted = true;
    }
    let catch_up_error = wd.state.catch_up_error.clone();
    let last_landed = if change.is_some() {
        if wd.state.last_landed.take().is_some() {
            noted = true;
        }
        Value::Null
    } else if !on_disk {
        let taken = wd.state.last_landed.take();
        if taken.is_some() {
            noted = true;
        }
        json!(taken)
    } else {
        json!(wd.state.last_landed)
    };
    if let Some(change) = &change {
        let reuse = out.status.as_ref().is_some_and(|snap| {
            snap.value["change"]["id"].as_str() == Some(change.as_str())
                && snap.value["main"].as_str() == Some(main.as_str())
                && data_version(store) == snap.dv_before
                && aigit_core::events::last_event(store).ok() == Some(snap.seq_after)
                && !has_stale_for(store, change)
        });
        status = if reuse {
            out.status.take().unwrap().value
        } else {
            ask(store, json!({"op": "status", "change": change}))?
        };
        if !read && !on_disk {
            // Read-only `status`: fetch visible events without advancing any
            // global cursor or writing SQLite while holding `aigit-work.lock`.
            let (peeked, need_flush) = aigit_core::events::peek_events(
                store,
                wd.state.cursor,
                change,
                200,
                &["main_advanced"],
            )?;
            events = peeked;
            flush_to = need_flush;
        } else {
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
            events = ev["events"].as_array().cloned().unwrap_or_default();
            if read {
                wd.state.cursor = ev["next"].as_i64().unwrap_or(wd.state.cursor);
                noted = true;
            }
        }
    }
    if noted {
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
            "caught_up_from": caught_up_from,
            "catch_up_error": catch_up_error,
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
            "last_landed": last_landed,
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
