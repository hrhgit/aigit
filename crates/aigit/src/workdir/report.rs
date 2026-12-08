//! Catching idle work directories up with main, and reporting work-directory state.
use super::state::LastLanded;
use super::sync::end_if_done;
use super::{Outcome, WorkDir, ask, data_version, has_stale_for, strings, text};
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, test_pause};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Main has moved and no command is running here: bring it into the files,
/// as `sync` run here would, but only into files this directory has not
/// changed itself. If a file changed here would have to be written, or main
/// and this directory conflict, nothing here is changed at all: that is left
/// to whoever works here. Returns whether main was brought in.
///
/// No new version is recorded here. Once the files match main with nothing
/// queued and no newer version from elsewhere, the change is closed here as
/// well (`end_if_done`), and a landed closure is remembered for one `status`.
pub fn catch_up(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    catch_up_inner(store, wd, true)
}

/// Same as `catch_up`, called while `mirror::branch_lock` is already held by
/// the caller (which records `branch_seen` / clears `branch_note` itself).
pub(crate) fn catch_up_in_branch_lock(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    catch_up_inner(store, wd, false)
}

fn catch_up_inner(store: &Store, wd: &mut WorkDir, note_main_branch: bool) -> Result<bool> {
    // Half way through something: for a command run here to finish.
    if wd.midway().is_some() {
        return Ok(false);
    }
    // No telling what the files are based on (no commit yet, a history of
    // its own, HEAD on a ref of ours): nothing to bring main into.
    let Ok(base) = wd.base(store) else {
        return Ok(false);
    };
    let Some(main_now) = store.git.ref_commit(MAIN)? else {
        return Ok(false);
    };
    if main_now == base {
        // Even when HEAD is already at main (e.g. `mirror::follow` fast-forwarded
        // a clean main checkout ahead of `spread`), close an open change whose
        // files already match main and that is not actively queued (#30 / #10).
        if let Some(change) = wd.state.change.clone() {
            let st = ask(store, json!({"op": "status", "change": change}))?;
            let waiting = ["queued", "asking", "landing"];
            if !waiting.iter().any(|state| st["queue"]["state"] == *state) {
                let had_trust = wd.state.index_tree.is_some();
                let head = wd.head()?;
                let tree = wd.snapshot()?;
                if let Some(ended) = end_if_done(store, wd, &tree, &main_now, true, Some(&st))? {
                    if ended.reason == "landed" {
                        wd.state.last_landed = Some(LastLanded {
                            change: ended.change,
                            title: ended.title,
                            main: ended.landed_main.unwrap_or(main_now),
                        });
                        wd.save()?;
                    }
                } else if had_trust && wd.state.last_base.as_deref() == Some(main_now.as_str()) {
                    wd.remember_index_snapshot(&tree, &head, &main_now)?;
                }
            }
        }
        return Ok(false);
    }
    // Its landing is waiting in the queue. The command that asked for it
    // takes main in when that is done, or the next one run here does.
    if let Some(change) = &wd.state.change {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let waiting = ["queued", "asking", "landing"];
        if waiting.iter().any(|state| st["queue"]["state"] == *state) {
            return Ok(false);
        }
    }
    let tree = wd.snapshot()?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base || !strings(&m["conflicts"]).is_empty() {
        return Ok(false);
    }
    // The files that would be written, and the files changed here.
    let written = store.git.changed_paths(&tree, &merged)?;
    let own = store.git.changed_paths(&text(&m["base_tree"]), &tree)?;
    let own: HashSet<String> = own.into_iter().collect();
    if written.iter().any(|path| own.contains(path)) {
        return Ok(false);
    }
    match wd.apply(&tree, &merged) {
        // A file was touched just now, or one git does not track is in the way.
        Err(e) if e.code == "changed" => return Ok(false),
        other => other?,
    }
    wd.merging_in(main.clone())?;
    wd.state.caught_up_from.get_or_insert(base);
    wd.save()?;
    test_pause("catch_up_before_finalize");
    wd.finalize_with(store, &merged, note_main_branch)?;
    if wd.state.merging.is_none()
        && wd.state.unresolved.is_empty()
        && wd.base(store).ok().as_deref() == Some(main.as_str())
        && let Some(ended) = end_if_done(store, wd, &merged, &main, true, None)?
        && ended.reason == "landed"
    {
        wd.state.last_landed = Some(LastLanded {
            change: ended.change,
            title: ended.title,
            main: ended.landed_main.unwrap_or(main),
        });
        wd.save()?;
    }
    Ok(true)
}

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
                && aigit_core::publish::last_event(store).ok() == Some(snap.seq_after)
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
            let (peeked, need_flush) = aigit_core::publish::peek_events(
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
