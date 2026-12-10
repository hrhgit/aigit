//! Single catch-up tail (`reached_main`) called after any path moves a work
//! directory's baseline to main, plus `taken_in` and `after_main_checkout_ff`.
use super::finalize::FinalizeOutcome;
use super::state::LastLanded;
use super::{WorkDir, ask, is_in_line, text};
use crate::center::Center;
use crate::mirror::Who;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{failpoint, test_pause};
use serde_json::json;

/// What `reached_main` / `end_if_done` closed, for callers that report or remember it.
pub(super) struct ClosedChange {
    pub change: String,
    pub reason: String,
    pub title: String,
    pub landed_main: Option<String>,
}

/// Close this directory's open change once its files equal `main` and nothing
/// is in line (`queue::is_in_line`, including `waiting`). Always fetches a fresh
/// `op:"changes"` AFTER the directory moved to `main`.
///
/// If the change has a reverted landing and no active landing, it stays open
/// and keeps its local binding (`status` tells the user to keep editing or
/// `aigit abandon`): no `wd.forget()`/`worked_here` loop.
fn end_if_done(
    center: &Center,
    wd: &mut WorkDir,
    tree: &str,
    main: &str,
) -> Result<Option<ClosedChange>> {
    let Some(change) = wd.state.change.clone() else {
        return Ok(None);
    };
    if tree != center.git.tree_of(main)? {
        return Ok(None);
    }
    let resp = ask(
        center,
        json!({"op": "changes", "ids": [change], "with": ["landings"], "on_disk": true}),
    )?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(None);
    };
    if item["ok"] != true {
        if item["error"] == "not_found" {
            return Ok(None);
        }
        return Err(super::view::item_err(item));
    }
    if item["state"] != "open" {
        // Binding alignment lives in `WorkDir::load` and `WorkDir::publish`.
        return Ok(None);
    }
    let qstate = item["last_entry_state"].as_str().unwrap_or("");
    if is_in_line(qstate) {
        return Ok(None);
    }
    // Someone else published a newer version (`adopt` takes it in): not in files yet.
    let newest = item["latest"]["commit"].as_str();
    if newest.is_some() && newest != wd.state.last_version.as_deref() {
        return Ok(None);
    }
    let landed_main = item["last_landing"]["main_commit"]
        .as_str()
        .map(str::to_string);
    let has_reverted = item["landings"]
        .as_array()
        .is_some_and(|a| a.iter().any(|l| l["reverted"].is_string()));
    if landed_main.is_none() && has_reverted {
        // Reverted landing reopened the change while still attached here (`changes.attached = 1`).
        // Keep local binding so `status` guides the user without a forget/rebind loop.
        return Ok(None);
    }
    let reason = if landed_main.is_some() {
        "landed"
    } else {
        "empty"
    };
    let req =
        json!({"op": "close", "change": change, "reason": reason, "expect": {"queued": false}});
    match ask(center, req) {
        Ok(closed) if closed["state"] == "open" => return Ok(None),
        Ok(_) => {}
        Err(e) if e.code == "changed" => return Ok(None),
        Err(e) => return Err(e),
    }
    failpoint("close_forget");
    let title = text(&item["title"]);
    wd.forget();
    wd.save()?;
    Ok(Some(ClosedChange {
        change,
        reason: reason.to_string(),
        title,
        landed_main,
    }))
}

/// Single post-catch-up tail called AFTER a directory's baseline has moved to `main`:
/// fetches fresh `op:"changes"`, closes the change if done, and (when `remember_landed`)
/// records `last_landed`. Snapshots only when `tree` is `None` AND a change is open.
pub(super) fn reached_main(
    center: &Center,
    wd: &mut WorkDir,
    tree: Option<&str>,
    main: &str,
    remember_landed: bool,
) -> Result<Option<ClosedChange>> {
    if wd.state.merging.is_some()
        || !wd.state.unresolved.is_empty()
        || wd.base_against(center, main).ok().as_deref() != Some(main)
    {
        return Ok(None);
    }
    wd.reconcile_detached(center, main)?;
    wd.flush_pending_closes(center)?;
    wd.save_if_dirty()?;
    if wd.state.change.is_none() {
        return Ok(None);
    }
    let owned_tree;
    let tree = match tree {
        Some(t) => t,
        None => {
            owned_tree = wd.snapshot(center)?;
            &owned_tree
        }
    };
    let ended = end_if_done(center, wd, tree, main)?;
    if remember_landed
        && let Some(ref closed) = ended
        && closed.reason == "landed"
    {
        wd.state.last_landed = Some(LastLanded {
            change: closed.change.clone(),
            title: closed.title.clone(),
            main: closed
                .landed_main
                .clone()
                .unwrap_or_else(|| main.to_string()),
        });
        wd.save()?;
    }
    Ok(ended)
}

impl WorkDir {
    /// Finalize an automatic catch-up (`merging` already set) and run `reached_main`.
    pub(super) fn taken_in(
        &mut self,
        center: &Center,
        merged: &str,
        main: &str,
        base: &str,
    ) -> Result<FinalizeOutcome> {
        let prev_caught = self.state.caught_up_from.clone();
        let prev_to = self.state.caught_up_to.clone();
        self.state.caught_up_from.get_or_insert(base.to_string());
        self.state.caught_up_to = Some(main.to_string());
        self.state.catch_up_error.clear_non_sticky(main);
        self.save()?;
        test_pause("catch_up_before_finalize");
        let outcome = self.finalize(center, merged, Who::Follow)?;
        if outcome != FinalizeOutcome::Done {
            self.state.caught_up_from = prev_caught;
            self.state.caught_up_to = prev_to;
            self.save()?;
            return Ok(outcome);
        }
        reached_main(center, self, Some(merged), main, true)?;
        Ok(FinalizeOutcome::Done)
    }
}

/// Called right after `mirror::branch::advance` fast-forwarded an enlisted main
/// checkout from `from` to `main` (and after `branch.lock` was released).
/// Scans files only when an open change is attached here, then runs `reached_main`.
pub(crate) fn after_main_checkout_ff(
    center: &Center,
    wd: &mut WorkDir,
    from: &str,
    main: &str,
) -> Result<()> {
    wd.state.caught_up_from.get_or_insert(from.to_string());
    wd.state.caught_up_to = Some(main.to_string());
    wd.state.catch_up_error.clear_non_sticky(main);
    wd.save()?;
    wd.reconcile_detached(center, main)?;
    wd.flush_pending_closes(center)?;
    wd.save_if_dirty()?;
    if wd.state.change.is_none() {
        return Ok(());
    }
    if center.git.ref_commit(MAIN)?.as_deref() != Some(main) {
        return Ok(());
    }
    reached_main(center, wd, None, main, true)?;
    wd.save_if_dirty()
}
