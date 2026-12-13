//! Bringing new main to idle work directories (`spread`): one non-blocking
//! pass over connected worktrees under `spread.lock`.
//!
//! Each directory is handed to its single-directory entry
//! ([`mirror::follow_main_checkout`] for a checkout on `aigit.main`,
//! [`workdir::catch_up::catch_up_outcome`] for other worktrees), with up to
//! [`SPREAD_WORKERS`] threads for independent non-main worktrees.
use super::progress::{BusyLock, WalkTurn, advance_seen, plan};
use crate::center::Center;
use crate::mirror::{
    self,
    branch::{branch_ref, seen_key},
};
use crate::workdir::{
    self, DirIdentity, FOLLOW_COMMAND_KEY, LOCK as WORK_LOCK, TryOpenChecked, WorkDir,
    catch_up::{CatchUpOutcome, catch_up_outcome},
    worktree::{self, Worktree},
    write::WORK_JOURNAL,
};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::test_pause;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Maximum concurrent workers spreading independent non-main worktrees.
const SPREAD_WORKERS: usize = 4;

/// Result of one non-blocking `spread` pass.
#[derive(Debug, Default)]
pub(super) struct SpreadOutcome {
    pub brought: Vec<String>,
    /// Specific transient locks observed during this pass (for post-unlock
    /// recheck). Non-empty means at least one enlisted worktree was skipped
    /// for a transient lock and `spread_seen` was intentionally not advanced.
    pub busy_locks: Vec<BusyLock>,
    /// Enlisted worktree gitdirs observed during this pass (detects concurrent `connect`).
    pub enlisted: Vec<PathBuf>,
    /// The `refs/aigit/main` commit inspected at the start of this pass, if one ran.
    pub start_main: Option<String>,
}

impl SpreadOutcome {
    pub(super) fn skipped_busy(&self) -> bool {
        !self.busy_locks.is_empty()
    }

    fn record(&mut self, res: DirResult) {
        if let Some(dir) = res.brought {
            self.brought.push(dir);
        }
        if let Some(lock) = res.busy {
            self.busy_locks.push(lock);
        }
    }
}

#[derive(Default)]
struct DirResult {
    brought: Option<String>,
    busy: Option<BusyLock>,
}

impl DirResult {
    fn busy(lock: BusyLock) -> Self {
        Self {
            brought: None,
            busy: Some(lock),
        }
    }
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
    if pending || st.catch_up_error.message().is_some() || st.catch_up_blocked != Default::default()
    {
        return false;
    }
    let Ok((head, _)) = center.git.head_position(gitdir) else {
        return false;
    };
    head == main || center.git.is_ancestor(main, &head).unwrap_or(false)
}

fn record_catch_up_error(wd: &mut WorkDir, start_main: &str, message: String) {
    wd.state.catch_up_error.set(message, start_main.to_string());
    let _ = wd.save();
}

/// All live tracked worktree gitdirs under `center` (by `aigit-dir-id`, with
/// `aigit-work.json` fallback, matching `aigit dirs`, W14/W26).
pub(super) fn enlisted_gitdirs(center: &Center) -> Result<Vec<PathBuf>> {
    Ok(worktree::list(center)?
        .into_iter()
        .filter(|wt| workdir::is_tracked_dir(&wt.gitdir))
        .map(|wt| wt.gitdir)
        .collect())
}

/// Route an enlisted worktree checked out on `aigit.main` through the single
/// unified [`mirror::follow_main_checkout`] path so `spread` and `mirror::align`
/// preserve staged edits and record `branch_note` identically. Returns `Some`
/// when the worktree is on `main_ref` (handled), `None` otherwise.
fn spread_main_checkout(
    center: &Center,
    wd: &mut WorkDir,
    main_ref: &str,
    start_main: &str,
) -> Result<Option<DirResult>> {
    let (head, cur_branch) = wd.position()?;
    if cur_branch.as_deref() != Some(main_ref) {
        return Ok(None);
    }
    if center.cli.get(&seen_key(center))?.as_deref() != Some(head.as_str()) {
        return Ok(Some(DirResult::default()));
    }
    let Some(main_now) = center.git.ref_commit(MAIN)? else {
        return Ok(Some(DirResult::default()));
    };
    let has_in_progress = wd.state.following.is_some() || wd.state.merging.is_some();
    if head == main_now && !has_in_progress {
        wd.clear_catch_up_notes();
        let _ = workdir::close_if_done_at_main(center, wd, &main_now);
        let _ = wd.save_if_dirty();
        return Ok(Some(DirResult::default()));
    }
    if !center.git.is_ancestor(&head, &main_now)? {
        return Ok(Some(DirResult::default()));
    }
    let res = match mirror::follow_main_checkout(center, wd, main_ref, &main_now, &head) {
        Ok(res) => res,
        Err(e) => {
            record_catch_up_error(wd, start_main, e.message);
            return Ok(Some(DirResult::default()));
        }
    };
    Ok(Some(DirResult {
        brought: res.caught_up.map(|r| r.to_string_lossy().into_owned()),
        busy: res.busy,
    }))
}

struct SpreadTarget {
    wt: Worktree,
    identity: DirIdentity,
}

/// One enlisted worktree checked out on `main_ref` when the walk listed it.
fn spread_on_main_ref(
    center: &Center,
    target: SpreadTarget,
    main_ref: &str,
    start_main: &str,
) -> Result<DirResult> {
    let wt = target.wt;
    let wt_gitdir = wt.gitdir.clone();
    let mut wd = match WorkDir::open_if_free_matching(center, wt.root, wt.gitdir, &target.identity)?
    {
        TryOpenChecked::Free(wd) => wd,
        TryOpenChecked::CommandBusy => {
            return Ok(DirResult::busy(BusyLock::Flock(wt_gitdir.join(WORK_LOCK))));
        }
        TryOpenChecked::Occupied | TryOpenChecked::IdentityMismatch => {
            return Ok(DirResult::default());
        }
    };
    if let Some(res) = spread_main_checkout(center, &mut wd, main_ref, start_main)? {
        return Ok(res);
    }
    // Branch switched away from `main_ref` right before opening; handle as non-main.
    let cur_branch = wd.branch().ok().flatten();
    Ok(spread_opened_non_main(
        center,
        &mut wd,
        &wt_gitdir,
        cur_branch.as_deref(),
        start_main,
    ))
}

fn spread_opened_non_main(
    center: &Center,
    wd: &mut WorkDir,
    wt_gitdir: &Path,
    wt_branch: Option<&str>,
    start_main: &str,
) -> DirResult {
    let (brought, err, outcome_busy) = match catch_up_outcome(center, wd) {
        Ok(walk) => (
            walk.progressed
                .then(|| wd.root.to_string_lossy().into_owned()),
            walk.error,
            matches!(walk.outcome, CatchUpOutcome::Busy),
        ),
        Err(e) => (None, Some(e), false),
    };
    let busy = match err {
        Some(e) if e.code == "busy" => Some(BusyLock::detect(center, wt_gitdir, wt_branch)),
        Some(e) => {
            record_catch_up_error(wd, start_main, e.message);
            None
        }
        None if outcome_busy => Some(BusyLock::detect(center, wt_gitdir, wt_branch)),
        None => None,
    };
    DirResult { brought, busy }
}

fn spread_one_non_main(
    center: &Center,
    target: SpreadTarget,
    start_main: &str,
) -> Result<DirResult> {
    let wt = target.wt;
    let wt_gitdir = wt.gitdir.clone();
    let wt_branch = wt.branch.clone();
    let mut wd = match WorkDir::open_if_free_matching(center, wt.root, wt.gitdir, &target.identity)?
    {
        TryOpenChecked::Free(wd) => wd,
        TryOpenChecked::CommandBusy => {
            return Ok(DirResult::busy(BusyLock::Flock(wt_gitdir.join(WORK_LOCK))));
        }
        TryOpenChecked::Occupied | TryOpenChecked::IdentityMismatch => {
            return Ok(DirResult::default());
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

fn has_follow_command(center: &Center, targets: &[SpreadTarget]) -> bool {
    if center
        .git
        .config(FOLLOW_COMMAND_KEY)
        .ok()
        .flatten()
        .is_some()
    {
        return true;
    }
    targets.iter().any(|target| {
        std::fs::read_to_string(target.wt.gitdir.join("config.worktree"))
            .is_ok_and(|s| s.to_ascii_lowercase().contains("followcommand"))
    })
}

fn spread_non_main_batch(
    center: &Center,
    targets: Vec<SpreadTarget>,
    start_main: &str,
    outcome: &mut SpreadOutcome,
) -> Result<()> {
    let sequential = targets.len() <= 1
        || std::env::var_os("AIGIT_TEST_PAUSE").is_some()
        || std::env::var_os("AIGIT_FAILPOINT").is_some()
        || std::env::var_os("AIGIT_TEST_ERRORPOINT").is_some()
        || has_follow_command(center, &targets);
    if sequential {
        for target in targets {
            outcome.record(spread_one_non_main(center, target, start_main)?);
        }
        return Ok(());
    }
    let count = targets.len();
    let workers = count.min(SPREAD_WORKERS);
    let snap = center.attached_snap_for(start_main);
    let queue: Mutex<VecDeque<(usize, SpreadTarget)>> =
        Mutex::new(targets.into_iter().enumerate().collect());
    let slots: Vec<Mutex<Option<Result<DirResult>>>> =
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
                    let Some((idx, target)) = item else {
                        break;
                    };
                    let res = match &opened {
                        Ok(c) => spread_one_non_main(c, target, start_main),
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
        if let Some(res) = slot.into_inner().ok().flatten() {
            outcome.record(res?);
        }
    }
    Ok(())
}

/// Single non-blocking pass over live enlisted worktrees (skipping any directory
/// in `skip`, e.g. a main checkout whose `followCommand` already failed in `align`).
///
/// Reads `main` once at the start (the caller holds the walk lock) and advances
/// `spread_seen` via CAS to that starting main commit on completion — unless at
/// least one directory was skipped due to a transient lock (`skipped_busy()`),
/// in which case `spread_seen` stays behind for the next runner kick. If main
/// moved during the pass, `needs_spread` remains true and the walker performs
/// another round. With `recheck`, the pass runs even when main was spread already.
pub(super) fn run_pass(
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
    let mut outcome = SpreadOutcome {
        start_main: Some(start_main.clone()),
        ..SpreadOutcome::default()
    };
    let mut targets = Vec::new();
    for wt in worktree::list(center)? {
        let Some(identity) = workdir::tracked_identity(&wt.gitdir) else {
            continue;
        };
        outcome.enlisted.push(wt.gitdir.clone());
        // A recheck opens only directories that may have something to follow;
        // after a landing nearly all do, and opening them is the check itself.
        if skip.iter().any(|p| p == &wt.root)
            || (!moved && settled_at(center, &wt.gitdir, &start_main))
        {
            continue;
        }
        targets.push(SpreadTarget { wt, identity });
    }
    // Pre-fetch all open changes once for this spread pass (reusing a warm
    // snapshot from `prepare` when already at `start_main`) so every idle
    // worktree incurs 0 extra `op: "changes"` queries (F49).
    if !targets.is_empty() && center.attached_snap_for(&start_main).is_none() {
        let _ = center.fetch_attached();
    }
    if !targets.is_empty() {
        test_pause("spread_before_open");
    }
    let mut non_main = Vec::new();
    for target in targets {
        if target.wt.branch.as_deref() == Some(main_ref.as_str()) {
            outcome.record(spread_on_main_ref(center, target, &main_ref, &start_main)?);
            continue;
        }
        non_main.push(target);
    }
    spread_non_main_batch(center, non_main, &start_main, &mut outcome)?;
    if moved {
        test_pause("spread_before_seen");
    }
    if moved && !outcome.skipped_busy() {
        advance_seen(center, start_seen.as_deref(), &start_main)?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::{DirResult, SpreadOutcome, spread_main_checkout};
    use crate::center::Center;
    use crate::follow::BusyLock;
    use crate::mirror::branch::{branch_ref, seen_key};
    use crate::workdir::WorkDir;
    use std::fs;
    use std::process::Command;

    #[test]
    fn spread_outcome_tracks_skipped_busy_from_busy_locks() {
        let mut out = SpreadOutcome::default();
        assert!(!out.skipped_busy());
        out.record(DirResult {
            brought: Some("/w1".into()),
            busy: None,
        });
        assert!(!out.skipped_busy());
        assert_eq!(out.brought, vec!["/w1"]);
        out.record(DirResult::busy(BusyLock::AlreadyFreed));
        assert!(out.skipped_busy());
        assert_eq!(out.busy_locks, vec![BusyLock::AlreadyFreed]);
    }

    #[test]
    fn spread_main_checkout_at_main_clears_both_error_and_blocked_notes() {
        let root =
            std::env::temp_dir().join(format!("aigit-test-spread-notes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("repo");
        fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&dir)
                .env("HOME", &root)
                .env("XDG_CONFIG_HOME", root.join(".config"))
                .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.name", "tester"]);
        run_git(&["config", "user.email", "tester@example.invalid"]);
        run_git(&["commit", "--allow-empty", "-q", "-m", "init"]);

        let common = Center::common_dir(&dir).unwrap();
        let center = Center::init(&common, &dir, Some("main")).unwrap();
        let main = center.main_info(true).unwrap().main;
        center.cli.set(&seen_key(&center), &main).unwrap();

        let mut wd = WorkDir::open(&center, &dir).unwrap();
        wd.enlist().unwrap();
        wd.state.catch_up_error.set("err", main.clone());
        wd.state
            .catch_up_blocked
            .set(vec!["f.txt".into()], main.clone(), false, true);
        wd.save().unwrap();

        let main_ref = branch_ref(&center);
        let handled = spread_main_checkout(&center, &mut wd, &main_ref, &main).unwrap();
        assert!(handled.is_some());
        assert_eq!(wd.state.catch_up_error.message(), None);
        assert_eq!(wd.state.catch_up_blocked, Default::default());

        let reloaded = WorkDir::glance_gitdir(&wd.gitdir).unwrap();
        assert_eq!(reloaded.catch_up_error.message(), None);
        assert_eq!(reloaded.catch_up_blocked, Default::default());
        let _ = fs::remove_dir_all(&root);
    }
}
