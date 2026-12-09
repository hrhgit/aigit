//! Closing a work directory's change once its files match main (`end_if_done`),
//! and finalizing a catch-up/follow once main is in the files (`taken_in`).
use super::state::LastLanded;
use super::{StatusSnap, WorkDir, ask, ask_status, text};
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, failpoint, test_pause};
use serde_json::{Value, json};

/// What `end_if_done` closed, for callers that report or remember it.
pub(super) struct ClosedChange {
    pub change: String,
    pub reason: String,
    pub title: String,
    pub landed_main: Option<String>,
    pub status: StatusSnap,
}

/// Whether `st` records a reverted landing whose revert commit is not yet an
/// ancestor of the change's latest version base. In that case, local files
/// matching `main` reflect absorbing the revert (e.g. a crash between
/// `op:"close"` and saving `aigit-work.json` before `revert`), not the author
/// undoing a new post-revert version.
fn reverted_without_followup(store: &Store, st: &Value) -> Result<bool> {
    let Some(landings) = st["landed"].as_array() else {
        return Ok(false);
    };
    let latest_base = st["version"]["base"].as_str();
    for landing in landings {
        let Some(rev_main) = landing["reverted"].as_str() else {
            continue;
        };
        let after_revert = match latest_base {
            Some(base) => store.git.is_ancestor(rev_main, base)?,
            None => false,
        };
        if !after_revert {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The files hold exactly what main holds, and the directory is at main
/// with nothing half done: everything its change had is in main, or was
/// taken back out of the files. The change ends, as landed if a landing of
/// it is in effect, else as empty. The caller has checked that the
/// directory is at `main` and settled. Always passes `unless_queued: true`
/// so an in-flight landing request decides the outcome.
pub(super) fn end_if_done(
    store: &Store,
    wd: &mut WorkDir,
    tree: &str,
    main: &str,
    known_status: Option<&Value>,
) -> Result<Option<ClosedChange>> {
    let Some(change) = wd.state.change.clone() else {
        return Ok(None);
    };
    if tree != store.git.tree_of(main)? {
        return Ok(None);
    }
    let fetched;
    let st = match known_status {
        Some(st) if st["change"]["id"].as_str() == Some(change.as_str()) => st,
        _ => {
            fetched = ask(store, json!({"op": "status", "change": change}))?;
            &fetched
        }
    };
    if st["change"]["state"] != "open" {
        wd.forget();
        wd.save()?;
        return Ok(None);
    }
    // Someone else has published a newer one (`adopt` takes it in): what
    // it has is not in the files yet.
    let newest = st["version"]["commit"].as_str();
    if newest.is_some() && newest != wd.state.last_version.as_deref() {
        return Ok(None);
    }
    let landed_main = st["landed"]
        .as_array()
        .and_then(|a| a.iter().rfind(|l| l["reverted"].is_null()))
        .and_then(|l| l["main"].as_str())
        .map(str::to_string);
    if landed_main.is_none() && reverted_without_followup(store, st)? {
        wd.forget();
        wd.save()?;
        return Ok(None);
    }
    let reason = if landed_main.is_some() {
        "landed"
    } else {
        "empty"
    };
    let req = json!({"op": "close", "change": change, "reason": reason, "unless_queued": true});
    let closed = ask_status(store, req)?;
    if closed.value["change"]["state"] == "open" {
        return Ok(None);
    }
    failpoint("close_forget");
    let title = text(&st["change"]["title"]);
    wd.forget();
    wd.save()?;
    Ok(Some(ClosedChange {
        change,
        reason: reason.to_string(),
        title,
        landed_main,
        status: closed,
    }))
}

impl WorkDir {
    /// The files hold `merged`, main `main` brought into what was based on
    /// `base`, and `merging` says so: HEAD and git's index follow, the
    /// catch-up is noted for the next report, and a change whose landing is
    /// all in main ends. Returns whether HEAD actually moved onto `main`.
    pub(super) fn taken_in(
        &mut self,
        store: &Store,
        merged: &str,
        main: &str,
        base: &str,
        expected_branch: Option<&str>,
    ) -> Result<bool> {
        let prev_caught = self.state.caught_up_from.clone();
        self.state.caught_up_from.get_or_insert(base.to_string());
        self.state.catch_up_error = None;
        self.save()?;
        test_pause("catch_up_before_finalize");
        let moved = self.finalize_auto(store, merged, expected_branch)?;
        if !moved {
            self.state.caught_up_from = prev_caught;
            self.save()?;
            return Ok(false);
        }
        if self.state.change.is_some()
            && self.state.merging.is_none()
            && self.state.unresolved.is_empty()
            && self.base(store).ok().as_deref() == Some(main)
            && let Some(ended) = end_if_done(store, self, merged, main, None)?
            && ended.reason == "landed"
        {
            self.state.last_landed = Some(LastLanded {
                change: ended.change,
                title: ended.title,
                main: ended.landed_main.unwrap_or_else(|| main.to_string()),
            });
            self.save()?;
        }
        Ok(true)
    }
}

/// Called right after `mirror::follow` fast-forwarded an enlisted main checkout
/// from `from` to `main` (and after `branch.lock` has been released).
/// Records `caught_up_from`, clears `catch_up_error`, and closes an open change
/// whose files already match `main` (#30 / #10) in place without scanning every
/// already-at-main workdir in `spread` (M9).
pub(crate) fn after_main_checkout_ff(
    store: &Store,
    wd: &mut WorkDir,
    from: &str,
    main: &str,
) -> Result<()> {
    wd.state.caught_up_from.get_or_insert(from.to_string());
    wd.state.catch_up_error = None;
    wd.save()?;
    let Some(change) = wd.state.change.clone() else {
        return Ok(());
    };
    let st = ask(store, json!({"op": "status", "change": change}))?;
    let waiting = ["queued", "asking", "landing", "waiting"];
    if waiting.iter().any(|state| st["queue"]["state"] == *state) {
        return Ok(());
    }
    if store.git.ref_commit(MAIN)?.as_deref() != Some(main)
        || wd.base(store).ok().as_deref() != Some(main)
    {
        return Ok(());
    }
    let tree = wd.snapshot()?;
    if let Some(ended) = end_if_done(store, wd, &tree, main, Some(&st))?
        && ended.reason == "landed"
    {
        wd.state.last_landed = Some(LastLanded {
            change: ended.change,
            title: ended.title,
            main: ended.landed_main.unwrap_or_else(|| main.to_string()),
        });
        wd.save()?;
    }
    Ok(())
}
