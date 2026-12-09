//! Aligning `refs/aigit/main` and the mirrored `aigit.main` branch:
//! orchestrating intake (`mirror::intake`) and bringing `aigit.main` forward
//! to follow main via `mirror::branch::advance`.
//!
//! Global lock order across the whole CLI is strictly:
//! `aigit-work.lock -> branch.lock -> SQLite write`.
use super::branch::{Advance, AdvanceOutcome, Checkout, Who, advance, branch_lock};
use super::intake::{Looked, take_in};
use super::state::{Note, branch_at, branch_ref, follows, note_for, set_note};
use crate::workdir::catch_up::{CatchUpOutcome, catch_up_outcome};
use crate::workdir::spread::{SPREAD_SEEN, owe_spread, spread_owed};
use crate::workdir::worktree::{self, CheckedOut, Worktree};
use crate::workdir::{TryOpen, WorkDir, after_main_checkout_ff, ask};
use aigit_core::error::Result;
use aigit_core::queue;
use aigit_core::store::{MAIN, Store};
use serde_json::json;
use std::cell::Cell;
use std::path::PathBuf;

pub(crate) use super::intake::ensure_intake_synced;

/// Result of `align`: reports any enlisted main checkout brought forward, and any
/// enlisted main checkout where catch-up already failed in this pass (so `run_queue`'s
/// `spread` does not run `followCommand` a second time).
#[derive(Default, Debug, Clone)]
pub struct AlignResult {
    pub brought: Option<PathBuf>,
    pub failed: Option<PathBuf>,
}

/// Record `spread_owed` when `refs/aigit/main` moved ahead of `spread_seen`.
fn maybe_owe_spread(
    store: &Store,
    after_batch: bool,
    looked: &Looked,
    spread: &Cell<bool>,
) -> Result<()> {
    if after_batch {
        return Ok(());
    }
    let Some(cur_main) = looked.main.as_deref() else {
        return Ok(());
    };
    let need_spread = if looked.moved {
        true
    } else {
        let seen = store.meta(SPREAD_SEEN)?;
        if seen.as_deref() != Some(cur_main) && !spread_owed(store) {
            seen.as_deref()
                .is_none_or(|s| store.git.is_ancestor(s, cur_main).unwrap_or(false))
        } else {
            false
        }
    };
    if need_spread {
        owe_spread(store)?;
        spread.set(true);
    }
    Ok(())
}

fn change_worked_on(store: &Store, wd: &WorkDir) -> Result<bool> {
    let Some(change) = wd.state.change.as_deref() else {
        return Ok(false);
    };
    let st = ask(store, json!({"op": "status", "change": change}))?;
    Ok(queue::is_worked_on(
        st["queue"]["state"].as_str().unwrap_or(""),
    ))
}

/// Target `(branch_ref, main_sha, branch_sha)` for one follow attempt.
struct Target<'a> {
    name: &'a str,
    main: &'a str,
    branch: &'a str,
}

fn record_blocked(
    store: &Store,
    wd: &WorkDir,
    target: &Target<'_>,
    why: &str,
    dirty: bool,
    failed: bool,
) -> Result<()> {
    let _ = advance(
        store,
        Advance {
            branch: target.name,
            from: target.branch,
            to: target.main,
            checkout: Some(Checkout::RecordBlocked {
                wd,
                why,
                dirty,
                failed,
            }),
            who: Who::Follow,
            message: "aigit: follow main",
            sync_seen: true,
            lock_held: false,
        },
    )?;
    Ok(())
}

fn follow_via_catch_up(
    store: &Store,
    wd: &mut WorkDir,
    root: PathBuf,
    target: &Target<'_>,
    fallback_why: Option<String>,
) -> Result<AlignResult> {
    match catch_up_outcome(store, wd, Some(target.name)) {
        Ok(CatchUpOutcome::Brought) => Ok(AlignResult {
            brought: Some(root),
            failed: None,
        }),
        Ok(CatchUpOutcome::Deferred | CatchUpOutcome::Busy) => Ok(AlignResult::default()),
        Ok(CatchUpOutcome::Blocked { why, dirty, failed }) => {
            let note_why = why.or(fallback_why).unwrap_or_else(|| {
                format!(
                    "主检出 {} 有没提交的修改，暂时无法自动跟上主干；在那里运行 aigit sync 跟上",
                    root.display()
                )
            });
            record_blocked(store, wd, target, &note_why, dirty, failed)?;
            Ok(AlignResult {
                brought: None,
                failed: failed.then_some(root),
            })
        }
        Err(e) if e.code == "busy" => Ok(AlignResult::default()),
        Err(e) => {
            let transient = e.code == "worktree_missing";
            let msg = e.message.clone();
            wd.state
                .catch_up_error
                .set(msg.clone(), target.main.to_string());
            let _ = wd.save();
            if !transient {
                record_blocked(store, wd, target, &msg, false, true)?;
            }
            Ok(AlignResult {
                brought: None,
                failed: Some(root),
            })
        }
    }
}

/// Phase 2: bring a checked-out `aigit.main` work directory forward.
/// Acquires `aigit-work.lock` FIRST, then enters `branch::advance` (global lock order).
fn follow_checked_out(store: &Store, wt: Worktree, target: &Target<'_>) -> Result<AlignResult> {
    let TryOpen::Free(mut wd) = WorkDir::open_if_free_at(store, wt.root.clone(), wt.gitdir)? else {
        return Ok(AlignResult::default());
    };
    let enlisted = wd.is_enlisted();
    let by_program = wd.follow_command()?.is_some();
    let skip_ff =
        enlisted && (by_program || wd.state.following.is_some() || wd.state.merging.is_some());
    if skip_ff {
        return follow_via_catch_up(store, &mut wd, wt.root, target, None);
    }
    if enlisted && change_worked_on(store, &wd)? {
        return Ok(AlignResult::default());
    }
    let outcome = advance(
        store,
        Advance {
            branch: target.name,
            from: target.branch,
            to: target.main,
            checkout: Some(Checkout::Worktree {
                wd: &wd,
                journal: false,
                record_dirty_note: !enlisted,
            }),
            who: Who::Follow,
            message: "aigit: follow main",
            sync_seen: true,
            lock_held: false,
        },
    )?;
    match outcome {
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => {
            if !enlisted {
                return Ok(AlignResult::default());
            }
            if let Err(e) = after_main_checkout_ff(store, &mut wd, target.branch, target.main) {
                wd.state
                    .catch_up_error
                    .set(e.message, target.main.to_string());
                let _ = wd.save();
            }
            Ok(AlignResult {
                brought: Some(wt.root),
                failed: None,
            })
        }
        AdvanceOutcome::Blocked { why, dirty: true } if enlisted => {
            follow_via_catch_up(store, &mut wd, wt.root, target, Some(why))
        }
        AdvanceOutcome::Blocked { dirty: false, .. } if enlisted => Ok(AlignResult {
            brought: None,
            failed: Some(wt.root),
        }),
        AdvanceOutcome::Blocked { .. }
        | AdvanceOutcome::Moved { .. }
        | AdvanceOutcome::Busy { .. } => Ok(AlignResult::default()),
    }
}

/// One pass of `align`. Returns `(moved_to_main, pass_result)`.
fn align_pass(
    store: &Store,
    after_batch: bool,
    spread: &Cell<bool>,
) -> Result<(Option<String>, AlignResult)> {
    let Some(looked) = take_in(store, false)? else {
        return Ok((None, AlignResult::default()));
    };
    if !follows(store) {
        return Ok((None, AlignResult::default()));
    }
    maybe_owe_spread(store, after_batch, &looked, spread)?;
    let Some((main, branch)) = looked.behind else {
        return Ok((None, AlignResult::default()));
    };
    if !after_batch && (store.has_queue_work()? || note_for(store, &main, &branch).is_some()) {
        return Ok((None, AlignResult::default()));
    }
    if !store.git.is_ancestor(&branch, &main)? {
        if let Some(_turn) = branch_lock(store, false)? {
            let why = "主干被直接挪到了这个分支没有的位置，而分支只会被往前带。要让分支过去，在检出它的目录里运行 git reset --keep aigit/main";
            set_note(
                store,
                (&main, &branch),
                Note {
                    kind: "apart",
                    reason: None,
                    paths: &[],
                    why,
                    dir: None,
                    dirty: false,
                    failed: true,
                },
            )?;
        }
        return Ok((None, AlignResult::default()));
    }
    let name = branch_ref(store);
    match worktree::checked_out(store, &name)? {
        CheckedOut::Nowhere => {
            let out = advance(
                store,
                Advance {
                    branch: &name,
                    from: &branch,
                    to: &main,
                    checkout: None,
                    who: Who::Follow,
                    message: "aigit: follow main",
                    sync_seen: true,
                    lock_held: false,
                },
            )?;
            let moved = matches!(out, AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere);
            Ok((moved.then_some(main), AlignResult::default()))
        }
        CheckedOut::Unreachable { why } => {
            worktree::warn_unreachable_once(std::path::Path::new(&name), &why);
            Ok((None, AlignResult::default()))
        }
        CheckedOut::Live(wt) => {
            let target = Target {
                name: &name,
                main: &main,
                branch: &branch,
            };
            let pass = follow_checked_out(store, wt, &target)?;
            let moved =
                pass.brought.is_some() || branch_at(store)?.as_deref() == Some(main.as_str());
            Ok((moved.then_some(main), pass))
        }
    }
}

/// Align `refs/aigit/main` and `refs/heads/<main>`. Never waits on `branch.lock`
/// (`Who::Follow` returns immediately when busy). When `after_batch` is `true` and
/// a newer landing arrived while we were advancing (e.g. during a slow hook), loops
/// so the branch finishes at the newest main without holding up landings.
pub fn align(store: &Store, after_batch: bool, spread: &Cell<bool>) -> Result<AlignResult> {
    let mut result = AlignResult::default();
    let max_passes = if after_batch { 4 } else { 1 };
    for _ in 0..max_passes {
        let (moved_main, pass) = align_pass(store, after_batch, spread)?;
        if pass.brought.is_some() {
            result.brought = pass.brought;
        }
        if pass.failed.is_some() {
            result.failed = pass.failed;
        }
        let Some(main) = moved_main else {
            break;
        };
        if !after_batch || store.git.ref_commit(MAIN)?.as_deref() == Some(main.as_str()) {
            break;
        }
    }
    Ok(result)
}
