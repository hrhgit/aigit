//! Aligning `refs/aigit/main` and the mirrored `aigit.main` branch:
//! orchestrating intake (`mirror::intake`) and bringing `aigit.main` forward
//! to follow main via `mirror::branch::advance`.
//!
//! Global lock order across the whole CLI is strictly:
//! `aigit-work.lock -> branch.lock -> SQLite write`.
use super::branch::{Advance, AdvanceOutcome, Checkout, Who, advance, branch_lock};
use super::intake::{moved_back, take_in};
use super::state::{
    Note, branch_at, branch_ref, follows, note_for, raw_note_for, seen_and_note, set_note,
};
use crate::center::Center;
use crate::follow::BusyLock;
use crate::queue;
use crate::workdir::catch_up::{CatchUpOutcome, catch_up_step, change_worked_on};
use crate::workdir::follow_steps::{FollowSteps, Target as FollowTarget};
use crate::workdir::worktree::{self, CheckedOut, Worktree};
use crate::workdir::{LOCK as WORK_LOCK, TryOpen, WorkDir, hold};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const ALIGN_WAIT_LIMIT: Duration = Duration::from_millis(1500);
const ALIGN_WAIT_STEPS_MS: &[u64] = &[2, 4, 8, 15];
const ALIGN_REKICK: Duration = Duration::from_millis(500);

pub(crate) use super::intake::ensure_intake_synced;

/// Caller context for `align`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignMode {
    /// Foreground command startup: handle branch resets/rewrites and report once to stderr.
    Foreground,
    /// Background worker startup (`queue run` / `plugin run`): leave resets/rewrites
    /// untouched for the next foreground command so the stderr notice is not lost in logs.
    Background,
    /// Post-batch runner pass (`queue run` after a batch): leave resets/rewrites untouched,
    /// bypass cached blocked notes, and retry if new landings arrive during advancing.
    AfterBatch,
}

/// Result of `align`: reports any enlisted main checkout caught up to main, and any
/// enlisted main checkout where catch-up already failed in this pass (so `follow`'s
/// `spread` does not run `followCommand` a second time).
#[derive(Default, Debug, Clone)]
pub struct AlignResult {
    pub caught_up: Option<PathBuf>,
    pub failed: Option<PathBuf>,
    /// Transient lock that blocked alignment during this pass (for runner recheck).
    pub(crate) busy: Option<BusyLock>,
}

impl AlignResult {
    fn merge(&mut self, other: Self) {
        if other.caught_up.is_some() {
            self.caught_up = other.caught_up;
        }
        if other.failed.is_some() {
            self.failed = other.failed;
        }
        if other.busy.is_some() {
            self.busy = other.busy;
        }
    }
}

/// Whether `aigit.main` is behind `refs/aigit/main` and eligible for automatic
/// alignment (fast path: returns `false` without SQL or worktree checks when
/// `branch == main` or `aigit.follow` is off).
pub fn needs_align(center: &Center, known_main: Option<&str>) -> Result<bool> {
    if !follows(center) {
        return Ok(false);
    }
    let Some(branch) = branch_at(center)? else {
        return Ok(false);
    };
    let main = match known_main {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => match center.git.ref_commit(MAIN)? {
            Some(m) => m,
            None => return Ok(false),
        },
    };
    if branch == main {
        return Ok(false);
    }
    let (seen, raw_note) = seen_and_note(center)?;
    if raw_note_for(center, raw_note.as_deref(), &main, &branch)
        || moved_back(center, seen.as_deref(), &branch).is_some()
        || !center.git.is_ancestor(&branch, &main)?
    {
        return Ok(false);
    }
    match worktree::checked_out(center, &branch_ref(center))? {
        CheckedOut::Nowhere => Ok(true),
        CheckedOut::Unreachable { .. } => Ok(false),
        CheckedOut::Live(wt) => Ok(!hold::held(&wt.gitdir)),
    }
}

/// Target `(branch_ref, main_sha, branch_sha)` for one follow attempt.
struct Target<'a> {
    name: &'a str,
    main: &'a str,
    branch: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn record_blocked(
    center: &Center,
    wd: &WorkDir,
    target: &Target<'_>,
    trunk_main: &str,
    why: &str,
    paths: &[String],
    dirty: bool,
    failed: bool,
) -> Result<()> {
    let _ = advance(
        center,
        Advance {
            branch: target.name,
            from: target.branch,
            to: trunk_main,
            checkout: Some(Checkout::RecordBlocked {
                wd,
                why,
                paths,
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
    center: &Center,
    wd: &mut WorkDir,
    root: PathBuf,
    target: &Target<'_>,
    trunk_main: &str,
    step: &FollowTarget,
    fallback_why: Option<String>,
) -> Result<AlignResult> {
    match catch_up_step(center, wd, target.name, true, target.branch, step) {
        Ok(CatchUpOutcome::CaughtUp) => Ok(AlignResult {
            caught_up: Some(root),
            failed: None,
            busy: None,
        }),
        Ok(CatchUpOutcome::Deferred) => Ok(AlignResult::default()),
        Ok(CatchUpOutcome::Busy) => Ok(AlignResult {
            busy: Some(BusyLock::detect(center, &wd.gitdir, Some(target.name))),
            ..AlignResult::default()
        }),
        Ok(CatchUpOutcome::Blocked {
            why,
            dirty,
            failed,
            files,
        }) => {
            let note_why = why.or(fallback_why).unwrap_or_else(|| {
                format!(
                    "主检出 {} 有没提交的修改，暂时无法自动跟上主干；在那里运行 aigit sync 跟上",
                    root.display()
                )
            });
            record_blocked(
                center, wd, target, trunk_main, &note_why, &files, dirty, failed,
            )?;
            Ok(AlignResult {
                caught_up: None,
                failed: failed.then_some(root),
                busy: None,
            })
        }
        Err(e) if e.code == "busy" => Ok(AlignResult {
            busy: Some(BusyLock::detect(center, &wd.gitdir, Some(target.name))),
            ..AlignResult::default()
        }),
        Err(e) => {
            let transient = e.code == "worktree_missing";
            let msg = e.message.clone();
            wd.state
                .catch_up_error
                .set(msg.clone(), trunk_main.to_string());
            let _ = wd.save();
            if !transient {
                record_blocked(center, wd, target, trunk_main, &msg, &[], false, true)?;
            }
            Ok(AlignResult {
                caught_up: None,
                failed: Some(root),
                busy: None,
            })
        }
    }
}

/// Single unified path to bring a checked-out `aigit.main` worktree forward
/// from `branch` to `main`. Shared by `mirror::align` and `follow::spread` so
/// both preserve non-conflicting staged index edits (`read-tree -m -u`) and
/// record `branch_note` identically when blocked.
///
/// Caller MUST already hold `wd`'s `aigit-work.lock` (global lock order:
/// `aigit-work.lock -> branch.lock -> SQLite write`).
pub(crate) fn follow_main_checkout(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    main: &str,
    branch: &str,
) -> Result<AlignResult> {
    let mut result = AlignResult::default();
    if wd.state.following.is_some() || wd.state.merging.is_some() {
        let settled = crate::workdir::catch_up::settle_in_progress(center, wd)?;
        if settled && (wd.is_enlisted() || wd.state.change.is_some()) {
            result.caught_up = Some(wd.root.clone());
        }
    }
    let head = wd.head()?;
    if head != branch && !center.git.is_ancestor(branch, &head)? {
        return Ok(result);
    }
    let branch = head.as_str();
    let steps = FollowSteps::for_dir(center, wd, branch, main)?;
    steps.walk(branch, |from, to| {
        let step = follow_checkout_step(center, wd, main_ref, main, to, from)?;
        result.merge(step);
        Ok(if wd.head()? == to.commit {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        })
    })?;
    Ok(result)
}

fn follow_checkout_step(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    trunk_main: &str,
    step: &FollowTarget,
    branch: &str,
) -> Result<AlignResult> {
    let main = step.commit.as_str();
    let target = Target {
        name: main_ref,
        main,
        branch,
    };
    let root = wd.root.clone();
    let enlisted = wd.is_enlisted() || wd.state.change.is_some();
    let by_program = wd.follow_command()?.is_some();
    let skip_ff =
        enlisted && (by_program || wd.state.following.is_some() || wd.state.merging.is_some());
    if skip_ff {
        return follow_via_catch_up(center, wd, root, &target, trunk_main, step, None);
    }
    if enlisted && change_worked_on(center, wd)? {
        return Ok(AlignResult::default());
    }
    let outcome = advance(
        center,
        Advance {
            branch: target.name,
            from: target.branch,
            to: target.main,
            checkout: Some(Checkout::Worktree {
                wd,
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
            Ok(AlignResult {
                caught_up: Some(root),
                failed: None,
                busy: None,
            })
        }
        AdvanceOutcome::Blocked { why, dirty: true } if enlisted => {
            follow_via_catch_up(center, wd, root, &target, trunk_main, step, Some(why))
        }
        AdvanceOutcome::Blocked { dirty: false, .. } if enlisted => Ok(AlignResult {
            caught_up: None,
            failed: Some(root),
            busy: None,
        }),
        AdvanceOutcome::Busy { .. } => Ok(AlignResult {
            busy: Some(BusyLock::detect(center, &wd.gitdir, Some(target.name))),
            ..AlignResult::default()
        }),
        AdvanceOutcome::Blocked { .. } | AdvanceOutcome::Moved { .. } => Ok(AlignResult::default()),
    }
}

/// Phase 2: bring a checked-out `aigit.main` work directory forward.
/// Acquires `aigit-work.lock` FIRST, then enters `follow_main_checkout`.
fn follow_checked_out(center: &Center, wt: Worktree, target: &Target<'_>) -> Result<AlignResult> {
    let wt_gitdir = wt.gitdir.clone();
    let mut wd = match WorkDir::open_if_free_at(center, wt.root.clone(), wt.gitdir)? {
        TryOpen::Free(wd) => wd,
        TryOpen::CommandBusy => {
            return Ok(AlignResult {
                busy: Some(BusyLock::Flock(wt_gitdir.join(WORK_LOCK))),
                ..AlignResult::default()
            });
        }
        TryOpen::Occupied => return Ok(AlignResult::default()),
    };
    follow_main_checkout(center, &mut wd, target.name, target.main, target.branch)
}

/// One pass of `align`. Returns `(moved_to_main, pass_result)`.
fn align_pass(
    center: &Center,
    mode: AlignMode,
    fetch_attached: bool,
    readonly: bool,
) -> Result<(Option<String>, AlignResult)> {
    let defer_rewrite = mode != AlignMode::Foreground;
    let after_batch = mode == AlignMode::AfterBatch;
    let Some(looked) = take_in(center, false, defer_rewrite, fetch_attached, readonly, None)?
    else {
        return Ok((
            None,
            AlignResult {
                busy: Some(BusyLock::Flock(center.lock_path("branch.lock"))),
                ..AlignResult::default()
            },
        ));
    };
    if !follows(center) {
        return Ok((None, AlignResult::default()));
    }
    let Some((main, branch)) = looked.behind else {
        return Ok((None, AlignResult::default()));
    };
    if !after_batch && (queue::has_work(center)? || note_for(center, &main, &branch).is_some()) {
        return Ok((None, AlignResult::default()));
    }
    if !center.git.is_ancestor(&branch, &main)? {
        if let Some(_turn) = branch_lock(center, false)? {
            let why = "主干被直接挪到了这个分支没有的位置，而分支只会被往前带。要让分支过去，在检出它的目录里运行 git reset --keep aigit/main";
            set_note(
                center,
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
    let name = branch_ref(center);
    match worktree::checked_out(center, &name)? {
        CheckedOut::Nowhere => {
            let out = advance(
                center,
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
            let busy = matches!(out, AdvanceOutcome::Busy { .. })
                .then(|| BusyLock::detect(center, &center.git.common, Some(&name)));
            Ok((
                moved.then_some(main),
                AlignResult {
                    busy,
                    ..AlignResult::default()
                },
            ))
        }
        CheckedOut::Unreachable { gitdir, why } => {
            worktree::warn_unreachable_once(&gitdir, &why);
            Ok((None, AlignResult::default()))
        }
        CheckedOut::Live(wt) => {
            if readonly
                && (wt.gitdir.join(crate::workdir::write::WORK_JOURNAL).exists()
                    || WorkDir::blocks_readonly_align(&wt.gitdir))
            {
                return Ok((None, AlignResult::default()));
            }
            let target = Target {
                name: &name,
                main: &main,
                branch: &branch,
            };
            let pass = follow_checked_out(center, wt, &target)?;
            let moved =
                pass.caught_up.is_some() || branch_at(center)?.as_deref() == Some(main.as_str());
            Ok((moved.then_some(main), pass))
        }
    }
}

/// Align `refs/aigit/main` and `refs/heads/<main>`. Never waits on `branch.lock`
/// (`Who::Follow` returns immediately when busy). In [`AlignMode::AfterBatch`],
/// loops when a newer landing arrived while advancing (e.g. during a slow hook)
/// so the branch finishes at the newest main without holding up landings.
pub fn align(center: &Center, mode: AlignMode) -> Result<AlignResult> {
    align_prepare(center, mode, false)
}

/// Align as part of `CenterSession::prepare`: when `fetch_attached` is true,
/// coalesces `refs/aigit/main` lookup with `close_gone`'s `op: "changes"` read.
pub fn align_prepare(
    center: &Center,
    mode: AlignMode,
    fetch_attached: bool,
) -> Result<AlignResult> {
    align_prepare_opts(center, mode, fetch_attached, false)
}

/// Align as part of `CenterSession::prepare`: when `readonly` is true
/// (`aigit status`), skips pending write-journal recovery (W22).
pub fn align_prepare_opts(
    center: &Center,
    mode: AlignMode,
    fetch_attached: bool,
    readonly: bool,
) -> Result<AlignResult> {
    let after_batch = mode == AlignMode::AfterBatch;
    let mut result = AlignResult::default();
    let max_passes = if after_batch { 4 } else { 1 };
    for pass_idx in 0..max_passes {
        let (moved_main, pass) =
            align_pass(center, mode, fetch_attached && pass_idx == 0, readonly)?;
        result.merge(pass);
        let Some(main) = moved_main else {
            break;
        };
        if !after_batch || center.git.ref_commit(MAIN)?.as_deref() == Some(main.as_str()) {
            break;
        }
    }
    Ok(result)
}

/// Whether `aigit.main` has reached (or passed) `target`, or has already
/// settled into a non-alignable state (blocked note recorded, held, diverged,
/// missing/bad ref, or `aigit.follow = false`).
fn aligned_or_settled(center: &Center, target: &str) -> bool {
    let branch = match branch_at(center) {
        Ok(Some(b)) => b,
        Ok(None) | Err(_) => return true,
    };
    if branch == target || center.git.is_ancestor(target, &branch).unwrap_or(false) {
        return true;
    }
    if !center.git.is_ancestor(&branch, target).unwrap_or(false) {
        return true;
    }
    let cur_main = center.git.ref_commit(MAIN).ok().flatten();
    !needs_align(center, cur_main.as_deref()).unwrap_or(false)
}

/// After a foreground `land` or `revert` lands `target` on `refs/aigit/main`,
/// kick the background runner early and wait up to `ALIGN_WAIT_LIMIT` for
/// `aigit.main` and the main checkout to align.
///
/// Alignment stays in the background runner so a slow git hook in the main
/// checkout never stalls landings indefinitely (Acceptance #102), while normal
/// landings (~15 ms) return with `main` and its files already aligned.
pub fn wait_aligned(center: &Center, target: &str) {
    if target.is_empty() || !follows(center) || std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return;
    }
    if aligned_or_settled(center, target) {
        return;
    }
    queue::kick(center);
    let deadline = Instant::now() + ALIGN_WAIT_LIMIT;
    let mut last_kick = Instant::now();
    let mut step_idx = 0usize;
    while Instant::now() < deadline {
        center.done();
        let ms = ALIGN_WAIT_STEPS_MS[step_idx.min(ALIGN_WAIT_STEPS_MS.len() - 1)];
        step_idx += 1;
        std::thread::sleep(Duration::from_millis(ms));
        if aligned_or_settled(center, target) {
            return;
        }
        if last_kick.elapsed() >= ALIGN_REKICK {
            queue::kick(center);
            last_kick = Instant::now();
        }
    }
}
