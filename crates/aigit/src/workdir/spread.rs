//! Bringing new main to idle work directories (`spread`) using a single
//! persisted state key: `spread_seen` (the main commit last spread).
//!
//! Whether `spread` is needed is always computed from one rule: `aigit.follow`
//! is enabled and `refs/aigit/main` differs from `spread_seen` (a missing key
//! counts as needing spread, so old or fresh centers are never skipped).
use super::catch_up::{CatchUpOutcome, catch_up_outcome};
use super::state::STATE;
use super::worktree;
use super::{TryOpen, WorkDir};
use crate::mirror::branch::follows;
use aigit_core::error::Result;
use aigit_core::locks::LockGuard;
use aigit_core::store::{MAIN, Store, test_pause};
use std::path::PathBuf;

/// The main that was last carried to the idle work directories (`spread`).
pub(crate) const SPREAD_SEEN: &str = "spread_seen";
const SPREAD_LOCK: &str = "spread.lock";

/// Single pure decision for whether `spread` is needed: returns
/// `(previous_spread_seen, current_main)` when `aigit.follow` is on and
/// `refs/aigit/main` exists and differs from `spread_seen`.
fn due(store: &Store) -> Result<Option<(Option<String>, String)>> {
    if !follows(store) {
        return Ok(None);
    }
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(None);
    };
    let seen = store.meta(SPREAD_SEEN)?;
    Ok((seen.as_deref() != Some(main.as_str())).then_some((seen, main)))
}

/// Whether idle work directories need a `spread` pass.
pub(crate) fn needs_spread(store: &Store) -> Result<bool> {
    Ok(due(store)?.is_some())
}

/// Result of one non-blocking `spread` pass.
#[derive(Debug, Default)]
pub struct SpreadOutcome {
    pub brought: Vec<String>,
    /// At least one enlisted worktree was skipped due to a transient lock
    /// (`aigit-work.lock`, git ref lock, `index.lock`, or `branch.lock`), so
    /// `spread_seen` was intentionally not advanced.
    pub skipped_busy: bool,
    /// The `refs/aigit/main` commit inspected at the start of this pass, if one ran.
    pub start_main: Option<String>,
}

/// Single non-blocking pass over live enlisted worktrees (skipping any directory
/// in `skip`, e.g. a main checkout whose `followCommand` already failed in `align`).
///
/// Reads `main` once at the start under `spread.lock` and advances `spread_seen`
/// via CAS to that starting main commit on completion — unless at least one
/// directory was skipped due to a transient lock (`skipped_busy`), in which case
/// `spread_seen` stays behind for the next runner kick. If main moved during the
/// pass, `needs_spread` remains true and the runner performs another round.
pub fn spread(store: &Store, skip: &[PathBuf]) -> Result<SpreadOutcome> {
    if due(store)?.is_none() {
        return Ok(SpreadOutcome::default());
    }
    let _lock = LockGuard::take(&store.dir.join(SPREAD_LOCK))?;
    // Ensure `dropped` is up to date before checking rewritten baselines (M3).
    store.reconcile()?;
    let Some((start_seen, start_main)) = due(store)? else {
        return Ok(SpreadOutcome::default());
    };
    test_pause("spread");
    let mut brought = vec![];
    let mut skipped_busy = false;
    for wt in worktree::list(store)? {
        if !wt.gitdir.join(STATE).is_file() || skip.iter().any(|p| p == &wt.root) {
            continue;
        }
        let mut wd = match WorkDir::open_if_free_at(store, wt.root.clone(), wt.gitdir)? {
            TryOpen::Free(wd) => wd,
            TryOpen::CommandBusy => {
                skipped_busy = true;
                continue;
            }
            TryOpen::Occupied => continue,
        };
        match catch_up_outcome(store, &mut wd, None, start_seen.as_deref()) {
            Ok(CatchUpOutcome::CaughtUp) => {
                brought.push(wt.root.to_string_lossy().into_owned());
            }
            Ok(CatchUpOutcome::Busy) => {
                skipped_busy = true;
            }
            Ok(CatchUpOutcome::Deferred | CatchUpOutcome::Blocked { .. }) => {}
            Err(e) if e.code == "busy" => {
                skipped_busy = true;
            }
            Err(e) => {
                wd.state.catch_up_error.set(e.message, start_main.clone());
                let _ = wd.save();
            }
        }
    }
    test_pause("spread_before_seen");
    if !skipped_busy {
        let _ = store.cas_meta(SPREAD_SEEN, start_seen.as_deref(), &start_main)?;
    }
    Ok(SpreadOutcome {
        brought,
        skipped_busy,
        start_main: Some(start_main),
    })
}
