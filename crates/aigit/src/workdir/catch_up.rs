//! Single-directory automatic catch-up decision (`catch_up_outcome`),
//! shared by `spread` and `mirror::align`.
use super::done::reached_main;
use super::finalize::FinalizeOutcome;
use super::follow::FollowOutcome;
use super::reverted::merge_with_reverts;
use super::state::Following;
use super::{WorkDir, ask, git_busy, strings, text};
use crate::center::Center;
use crate::mirror::Who;
use crate::mirror::branch::{branch_ref, seen_key};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use serde_json::json;
use std::collections::HashSet;

/// Detailed result of `catch_up_outcome` so `mirror::align` can distinguish
/// transient busy/deferral from a genuine block (normal dirty vs failure).
pub(crate) enum CatchUpOutcome {
    /// Main was brought in and HEAD advanced.
    CaughtUp,
    /// Nothing to do right now, or deferred (in-flight queue entry, HEAD moved).
    Deferred,
    /// Worktree or branch lock busy right now: never write `catch_up_error`, retry later.
    Busy,
    /// Blocked by local edits on changed files (`dirty: true, failed: false`) or by
    /// ignored files / failed `followCommand` (`failed: true`).
    Blocked {
        why: Option<String>,
        dirty: bool,
        failed: bool,
    },
}

/// Restore private-index trust when a read-only `snapshot()` in `catch_up`
/// did not apply anything and `tree`/`base` still match the last published version.
fn restore_trust(
    wd: &mut WorkDir,
    had_trust: bool,
    tree: &str,
    head: &str,
    base: &str,
) -> Result<()> {
    if had_trust
        && wd.state.last_tree.as_deref() == Some(tree)
        && wd.state.last_base.as_deref() == Some(base)
    {
        wd.remember_index_snapshot(tree, head, base)?;
    }
    wd.save_if_dirty()
}

/// Finish any in-progress `following` (from a killed `followCommand`) or
/// resolved `merging` record, running `reached_main` on completion (W05 #2).
fn settle_in_progress(center: &Center, wd: &mut WorkDir) -> Result<bool> {
    let mut progressed = matches!(
        wd.settle_follow(center, Who::Follow)?,
        FollowOutcome::CaughtUp
    );
    if let Some(m) = wd.state.merging.clone()
        && wd.state.unresolved.is_empty()
        && git_busy(&wd.gitdir).is_none()
    {
        let tree = wd.snapshot(center)?;
        if wd.finalize(center, &tree, Who::Follow)? == FinalizeOutcome::Done {
            reached_main(center, wd, Some(&tree), &m.main, true)?;
            progressed = true;
        }
    }
    Ok(progressed)
}

/// Whether this directory's bound change has an actively queued entry
/// (`queued`, excluding `waiting` per acceptance #84).
pub(crate) fn change_worked_on(center: &Center, wd: &WorkDir) -> Result<bool> {
    let Some(change) = wd.state.change.as_deref() else {
        return Ok(false);
    };
    let resp = ask(
        center,
        json!({"op": "changes", "ids": [change], "on_disk": true}),
    )?;
    let Some(item) = resp["changes"].as_array().and_then(|a| a.first()) else {
        return Ok(false);
    };
    if item["ok"] != true {
        if item["error"] == "not_found" {
            return Ok(false);
        }
        return Err(super::view::item_err(item));
    }
    Ok(item["last_entry_state"].as_str() == Some("queued"))
}

/// Unified catch-up used by both `spread` and `mirror::align` (always runs
/// outside `branch.lock`; moving `refs/heads/<main>` goes through `mirror::advance`).
pub(crate) fn catch_up_outcome(
    center: &Center,
    wd: &mut WorkDir,
    expected_main_branch: Option<&str>,
) -> Result<CatchUpOutcome> {
    let main_ref = branch_ref(center);
    let (head, cur_branch) = wd.position()?;
    if let Some(want) = expected_main_branch
        && cur_branch.as_deref() != Some(want)
    {
        return Ok(CatchUpOutcome::Deferred);
    }
    let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
    if on_main && center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(CatchUpOutcome::Deferred);
    }
    let progressed = settle_in_progress(center, wd)?;
    wd.refresh_merging(center)?;
    wd.flush_pending_closes(center)?;
    wd.save_if_dirty()?;
    let outcome = catch_up_step(center, wd, &main_ref, on_main)?;
    Ok(if progressed {
        CatchUpOutcome::CaughtUp
    } else {
        outcome
    })
}

fn catch_up_step(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    on_main: bool,
) -> Result<CatchUpOutcome> {
    if let Some(why) = wd.midway(true) {
        return Ok(CatchUpOutcome::Blocked {
            why: Some(format!("检出它的目录 {} 里{why}", wd.root.display())),
            dirty: false,
            failed: true,
        });
    }
    let Some(main_now) = center.git.ref_commit(MAIN)? else {
        return Ok(CatchUpOutcome::Deferred);
    };
    let Ok(base) = wd.base_against(center, &main_now) else {
        return Ok(CatchUpOutcome::Deferred);
    };
    if main_now == base {
        if wd.state.catch_up_error.clear_non_sticky(&main_now) {
            wd.save()?;
        }
        return Ok(CatchUpOutcome::Deferred);
    }
    if wd.state.catch_up_error.matches_main(&main_now) {
        return Ok(CatchUpOutcome::Deferred);
    }
    let (head, cur_branch) = wd.position()?;
    if on_main
        && (cur_branch.as_deref() != Some(main_ref)
            || center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str())
            || !center.git.is_ancestor(&head, &main_now)?)
    {
        return Ok(CatchUpOutcome::Deferred);
    }
    if change_worked_on(center, wd)? {
        return Ok(CatchUpOutcome::Deferred);
    }
    apply_catch_up(center, wd, &base, &main_now, &head, on_main)
}

fn apply_catch_up(
    center: &Center,
    wd: &mut WorkDir,
    base: &str,
    main_now: &str,
    head: &str,
    on_main: bool,
) -> Result<CatchUpOutcome> {
    let had_trust = wd.state.index.is_some();
    let tree = wd.snapshot(center)?;
    let (m, fallback_why) = merge_with_reverts(center, wd, &tree, base, main_now)?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if let Some(why) = fallback_why {
        wd.state.catch_up_error.set_sticky(why, main.clone());
        wd.state_dirty.set(true);
    }
    if main == base {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(CatchUpOutcome::Deferred);
    }
    let blocked_dirty = !strings(&m["conflicts"]).is_empty() || {
        let written = center.git.changed_paths(&tree, &merged)?;
        let own: HashSet<String> = center
            .git
            .changed_paths(&text(&m["base_tree"]), &tree)?
            .into_iter()
            .collect();
        written.iter().any(|path| own.contains(path))
    };
    if blocked_dirty {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(CatchUpOutcome::Blocked {
            why: None,
            dirty: true,
            failed: false,
        });
    }
    if on_main {
        let (now_head, now_branch) = wd.position()?;
        if now_branch.as_deref() != Some(branch_ref(center).as_str())
            || now_head != head
            || center.cli.get(&seen_key(center))?.as_deref() != Some(head)
            || !center.git.is_ancestor(head, &main)?
        {
            restore_trust(wd, had_trust, &tree, head, base)?;
            return Ok(CatchUpOutcome::Deferred);
        }
    }
    if let Some(line) = wd.follow_command()? {
        let run = Following {
            main,
            base: base.to_string(),
            head: head.to_string(),
            branch: wd.branch()?,
            from: tree,
            to: merged,
        };
        return match wd.follow_by(center, &line, run)? {
            FollowOutcome::CaughtUp => Ok(CatchUpOutcome::CaughtUp),
            FollowOutcome::Blocked => Ok(CatchUpOutcome::Blocked {
                why: wd.state.catch_up_error.message().map(str::to_string),
                dirty: false,
                failed: true,
            }),
            FollowOutcome::Deferred => Ok(CatchUpOutcome::Busy),
            FollowOutcome::Aborted => Ok(CatchUpOutcome::Deferred),
        };
    }
    match wd.apply(&tree, &merged) {
        Err(e) if e.code == "changed" && e.data["ignored"].is_array() => {
            return Ok(CatchUpOutcome::Blocked {
                why: Some(e.message),
                dirty: false,
                failed: true,
            });
        }
        Err(e) if e.code == "changed" => return Ok(CatchUpOutcome::Deferred),
        other => other?,
    }
    wd.merging_in(main.clone(), true)?;
    match wd.taken_in(center, &merged, &main, base)? {
        FinalizeOutcome::Done => Ok(CatchUpOutcome::CaughtUp),
        FinalizeOutcome::Busy => Ok(CatchUpOutcome::Busy),
        FinalizeOutcome::Moved => Ok(CatchUpOutcome::Deferred),
    }
}
