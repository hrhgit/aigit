//! Bringing new main to idle work directories (`spread`) using a single
//! persisted CLI state key (`cli/state.db`): `spread_seen` (the main commit
//! last spread).
//!
//! Whether `spread` is needed is always computed from one rule: `aigit.follow`
//! is enabled and `refs/aigit/main` differs from `spread_seen` (a missing key
//! counts as needing spread — "没有时当没铺过，重铺一遍" — so losing
//! `cli/state.db` or opening a fresh center never skips spreading).
//!
//! A walk holds `spread.lock` (taken without waiting, [`try_walk`]); the first
//! walk of every `queue run` also looks again at main it already spread, so a
//! directory that was held or busy then follows without waiting for the next
//! landing. That recheck does not open directories already at main with
//! nothing pending.
use super::catch_up::{CatchUpOutcome, catch_up_outcome};
use super::kick::SPREAD_LOCK;
use super::origin::is_tracked_dir;
use super::recover_files::WORK_JOURNAL;
use super::state::CatchUpBlockedSlot;
use super::worktree::{self, Worktree};
use super::{LOCK as WORK_LOCK, TryOpen, WorkDir};
use crate::center::Center;
use crate::mirror::{
    self,
    branch::{branch_ref, follows, seen_key},
};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard, test_pause};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Maximum concurrent workers spreading independent non-main worktrees.
const SPREAD_WORKERS: usize = 4;

/// The main that was last carried to the idle work directories (`spread`).
pub(crate) const SPREAD_SEEN: &str = "spread_seen";

/// Transient lock that forced `spread` or `mirror::align` to skip a directory
/// or branch. Probed after releasing `spread.lock` so a concurrent unlock is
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

/// The right to walk the directories: `spread.lock`, held for one walk.
pub(crate) struct WalkTurn {
    _lock: LockGuard,
}

/// Take the walk lock if nobody (this process's callers included) holds it.
pub(crate) fn try_walk(center: &Center) -> Result<Option<WalkTurn>> {
    let lock = LockGuard::try_take(&center.lock_path(SPREAD_LOCK))?;
    Ok(lock.map(|lock| WalkTurn { _lock: lock }))
}

/// Someone else is walking and this run wanted to look at every directory
/// again: forget where the last walk got to, so the holder walks once more
/// after letting go (the same rule a `connect` uses).
pub(crate) fn hand_over(center: &Center) {
    if follows(center) {
        let _ = center.cli.delete(SPREAD_SEEN);
    }
}

/// Main to walk to and the `spread_seen` to replace: when main moved since
/// the last walk, or on a `recheck` even when it has not.
fn plan(center: &Center, recheck: bool) -> Result<Option<(Option<String>, String)>> {
    if let Some(due) = due(center, None)? {
        return Ok(Some(due));
    }
    if !recheck || !follows(center) {
        return Ok(None);
    }
    Ok(center
        .git
        .ref_commit(MAIN)?
        .map(|main| (Some(main.clone()), main)))
}

/// A directory already at (or ahead of) `main` with nothing half done,
/// failed or blocked has nothing to follow: a recheck would only open it.
/// Closing its landed change is left to `close_done_at_main` after the walk.
fn settled_at(center: &Center, gitdir: &Path, main: &str) -> bool {
    if gitdir.join(WORK_JOURNAL).exists() {
        return false;
    }
    let Some(st) = WorkDir::glance_gitdir(gitdir) else {
        return false;
    };
    let pending = st.merging.is_some() || st.applying.is_some() || st.following.is_some();
    if pending
        || st.catch_up_error.message().is_some()
        || st.catch_up_blocked != CatchUpBlockedSlot::default()
    {
        return false;
    }
    let Ok((head, _)) = center.git.head_position(gitdir) else {
        return false;
    };
    head == main || center.git.is_ancestor(main, &head).unwrap_or(false)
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
        if wd.state.catch_up_error.clear() || wd.state.catch_up_blocked.clear() {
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

/// One enlisted worktree checked out on `main_ref` when the walk listed it.
fn spread_on_main_ref(
    center: &Center,
    wt: Worktree,
    main_ref: &str,
    start_main: &str,
    brought: &mut Vec<String>,
    skipped_busy: &mut bool,
    busy_locks: &mut Vec<BusyLock>,
) -> Result<()> {
    let wt_gitdir = wt.gitdir.clone();
    let mut wd = match WorkDir::open_if_free_at(center, wt.root, wt.gitdir)? {
        TryOpen::Free(wd) => wd,
        TryOpen::CommandBusy => {
            *skipped_busy = true;
            busy_locks.push(BusyLock::Flock(wt_gitdir.join(WORK_LOCK)));
            return Ok(());
        }
        TryOpen::Occupied => return Ok(()),
    };
    let on_main = spread_main_checkout(
        center,
        &mut wd,
        main_ref,
        start_main,
        brought,
        skipped_busy,
        busy_locks,
    )?;
    if on_main {
        return Ok(());
    }
    // Branch switched away from `main_ref` right before opening; handle as non-main.
    let cur_branch = wd.branch().ok().flatten();
    let res = spread_opened_non_main(
        center,
        &mut wd,
        &wt_gitdir,
        cur_branch.as_deref(),
        start_main,
    );
    if let Some(dir) = res.brought {
        brought.push(dir);
    }
    if let Some(lock) = res.busy {
        *skipped_busy = true;
        busy_locks.push(lock);
    }
    Ok(())
}

struct NonMainResult {
    brought: Option<String>,
    busy: Option<BusyLock>,
}

fn spread_opened_non_main(
    center: &Center,
    wd: &mut WorkDir,
    wt_gitdir: &Path,
    wt_branch: Option<&str>,
    start_main: &str,
) -> NonMainResult {
    let mut brought = None;
    let mut busy = None;
    match catch_up_outcome(center, wd) {
        Ok(walk) => {
            if walk.progressed {
                brought = Some(wd.root.to_string_lossy().into_owned());
            }
            if let Some(e) = walk.error {
                if e.code == "busy" {
                    busy = Some(BusyLock::detect(center, wt_gitdir, wt_branch));
                } else {
                    wd.state
                        .catch_up_error
                        .set(e.message, start_main.to_string());
                    let _ = wd.save();
                }
            } else if matches!(walk.outcome, CatchUpOutcome::Busy) {
                busy = Some(BusyLock::detect(center, wt_gitdir, wt_branch));
            }
        }
        Err(e) if e.code == "busy" => {
            busy = Some(BusyLock::detect(center, wt_gitdir, wt_branch));
        }
        Err(e) => {
            wd.state
                .catch_up_error
                .set(e.message, start_main.to_string());
            let _ = wd.save();
        }
    }
    NonMainResult { brought, busy }
}

fn spread_one_non_main(center: &Center, wt: Worktree, start_main: &str) -> Result<NonMainResult> {
    let wt_gitdir = wt.gitdir.clone();
    let wt_branch = wt.branch.clone();
    let mut wd = match WorkDir::open_if_free_at(center, wt.root.clone(), wt.gitdir)? {
        TryOpen::Free(wd) => wd,
        TryOpen::CommandBusy => {
            return Ok(NonMainResult {
                brought: None,
                busy: Some(BusyLock::Flock(wt_gitdir.join(WORK_LOCK))),
            });
        }
        TryOpen::Occupied => {
            return Ok(NonMainResult {
                brought: None,
                busy: None,
            });
        }
    };
    Ok(spread_opened_non_main(
        center,
        &mut wd,
        &wt_gitdir,
        wt_branch.as_deref(),
        start_main,
    ))
}

fn has_follow_command(center: &Center, targets: &[Worktree]) -> bool {
    if center
        .git
        .config(super::follow::KEY)
        .ok()
        .flatten()
        .is_some()
    {
        return true;
    }
    targets.iter().any(|wt| {
        std::fs::read_to_string(wt.gitdir.join("config.worktree"))
            .is_ok_and(|s| s.to_ascii_lowercase().contains("followcommand"))
    })
}

/// Whether a walk may hand files to an outside `followCommand` (any work
/// directory, the main checkout included).
pub(crate) fn follow_configured(center: &Center) -> bool {
    worktree::list(center).is_ok_and(|all| has_follow_command(center, &all))
}

fn spread_non_main_batch(
    center: &Center,
    targets: Vec<Worktree>,
    start_main: &str,
    brought: &mut Vec<String>,
    skipped_busy: &mut bool,
    busy_locks: &mut Vec<BusyLock>,
) -> Result<()> {
    let sequential = targets.len() <= 1
        || std::env::var_os("AIGIT_TEST_PAUSE").is_some()
        || std::env::var_os("AIGIT_FAILPOINT").is_some()
        || std::env::var_os("AIGIT_TEST_ERRORPOINT").is_some()
        || has_follow_command(center, &targets);
    if sequential {
        for wt in targets {
            let res = spread_one_non_main(center, wt, start_main)?;
            if let Some(dir) = res.brought {
                brought.push(dir);
            }
            if let Some(lock) = res.busy {
                *skipped_busy = true;
                busy_locks.push(lock);
            }
        }
        return Ok(());
    }
    let count = targets.len();
    let workers = count.min(SPREAD_WORKERS);
    let snap = center.attached_snap_for(start_main);
    let queue: Mutex<VecDeque<(usize, Worktree)>> =
        Mutex::new(targets.into_iter().enumerate().collect());
    let slots: Vec<Mutex<Option<Result<NonMainResult>>>> =
        (0..count).map(|_| Mutex::new(None)).collect();
    let common = center.git.common.as_path();
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let opened = Center::open(common);
                if let (Ok(c), Some((m, changes))) = (&opened, &snap) {
                    c.seed_attached_snap(m.clone(), changes.clone());
                }
                loop {
                    let item = queue.lock().ok().and_then(|mut q| q.pop_front());
                    let Some((idx, wt)) = item else {
                        break;
                    };
                    let res = match &opened {
                        Ok(c) => spread_one_non_main(c, wt, start_main),
                        Err(e) => Err(aigit_core::error::Error::new(e.code, e.message.clone())),
                    };
                    if let Ok(mut slot) = slots[idx].lock() {
                        *slot = Some(res);
                    }
                }
            });
        }
    });
    for slot in slots {
        let Some(res) = slot.into_inner().ok().flatten() else {
            continue;
        };
        let res = res?;
        if let Some(dir) = res.brought {
            brought.push(dir);
        }
        if let Some(lock) = res.busy {
            *skipped_busy = true;
            busy_locks.push(lock);
        }
    }
    Ok(())
}

/// Single non-blocking pass over live enlisted worktrees (skipping any directory
/// in `skip`, e.g. a main checkout whose `followCommand` already failed in `align`).
///
/// Reads `main` once at the start (the caller holds the walk lock) and advances
/// `spread_seen` via CAS to that starting main commit on completion — unless at
/// least one directory was skipped due to a transient lock (`skipped_busy`), in
/// which case `spread_seen` stays behind for the next runner kick. If main moved
/// during the pass, `needs_spread` remains true and the runner performs another
/// round. With `recheck`, the pass runs even when main was spread already.
pub(crate) fn spread(
    center: &Center,
    _turn: &WalkTurn,
    skip: &[PathBuf],
    recheck: bool,
) -> Result<SpreadOutcome> {
    let Some((start_seen, start_main)) = plan(center, recheck)? else {
        return Ok(SpreadOutcome::default());
    };
    // Test pauses mark a walk to a main not spread yet, not a recheck.
    let moved = start_seen.as_deref() != Some(start_main.as_str());
    if moved {
        test_pause("spread");
    }
    let main_ref = branch_ref(center);
    let mut brought = vec![];
    let mut skipped_busy = false;
    let mut busy_locks = vec![];
    let mut enlisted = vec![];
    let mut targets = Vec::new();
    for wt in worktree::list(center)? {
        if !is_tracked_dir(&wt.gitdir) {
            continue;
        }
        enlisted.push(wt.gitdir.clone());
        // A recheck opens only directories that may have something to follow;
        // after a landing nearly all do, and opening them is the check itself.
        if skip.iter().any(|p| p == &wt.root)
            || (!moved && settled_at(center, &wt.gitdir, &start_main))
        {
            continue;
        }
        targets.push(wt);
    }
    // Pre-fetch all open changes once for this spread pass (reusing a warm
    // snapshot from `prepare` when already at `start_main`) so every idle
    // worktree incurs 0 extra `op: "changes"` queries (F49).
    if !targets.is_empty() && center.attached_snap_for(&start_main).is_none() {
        let _ = center.fetch_attached();
    }
    let mut non_main = Vec::new();
    for wt in targets {
        if wt.branch.as_deref() == Some(main_ref.as_str()) {
            spread_on_main_ref(
                center,
                wt,
                &main_ref,
                &start_main,
                &mut brought,
                &mut skipped_busy,
                &mut busy_locks,
            )?;
            continue;
        }
        non_main.push(wt);
    }
    spread_non_main_batch(
        center,
        non_main,
        &start_main,
        &mut brought,
        &mut skipped_busy,
        &mut busy_locks,
    )?;
    if moved {
        test_pause("spread_before_seen");
    }
    if moved && !skipped_busy {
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
