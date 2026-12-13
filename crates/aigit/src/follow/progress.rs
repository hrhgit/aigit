//! Walk lock (`spread.lock`), persisted progress watermark (`spread_seen` in
//! `cli/state.db`), walk wakeup readiness, and transient lock probing.
//!
//! Whether `spread` is needed is computed from one rule: `aigit.follow` is
//! enabled and `refs/aigit/main` differs from `spread_seen` (a missing key
//! counts as needing spread — "没有时当没铺过，重铺一遍" — so losing
//! `cli/state.db` or opening a fresh center never skips spreading).
use crate::center::Center;
use crate::mirror::{self, branch::follows};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard};
use std::path::{Path, PathBuf};

/// Lock of the walk phase of `queue run` (aligning the branch `main`,
/// spreading main to the directories) inside `<data-dir>`.
pub(crate) const LOCK: &str = "spread.lock";

/// The main that was last carried to the idle work directories (`spread`).
const SPREAD_SEEN: &str = "spread_seen";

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
    pub(super) fn is_free(&self) -> bool {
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

/// The right to walk the directories: `spread.lock`, held for one walk.
pub(super) struct WalkTurn {
    _lock: LockGuard,
}

/// Take the walk lock if nobody (this process's callers included) holds it.
pub(super) fn try_walk(center: &Center) -> Result<Option<WalkTurn>> {
    let lock = LockGuard::try_take(&center.lock_path(LOCK))?;
    Ok(lock.map(|lock| WalkTurn { _lock: lock }))
}

/// Clear `spread_seen` so the next walk revisits connected work directories
/// (used when connecting a lagging directory or detecting one after a walk).
pub(crate) fn reset_seen(center: &Center) -> Result<()> {
    center.cli.delete(SPREAD_SEEN)?;
    Ok(())
}

/// Someone else is walking and this run wanted to look at every directory
/// again: forget where the last walk got to, so the holder walks once more
/// after letting go (the same rule a `connect` uses).
pub(super) fn hand_over(center: &Center) {
    if follows(center) {
        let _ = reset_seen(center);
    }
}

/// Advance `spread_seen` via CAS from `from` to `to` after a clean walk.
pub(super) fn advance_seen(center: &Center, from: Option<&str>, to: &str) -> Result<()> {
    let _ = center.cli.cas(SPREAD_SEEN, from, to)?;
    Ok(())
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

/// Main to walk to and the `spread_seen` to replace: when main moved since
/// the last walk, or on a `recheck` even when it has not.
pub(super) fn plan(center: &Center, recheck: bool) -> Result<Option<(Option<String>, String)>> {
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

/// Whether idle work directories need a `spread` pass.
pub(super) fn needs_spread(center: &Center) -> Result<bool> {
    needs_spread_at(center, None)
}

/// Same as `needs_spread`, reusing an already-known `refs/aigit/main` commit.
pub(super) fn needs_spread_at(center: &Center, known_main: Option<&str>) -> Result<bool> {
    Ok(due(center, known_main)?.is_some())
}

/// What a background walk (`spread.lock`) currently needs to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalkNeed {
    None,
    Spread,
    AlignOnly,
}

/// Single decision for whether the walk phase has pending work (spreading idle
/// work directories or aligning `aigit.main`), reusing `known_main` when given.
pub(crate) fn walk_need(center: &Center, known_main: Option<&str>) -> WalkNeed {
    if needs_spread_at(center, known_main).unwrap_or(false) {
        WalkNeed::Spread
    } else if mirror::needs_align(center, known_main).unwrap_or(false) {
        WalkNeed::AlignOnly
    } else {
        WalkNeed::None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BusyLock, WalkNeed, advance_seen, hand_over, plan, reset_seen, try_walk, walk_need,
    };
    use crate::center::Center;
    use aigit_core::platform::LockGuard;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    struct TempCenter {
        root: PathBuf,
        center: Center,
    }

    impl TempCenter {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "aigit-test-follow-progress-{tag}-{}",
                std::process::id()
            ));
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
            Self { root, center }
        }
    }

    impl Drop for TempCenter {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn busy_lock_probes_flock_dotlock_and_already_freed() {
        let dir = std::env::temp_dir().join(format!("aigit-test-busy-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let flock_path = dir.join("work.lock");
        let guard = LockGuard::try_take(&flock_path).unwrap().unwrap();
        let flock = BusyLock::Flock(flock_path);
        assert!(!flock.is_free());
        drop(guard);
        assert!(flock.is_free());

        let dot_path = dir.join("index.lock");
        fs::write(&dot_path, "").unwrap();
        let dot = BusyLock::DotLock(dot_path.clone());
        assert!(!dot.is_free());
        fs::remove_file(&dot_path).unwrap();
        assert!(dot.is_free());

        assert!(BusyLock::AlreadyFreed.is_free());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spread_progress_watermark_plan_cas_reset_and_walk_lock() {
        let tmp = TempCenter::new("watermark");
        let center = &tmp.center;
        let main = center.main_info(true).unwrap().main;

        // Fresh center has no `spread_seen`, so spread is due.
        assert_eq!(walk_need(center, Some(&main)), WalkNeed::Spread);
        assert_eq!(plan(center, false).unwrap(), Some((None, main.clone())));

        // CAS advances `spread_seen`; recheck=false sees no work, recheck=true still plans main.
        advance_seen(center, None, &main).unwrap();
        assert_eq!(walk_need(center, Some(&main)), WalkNeed::None);
        assert_eq!(plan(center, false).unwrap(), None);
        assert_eq!(
            plan(center, true).unwrap(),
            Some((Some(main.clone()), main.clone()))
        );

        // `hand_over` and `reset_seen` clear `spread_seen` so spread becomes due again.
        hand_over(center);
        assert_eq!(walk_need(center, Some(&main)), WalkNeed::Spread);
        advance_seen(center, None, &main).unwrap();
        reset_seen(center).unwrap();
        assert_eq!(walk_need(center, Some(&main)), WalkNeed::Spread);

        // `try_walk` is exclusive and non-blocking.
        let turn = try_walk(center).unwrap();
        assert!(turn.is_some());
        assert!(try_walk(center).unwrap().is_none());
        drop(turn);
        assert!(try_walk(center).unwrap().is_some());
    }
}
