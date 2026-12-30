//! Single catch-up tail (`reached_main`) called after any path moves a work
//! directory's baseline to main, plus `taken_in` and `after_main_checkout_ff`.
use super::state::LastLanded;
use super::write::{FinalizeOutcome, MAIN_JOURNAL, WORK_JOURNAL};
use super::{WorkDir, is_in_line, text};
use crate::center::Center;
use crate::mirror::Who;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{failpoint, test_pause};
use serde_json::json;

/// What `reached_main` / `end_if_done` closed, for callers that report or remember it.
pub(crate) struct ClosedChange {
    pub change: String,
    pub reason: String,
    pub title: String,
    pub landed_main: Option<String>,
}

/// Close this directory's open change once its files equal `main` (the main
/// commit the directory sits on) and nothing is in line (`queue::is_in_line`,
/// including `waiting`). Always fetches a fresh `op:"changes"` AFTER the
/// directory moved to `main`.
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
    let resp = center.ask(
        json!({"op": "changes", "ids": [change], "with": ["versions", "landings"], "on_disk": true}),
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
    // Someone else published a newer version not yet carried by this directory
    // (neither published from here nor landed into HEAD's history): wait for `adopt`.
    let cv = super::adopt::parse_change_versions(item, true);
    let head = wd.head()?;
    let ours = center.machine_id()?;
    let carried = cv.carried_version(center, &head, &ours, wd.state.last_version.as_deref())?;
    let newest = cv.versions.last().map(|v| v.commit.as_str());
    if newest.is_some() && newest != carried.map(|v| v.commit.as_str()) {
        return Ok(None);
    }
    let landed_main = item["last_landing"]["main_commit"]
        .as_str()
        .map(str::to_string);
    let reason = if landed_main.is_some() {
        "landed"
    } else {
        "empty"
    };
    let req =
        json!({"op": "close", "change": change, "reason": reason, "expect": {"queued": false}});
    match center.ask(req) {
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
/// closes an attached change when done and remembers its live landing.
pub(crate) fn reached_main(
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
    if wd.state.change.is_none() || center.git.ref_commit(MAIN)?.as_deref() != Some(main) {
        return Ok(None);
    }
    let staged = if tree.is_none() {
        Some(wd.stage_snapshot(center)?)
    } else {
        None
    };
    let tree = match (tree, staged.as_ref()) {
        (Some(tree), _) => tree,
        (None, Some(staged)) => staged.tree(),
        (None, None) => unreachable!(),
    };
    let ended = end_if_done(center, wd, tree, main)?;
    if ended.is_some()
        && let Some(staged) = staged
    {
        staged.commit(wd)?;
    }
    if let Some(ref closed) = ended {
        wd.closed_change = Some((closed.change.clone(), closed.reason.clone()));
    }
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

/// Close the change when edits were taken back while the directory still sits on
/// an earlier main (a hold keeps it from following): files that equal `base`
/// carry nothing of their own, and the version recorded before must not land.
pub(super) fn back_at_base(
    center: &Center,
    wd: &mut WorkDir,
    tree: &str,
    base: &str,
) -> Result<Option<ClosedChange>> {
    if wd.state.merging.is_some() || !wd.state.unresolved.is_empty() {
        return Ok(None);
    }
    end_if_done(center, wd, tree, base)
}

impl WorkDir {
    /// Persist the notice and end the merge. Callers clear `aigit-apply.json`
    /// only after any post-settlement tail (`reached_main`) succeeds.
    pub(super) fn finish_follow(
        &mut self,
        center: &Center,
        m: &super::state::Merging,
    ) -> Result<()> {
        self.record_follow(center, m)?;
        self.state.merging = None;
        self.save()
    }

    /// Finalize an automatic catch-up (`merging` already set) and run `reached_main`.
    pub(super) fn taken_in(
        &mut self,
        center: &Center,
        merged: &str,
        main: &str,
    ) -> Result<FinalizeOutcome> {
        test_pause("catch_up_before_finalize");
        let outcome = self.finalize(center, merged, Who::Follow)?;
        if outcome != FinalizeOutcome::Done {
            return Ok(outcome);
        }
        reached_main(center, self, Some(merged), main, true)?;
        self.clear_write_step()?;
        Ok(FinalizeOutcome::Done)
    }
}

/// Close an already-opened directory's open change if it is clean at `main`
/// (`HEAD == main`, no in-progress merge/follow), without disturbing
/// `aigit-index` or private-index trust when files are still dirty.
pub(crate) fn close_if_done_at_main(
    center: &Center,
    wd: &mut WorkDir,
    main: &str,
) -> Result<Option<ClosedChange>> {
    if wd.state.change.is_none()
        || wd.state.following.is_some()
        || wd.state.merging.is_some()
        || !wd.state.unresolved.is_empty()
        || wd.head().ok().as_deref() != Some(main)
    {
        return Ok(None);
    }
    let staged = wd.stage_snapshot(center)?;
    let ended = reached_main(center, wd, Some(staged.tree()), main, true)?;
    if ended.is_some() {
        staged.commit(wd)?;
    }
    Ok(ended)
}

/// Close any live tracked worktree's open change whose HEAD is already on
/// `refs/aigit/main` and whose files match `main` (X25, X39).
///
/// Pre-filters by reading only `aigit-work.json` and `HEAD`; queries the kernel
/// only when a directory is clean on `main` with an open change. When
/// `check_same_base` is `false` (ordinary writing commands), skips worktrees
/// whose `last_base == main` so active worktrees on current trunk incur zero
/// extra HEAD reads or snapshots. Transiently busy locks are returned without
/// error so callers can retry on the next pass.
pub(crate) fn close_done_at_main(
    center: &Center,
    check_same_base: bool,
) -> Result<Vec<crate::follow::BusyLock>> {
    let Some(main) = center.git.ref_commit(MAIN)? else {
        return Ok(Vec::new());
    };
    let main_journal = center.dir.join(MAIN_JOURNAL).exists();
    let mut busy = Vec::new();
    for (wt, identity) in super::worktree::unique_tracked(center)? {
        let (candidate, same_base) = match WorkDir::glance_gitdir(&wt.gitdir) {
            Some(st) => {
                let same = st.last_base.as_deref() == Some(main.as_str());
                let ok =
                    st.change.is_some() && st.following.is_none() && (check_same_base || !same);
                (ok, same)
            }
            None => {
                let ok = check_same_base
                    || center
                        .cached_open_for_dir(&identity.0)
                        .is_some_and(|list| list.iter().any(|c| c["dir"]["attached"] == true));
                (ok, false)
            }
        };
        if !candidate
            || super::hold::held(&wt.gitdir)
            || super::git_busy(&wt.gitdir).is_some()
            || wt.gitdir.join(WORK_JOURNAL).exists()
            || (main_journal && super::worktree::same_gitdir(&wt.gitdir, &center.git.common))
        {
            continue;
        }
        let Ok((head, _)) = center.git.head_position(&wt.gitdir) else {
            continue;
        };
        if head != main {
            continue;
        }
        let wt_gitdir = wt.gitdir.clone();
        let mut wd = match WorkDir::open_if_free_matching(center, wt.root, wt.gitdir, &identity) {
            Ok(super::TryOpenChecked::Free(wd)) => wd,
            Ok(super::TryOpenChecked::CommandBusy) => {
                if !same_base {
                    busy.push(crate::follow::BusyLock::Flock(wt_gitdir.join(super::LOCK)));
                }
                continue;
            }
            Ok(super::TryOpenChecked::Occupied | super::TryOpenChecked::IdentityMismatch)
            | Err(_) => continue,
        };
        let _ = close_if_done_at_main(center, &mut wd, &main);
        let _ = wd.save_if_dirty();
    }
    Ok(busy)
}

/// Called right after `mirror::branch::advance` fast-forwarded an enlisted main
/// checkout from `from` to `main` (and after `branch.lock` was released).
/// Scans files only when an attached change exists, then runs `reached_main`.
pub(crate) fn after_main_checkout_ff(
    center: &Center,
    wd: &mut WorkDir,
    from: &str,
    main: &str,
) -> Result<()> {
    wd.record_step(from, main, None);
    wd.save()?;
    if center.git.ref_commit(MAIN)?.as_deref() != Some(main) {
        return Ok(());
    }
    reached_main(center, wd, None, main, true)?;
    wd.save_if_dirty()
}
