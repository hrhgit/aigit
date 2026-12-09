//! Single-directory automatic catch-up decision (`catch_up_outcome`),
//! shared by `spread` and `mirror::align`.
use super::done::reached_main;
use super::finalize::FinalizeOutcome;
use super::follow::FollowOutcome;
use super::state::{Following, encode_branch};
use super::{WorkDir, ask, git_busy, strings, text};
use crate::mirror::Who;
use crate::mirror::branch::{branch_ref, seen_key};
use aigit_core::error::Result;
use aigit_core::git::trailers;
use aigit_core::queue;
use aigit_core::store::{MAIN, Store};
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
    Ok(())
}

/// Finish any in-progress `following` (from a killed `followCommand`) or
/// resolved `merging` record, running `reached_main` on completion (W05 #2).
fn settle_in_progress(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    let mut progressed = matches!(
        wd.settle_follow(store, Who::Follow)?,
        FollowOutcome::CaughtUp
    );
    if let Some(m) = wd.state.merging.clone()
        && wd.state.unresolved.is_empty()
        && git_busy(&wd.gitdir).is_none()
    {
        let tree = wd.snapshot(store)?;
        if wd.finalize(store, &tree, Who::Follow)? == FinalizeOutcome::Done {
            reached_main(store, wd, Some(&tree), &m.main, true)?;
            progressed = true;
        }
    }
    Ok(progressed)
}

/// Whether this directory's baseline is no longer an ancestor of `main_now`
/// (main was rewritten/put back with git). Such directories must not be
/// auto-merged into a 2-parent merge commit carrying dropped commits (M3);
/// they stay on the existing `landings_dropped` / `carried` path instead.
fn baseline_rewritten(
    store: &Store,
    wd: &WorkDir,
    base: &str,
    head: &str,
    main_now: &str,
    prev_spread_seen: Option<&str>,
) -> Result<bool> {
    if base == head {
        return Ok(false);
    }
    if !aigit_core::dropped::carried(store, &[head.to_string()], main_now)?.is_empty() {
        return Ok(true);
    }
    if let Some(last_base) = wd.state.last_base.as_deref()
        && !store.git.is_ancestor(last_base, main_now).unwrap_or(true)
    {
        return Ok(true);
    }
    if let Some(prev) = prev_spread_seen
        && !store.git.is_ancestor(prev, main_now).unwrap_or(true)
        && store.git.is_ancestor(prev, head).unwrap_or(false)
    {
        return Ok(true);
    }
    for commit in store.git.log_first_parent(Some(base), head)? {
        if !trailers(&commit.message, aigit_core::trailers::VERSION).is_empty()
            || !trailers(&commit.message, aigit_core::trailers::REVERT).is_empty()
            || !trailers(&commit.message, aigit_core::trailers::ROLLBACK).is_empty()
        {
            return Ok(true);
        }
        for caught in trailers(&commit.message, aigit_core::trailers::CATCH_UP) {
            if !store.git.is_ancestor(&caught, main_now).unwrap_or(true) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Unified catch-up used by both `spread` and `mirror::align` (always runs
/// outside `branch.lock`; moving `refs/heads/<main>` goes through `mirror::advance`).
pub(crate) fn catch_up_outcome(
    store: &Store,
    wd: &mut WorkDir,
    expected_main_branch: Option<&str>,
    prev_spread_seen: Option<&str>,
) -> Result<CatchUpOutcome> {
    let main_ref = branch_ref(store);
    let (head, cur_branch) = wd.position()?;
    if let Some(want) = expected_main_branch
        && cur_branch.as_deref() != Some(want)
    {
        return Ok(CatchUpOutcome::Deferred);
    }
    let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
    if on_main && store.meta(&seen_key(store))?.as_deref() != Some(head.as_str()) {
        return Ok(CatchUpOutcome::Deferred);
    }
    let progressed = settle_in_progress(store, wd)?;
    wd.refresh_merging(store)?;
    wd.save_if_dirty()?;
    let or_caught_up = |other: CatchUpOutcome| {
        if progressed {
            CatchUpOutcome::CaughtUp
        } else {
            other
        }
    };
    if let Some(why) = wd.midway(true) {
        return Ok(or_caught_up(CatchUpOutcome::Blocked {
            why: Some(format!("检出它的目录 {} 里{why}", wd.root.display())),
            dirty: false,
            failed: true,
        }));
    }
    let Some(main_now) = store.git.ref_commit(MAIN)? else {
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    };
    let Ok(base) = wd.base_against(store, &main_now) else {
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    };
    if main_now == base {
        if wd.state.catch_up_error.clear() {
            wd.save()?;
        }
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    }
    let (head, cur_branch) = wd.position()?;
    if on_main
        && (cur_branch.as_deref() != Some(main_ref.as_str())
            || store.meta(&seen_key(store))?.as_deref() != Some(head.as_str())
            || !store.git.is_ancestor(&head, &main_now)?)
    {
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    }
    if baseline_rewritten(store, wd, &base, &head, &main_now, prev_spread_seen)? {
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    }
    // Actively worked-on landing (`WORKED_ON`, excluding `waiting` per acceptance #84).
    if let Some(change) = &wd.state.change {
        match ask(store, json!({"op": "status", "change": change})) {
            Ok(st) => {
                let state = st["queue"]["state"].as_str().unwrap_or("");
                if queue::is_worked_on(state) {
                    return Ok(or_caught_up(CatchUpOutcome::Deferred));
                }
            }
            Err(e) if e.code == "not_found" => {}
            Err(e) => return Err(e),
        }
    }
    apply_catch_up(store, wd, &base, &head, on_main, progressed)
}

fn apply_catch_up(
    store: &Store,
    wd: &mut WorkDir,
    base: &str,
    head: &str,
    on_main: bool,
    progressed: bool,
) -> Result<CatchUpOutcome> {
    let or_caught_up = |other: CatchUpOutcome| {
        if progressed {
            CatchUpOutcome::CaughtUp
        } else {
            other
        }
    };
    let had_trust = wd.state.index.is_some();
    let tree = wd.snapshot(store)?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_caught_up(CatchUpOutcome::Deferred));
    }
    if !strings(&m["conflicts"]).is_empty() {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_caught_up(CatchUpOutcome::Blocked {
            why: None,
            dirty: true,
            failed: false,
        }));
    }
    let written = store.changed_paths(&tree, &merged)?;
    let own: HashSet<String> = store
        .changed_paths(&text(&m["base_tree"]), &tree)?
        .into_iter()
        .collect();
    if written.iter().any(|path| own.contains(path)) {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_caught_up(CatchUpOutcome::Blocked {
            why: None,
            dirty: true,
            failed: false,
        }));
    }
    if on_main {
        let (now_head, now_branch) = wd.position()?;
        if now_branch.as_deref() != Some(branch_ref(store).as_str())
            || now_head != head
            || store.meta(&seen_key(store))?.as_deref() != Some(head)
            || !store.git.is_ancestor(head, &main)?
        {
            restore_trust(wd, had_trust, &tree, head, base)?;
            return Ok(or_caught_up(CatchUpOutcome::Deferred));
        }
    }
    if let Some(line) = wd.follow_command()? {
        let run = Following {
            main,
            base: base.to_string(),
            head: head.to_string(),
            branch: encode_branch(wd.branch()?),
            from: tree,
            to: merged,
        };
        return match wd.follow_by(store, &line, run)? {
            FollowOutcome::CaughtUp => Ok(CatchUpOutcome::CaughtUp),
            FollowOutcome::Blocked => Ok(or_caught_up(CatchUpOutcome::Blocked {
                why: wd.state.catch_up_error.message().map(str::to_string),
                dirty: false,
                failed: true,
            })),
            FollowOutcome::Deferred | FollowOutcome::Aborted => {
                Ok(or_caught_up(CatchUpOutcome::Busy))
            }
        };
    }
    match wd.apply(&tree, &merged) {
        Err(e) if e.code == "changed" && e.data["ignored"].is_array() => {
            return Ok(or_caught_up(CatchUpOutcome::Blocked {
                why: Some(e.message),
                dirty: false,
                failed: true,
            }));
        }
        Err(e) if e.code == "changed" => return Ok(or_caught_up(CatchUpOutcome::Deferred)),
        other => other?,
    }
    wd.merging_in(main.clone(), true)?;
    match wd.taken_in(store, &merged, &main, base)? {
        FinalizeOutcome::Done => Ok(CatchUpOutcome::CaughtUp),
        FinalizeOutcome::Busy => Ok(or_caught_up(CatchUpOutcome::Busy)),
        FinalizeOutcome::Moved => Ok(or_caught_up(CatchUpOutcome::Deferred)),
    }
}
