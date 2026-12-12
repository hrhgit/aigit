//! Bringing new main to idle work directories (`spread`) using a single
//! persisted CLI state key (`cli/state.db`): `spread_seen` (the main commit
//! last spread).
//!
//! Whether `spread` is needed is always computed from one rule: `aigit.follow`
//! is enabled and `refs/aigit/main` differs from `spread_seen` (a missing key
//! counts as needing spread — "没有时当没铺过，重铺一遍" — so losing
//! `cli/state.db` or opening a fresh center never skips spreading).
use super::catch_up::{CatchUpOutcome, catch_up_outcome};
use super::origin::is_tracked_dir;
use super::worktree;
use super::{LOCK as WORK_LOCK, TryOpen, WorkDir};
use crate::center::Center;
use crate::mirror::{
    self,
    branch::{branch_ref, follows, seen_key},
};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard, test_pause};
use std::path::{Path, PathBuf};

/// The main that was last carried to the idle work directories (`spread`).
pub(crate) const SPREAD_SEEN: &str = "spread_seen";
const SPREAD_LOCK: &str = "spread.lock";

/// Transient lock that forced `spread` or `mirror::align` to skip a directory
/// or branch. Probed after releasing `runner.lock` so a concurrent unlock is
/// never lost without needing a separate `runner.kick` marker file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BusyLock {
    /// OS flock file (`aigit-work.lock`, `branch.lock`): free when `try_take` succeeds.
    Flock(PathBuf),
    /// Git dot-lock file (`index.lock`, `<ref>.lock`, `packed-refs.lock`): free when absent.
    DotLock(PathBuf),
    /// Lock had already vanished by the time the failure returned; re-check once.
    AlreadyFreed,
}

impl BusyLock {
    pub(crate) fn is_free(&self) -> bool {
        match self {
            BusyLock::Flock(path) => {
                platform::lock_at(path).is_ok_and(|f| matches!(platform::try_take(&f), Ok(true)))
            }
            BusyLock::DotLock(path) => !path.exists(),
            BusyLock::AlreadyFreed => true,
        }
    }

    pub(crate) fn detect(center: &Center, gitdir: &Path, branch: Option<&str>) -> BusyLock {
        let branch_lock = center.lock_path("branch.lock");
        if platform::lock_at(&branch_lock)
            .is_ok_and(|f| matches!(platform::try_take(&f), Ok(false)))
        {
            return BusyLock::Flock(branch_lock);
        }
        let idx = gitdir.join("index.lock");
        if idx.exists() {
            return BusyLock::DotLock(idx);
        }
        if let Some(b) = branch {
            let rlock = center.git.common.join(format!("{b}.lock"));
            if rlock.exists() {
                return BusyLock::DotLock(rlock);
            }
        } else {
            let hlock = gitdir.join("HEAD.lock");
            if hlock.exists() {
                return BusyLock::DotLock(hlock);
            }
        }
        let packed = center.git.common.join("packed-refs.lock");
        if packed.exists() {
            return BusyLock::DotLock(packed);
        }
        BusyLock::AlreadyFreed
    }
}

/// Single pure decision for whether `spread` is needed: returns
/// `(previous_spread_seen, current_main)` when `aigit.follow` is on and
/// `refs/aigit/main` exists and differs from `spread_seen`.
fn due(center: &Center, known_main: Option<&str>) -> Result<Option<(Option<String>, String)>> {
    if !follows(center) {
        return Ok(None);
    }
    let main = match known_main {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => match center.git.ref_commit(MAIN)? {
            Some(m) => m,
            None => return Ok(None),
        },
    };
    let seen = center.cli.get(SPREAD_SEEN)?;
    Ok((seen.as_deref() != Some(main.as_str())).then_some((seen, main)))
}

/// Whether idle work directories need a `spread` pass.
pub(crate) fn needs_spread(center: &Center) -> Result<bool> {
    needs_spread_at(center, None)
}

/// Same as `needs_spread`, reusing an already-known `refs/aigit/main` commit.
pub(crate) fn needs_spread_at(center: &Center, known_main: Option<&str>) -> Result<bool> {
    Ok(due(center, known_main)?.is_some())
}

/// All live tracked worktree gitdirs under `center` (by `aigit-dir-id`, with
/// `aigit-work.json` fallback, matching `aigit dirs`, W14/W26).
pub(crate) fn enlisted_gitdirs(center: &Center) -> Result<Vec<PathBuf>> {
    Ok(worktree::list(center)?
        .into_iter()
        .filter(|wt| is_tracked_dir(&wt.gitdir))
        .map(|wt| wt.gitdir)
        .collect())
}

/// Result of one non-blocking `spread` pass.
#[derive(Debug, Default)]
pub struct SpreadOutcome {
    pub brought: Vec<String>,
    /// At least one enlisted worktree was skipped due to a transient lock
    /// (`aigit-work.lock`, git ref lock, `index.lock`, or `branch.lock`), so
    /// `spread_seen` was intentionally not advanced.
    pub skipped_busy: bool,
    /// Specific transient locks observed during this pass (for post-unlock recheck).
    pub busy_locks: Vec<BusyLock>,
    /// Enlisted worktree gitdirs observed during this pass (detects concurrent `connect`).
    pub enlisted: Vec<PathBuf>,
    /// The `refs/aigit/main` commit inspected at the start of this pass, if one ran.
    pub start_main: Option<String>,
}

/// Route an enlisted worktree checked out on `aigit.main` through the single
/// unified [`mirror::follow_main_checkout`] path so `spread` and `mirror::align`
/// preserve staged edits and record `branch_note` identically. Returns `Ok(true)`
/// when the worktree is on `main_ref` (handled), `Ok(false)` otherwise.
fn spread_main_checkout(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    start_main: &str,
    brought: &mut Vec<String>,
    skipped_busy: &mut bool,
    busy_locks: &mut Vec<BusyLock>,
) -> Result<bool> {
    let (head, cur_branch) = wd.position()?;
    if cur_branch.as_deref() != Some(main_ref) {
        return Ok(false);
    }
    if center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(true);
    }
    let Some(main_now) = center.git.ref_commit(MAIN)? else {
        return Ok(true);
    };
    let has_in_progress = wd.state.following.is_some() || wd.state.merging.is_some();
    if head == main_now && !has_in_progress {
        if wd.state.catch_up_error.clear() {
            wd.state_dirty.set(true);
        }
        let _ = super::done::close_if_done_at_main(center, wd, &main_now);
        let _ = wd.save_if_dirty();
        return Ok(true);
    }
    if !center.git.is_ancestor(&head, &main_now)? {
        return Ok(true);
    }
    let res = match mirror::follow_main_checkout(center, wd, main_ref, &main_now, &head) {
        Ok(res) => res,
        Err(e) => {
            wd.state
                .catch_up_error
                .set(e.message, start_main.to_string());
            let _ = wd.save();
            return Ok(true);
        }
    };
    if let Some(root) = res.caught_up {
        brought.push(root.to_string_lossy().into_owned());
    }
    if let Some(lock) = res.busy {
        *skipped_busy = true;
        busy_locks.push(lock);
    }
    Ok(true)
}

/// Single non-blocking pass over live enlisted worktrees (skipping any directory
/// in `skip`, e.g. a main checkout whose `followCommand` already failed in `align`).
///
/// Reads `main` once at the start under `spread.lock` and advances `spread_seen`
/// via CAS to that starting main commit on completion — unless at least one
/// directory was skipped due to a transient lock (`skipped_busy`), in which case
/// `spread_seen` stays behind for the next runner kick. If main moved during the
/// pass, `needs_spread` remains true and the runner performs another round.
pub fn spread(center: &Center, skip: &[PathBuf]) -> Result<SpreadOutcome> {
    if due(center, None)?.is_none() {
        return Ok(SpreadOutcome::default());
    }
    let _lock = LockGuard::take(&center.lock_path(SPREAD_LOCK))?;
    let Some((start_seen, start_main)) = due(center, None)? else {
        return Ok(SpreadOutcome::default());
    };
    test_pause("spread");
    let main_ref = branch_ref(center);
    let mut brought = vec![];
    let mut skipped_busy = false;
    let mut busy_locks = vec![];
    let mut enlisted = vec![];
    // Pre-fetch all open changes once for this spread pass so every idle
    // worktree reuses one cached snapshot (0 extra `op: "changes"` per dir, F49).
    let worktrees = worktree::list(center)?;
    if worktrees.iter().any(|wt| is_tracked_dir(&wt.gitdir)) {
        let _ = center.fetch_attached();
    }
    for wt in worktrees {
        if !is_tracked_dir(&wt.gitdir) {
            continue;
        }
        enlisted.push(wt.gitdir.clone());
        if skip.iter().any(|p| p == &wt.root) {
            continue;
        }
        let wt_gitdir = wt.gitdir.clone();
        let wt_branch = wt.branch.clone();
        let mut wd = match WorkDir::open_if_free_at(center, wt.root.clone(), wt.gitdir)? {
            TryOpen::Free(wd) => wd,
            TryOpen::CommandBusy => {
                skipped_busy = true;
                busy_locks.push(BusyLock::Flock(wt_gitdir.join(WORK_LOCK)));
                continue;
            }
            TryOpen::Occupied => continue,
        };
        if wt_branch.as_deref() == Some(main_ref.as_str())
            && spread_main_checkout(
                center,
                &mut wd,
                &main_ref,
                &start_main,
                &mut brought,
                &mut skipped_busy,
                &mut busy_locks,
            )?
        {
            continue;
        }
        match catch_up_outcome(center, &mut wd) {
            Ok(walk) => {
                if walk.progressed {
                    brought.push(wt.root.to_string_lossy().into_owned());
                }
                if let Some(e) = walk.error {
                    if e.code == "busy" {
                        skipped_busy = true;
                        busy_locks.push(BusyLock::detect(center, &wt_gitdir, wt_branch.as_deref()));
                    } else {
                        wd.state.catch_up_error.set(e.message, start_main.clone());
                        let _ = wd.save();
                    }
                } else if matches!(walk.outcome, CatchUpOutcome::Busy) {
                    skipped_busy = true;
                    busy_locks.push(BusyLock::detect(center, &wt_gitdir, wt_branch.as_deref()));
                }
            }
            Err(e) if e.code == "busy" => {
                skipped_busy = true;
                busy_locks.push(BusyLock::detect(center, &wt_gitdir, wt_branch.as_deref()));
            }
            Err(e) => {
                wd.state.catch_up_error.set(e.message, start_main.clone());
                let _ = wd.save();
            }
        }
    }
    test_pause("spread_before_seen");
    if !skipped_busy {
        let _ = center
            .cli
            .cas(SPREAD_SEEN, start_seen.as_deref(), &start_main)?;
    }
    Ok(SpreadOutcome {
        brought,
        skipped_busy,
        busy_locks,
        enlisted,
        start_main: Some(start_main),
    })
}
