//! Bringing new main to idle work directories (`spread`) and tracking the
//! global `spread_seen` / `spread_owed` / `spread_gen` handshake.
use super::catch_up::{CatchUpOutcome, catch_up_outcome};
use super::state::STATE;
use super::worktree;
use super::{TryOpen, WorkDir, take_lock};
use crate::mirror::branch::follows;
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, test_pause};
use std::path::PathBuf;

/// The main that was last carried to the idle work directories (`spread`).
pub(crate) const SPREAD_SEEN: &str = "spread_seen";
/// Monotonic counter paired with `SPREAD_OWED` so a runner that finishes `spread`
/// only clears the debt if no newer landing or owe arrived while it was running.
const SPREAD_GEN: &str = "spread_gen";
const SPREAD_OWED: &str = "spread_owed";
const SPREAD_LOCK: &str = "spread.lock";

pub(crate) fn owe_spread(store: &Store) -> Result<()> {
    store.bump_spread_owed(SPREAD_GEN, SPREAD_OWED)
}

pub(crate) fn spread_owed(store: &Store) -> bool {
    store
        .meta(SPREAD_OWED)
        .ok()
        .flatten()
        .is_some_and(|v| !v.is_empty())
}

pub(crate) fn spread_owed_token(store: &Store) -> Result<Option<String>> {
    Ok(store.meta(SPREAD_OWED)?.filter(|v| !v.is_empty()))
}

pub(crate) fn spread_paid(store: &Store, token: Option<&str>) -> Result<()> {
    let Some(token) = token else {
        return Ok(());
    };
    let main = store.git.ref_commit(MAIN)?;
    test_pause("spread_before_paid");
    let seen_check = main
        .as_deref()
        .filter(|_| follows(store))
        .map(|m| (SPREAD_SEEN, m));
    store.clear_spread_owed(SPREAD_OWED, token, seen_check)
}

/// Single non-blocking pass over live enlisted worktrees (skipping any directory
/// in `skip`, e.g. a main checkout whose `followCommand` already failed in `align`).
/// Busy directories are left for the next command or runner round without holding
/// `spread.lock` in a spin-wait loop (W08 #4).
pub fn spread(store: &Store, skip: &[PathBuf]) -> Result<Vec<String>> {
    let due = || -> Result<Option<String>> {
        let main = store.git.ref_commit(MAIN)?;
        let seen = store.meta(SPREAD_SEEN)?;
        Ok(main.filter(|main| seen.as_deref() != Some(main.as_str())))
    };
    if !follows(store) || due()?.is_none() {
        return Ok(vec![]);
    }
    let _lock = take_lock(&store.dir.join(SPREAD_LOCK))?;
    let Some(main) = due()? else {
        return Ok(vec![]);
    };
    test_pause("spread");
    let mut brought = vec![];
    for wt in worktree::list(store)? {
        if !wt.gitdir.join(STATE).is_file() || skip.iter().any(|p| p == &wt.root) {
            continue;
        }
        let TryOpen::Free(mut wd) = WorkDir::open_if_free_at(store, wt.root.clone(), wt.gitdir)?
        else {
            continue;
        };
        match catch_up_outcome(store, &mut wd, None) {
            Ok(CatchUpOutcome::Brought) => {
                brought.push(wt.root.to_string_lossy().into_owned());
            }
            Ok(
                CatchUpOutcome::Deferred | CatchUpOutcome::Busy | CatchUpOutcome::Blocked { .. },
            ) => {}
            Err(e) if e.code == "busy" => {}
            Err(e) => {
                wd.state.catch_up_error.set(e.message, main.clone());
                let _ = wd.save();
            }
        }
    }
    store.set_meta(SPREAD_SEEN, &main)?;
    Ok(brought)
}
