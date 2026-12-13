//! The walk phase of `aigit queue run`: aligning the branch `main` and
//! spreading main to idle work directories, under `spread.lock` only.
//!
//! The walk lock is taken without waiting. Whoever finds it held leaves the
//! walk to its holder, which looks at the real state again after letting go
//! (`recheck`). `runner.lock` is never held here, so a slow `followCommand`
//! never keeps a new check from being asked.
use super::super::spread::{
    self, BusyLock, SPREAD_SEEN, WalkTurn, enlisted_gitdirs, needs_spread, needs_spread_at,
};
use crate::center::Center;
use crate::mirror::{self, AlignResult};
use crate::plugin;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use std::path::PathBuf;

/// Cap on consecutive zero-progress re-walks triggered solely by transient
/// locks freeing.
const MAX_BUSY_RELOOPS: u8 = 4;

/// What a run has gathered so far across rounds.
#[derive(Default)]
pub(super) struct Gathered {
    /// Directories main was brought into (`brought` in the reply).
    pub all: Vec<String>,
    /// Main checkouts whose `followCommand` already failed in this run.
    pub skip: Vec<PathBuf>,
    /// A transient lock that blocked the first alignment (from `prepare`).
    pub initial_busy: Option<BusyLock>,
}

pub(super) fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

impl Gathered {
    pub(super) fn record_align(&mut self, res: AlignResult) -> Option<BusyLock> {
        if let Some(dir) = res.caught_up {
            push_unique(&mut self.all, dir.to_string_lossy().into_owned());
        }
        if let Some(dir) = res.failed {
            push_unique(&mut self.skip, dir);
        }
        res.busy
    }
}

/// One walk under `spread.lock`: what the post-release recheck compares to.
pub(super) struct WalkPass {
    start_main: Option<String>,
    pub brought_any: bool,
    skipped_busy: bool,
    errored: bool,
    busy_locks: Vec<BusyLock>,
    enlisted: Vec<PathBuf>,
    aligned_main: Option<String>,
    aligned_branch: Option<String>,
    align_busy: Option<BusyLock>,
    close_busy: Vec<BusyLock>,
}

/// Where the branch `main` stood after an alignment.
struct Aligned {
    main: Option<String>,
    branch: Option<String>,
    busy: Option<BusyLock>,
}

fn align(
    center: &Center,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    got: &mut Gathered,
) -> Aligned {
    let main = center.git.ref_commit(MAIN).ok().flatten();
    let busy = got.record_align(after_batch(center));
    let branch = mirror::state::branch_at(center).ok().flatten();
    Aligned { main, branch, busy }
}

/// Align the branch `main` once at the start of a walk unless it already
/// stands on main (or does not follow it), so an idle run stays cheap.
fn first_align(
    center: &Center,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    got: &mut Gathered,
) -> Aligned {
    let main = center.git.ref_commit(MAIN).ok().flatten();
    let branch = mirror::state::branch_at(center).ok().flatten();
    let aligned = !mirror::branch::follows(center) || branch.is_none() || branch == main;
    if aligned {
        return Aligned {
            main,
            branch,
            busy: got.initial_busy.take(),
        };
    }
    let mut res = align(center, after_batch, got);
    res.busy = res.busy.or_else(|| got.initial_busy.take());
    res
}

/// A `followCommand` may take long, and `on-event` programs need not wait
/// for it: hand events over before the walk can call one. Without one,
/// the command that kicked this walk leaves delivery to its exit, so
/// programs see the directories already followed.
fn hand_events_before_follow(center: &Center) {
    let names = plugin::on_event_names(center).unwrap_or_default();
    if names.is_empty() || !spread::follow_configured(center) {
        return;
    }
    plugin::kick(center, &names, None, true, false);
}

/// Take the walk lock and walk. `None`: another process is walking; it looks
/// again after letting go. On the first round (`recheck`) the directories are
/// looked at even when main has not moved since the last walk, so one that
/// was held or busy then follows now; if another process is walking, its
/// next look is made to cover them.
pub(super) fn walk(
    center: &Center,
    recheck: bool,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    got: &mut Gathered,
) -> Result<Option<WalkPass>> {
    let Some(turn) = spread::try_walk(center)? else {
        if recheck {
            spread::hand_over(center);
        }
        return Ok(None);
    };
    hand_events_before_follow(center);
    let aligned = first_align(center, after_batch, got);
    let mut pass = spread_loop(center, &turn, recheck, aligned, after_batch, got);
    pass.close_busy = super::super::close_done_at_main(center, true).unwrap_or_default();
    Ok(Some(pass))
}

/// Run up to 8 `spread` rounds while main advances, keeping `aigit.main`
/// aligned if main moved during a round.
fn spread_loop(
    center: &Center,
    turn: &WalkTurn,
    recheck: bool,
    mut aligned: Aligned,
    after_batch: &dyn Fn(&Center) -> AlignResult,
    got: &mut Gathered,
) -> WalkPass {
    let mut pass = WalkPass {
        start_main: None,
        brought_any: false,
        skipped_busy: false,
        errored: false,
        busy_locks: Vec::new(),
        enlisted: Vec::new(),
        aligned_main: None,
        aligned_branch: None,
        align_busy: None,
        close_busy: Vec::new(),
    };
    for round in 0..8 {
        let outcome = match spread::spread(center, turn, &got.skip, recheck && round == 0) {
            Ok(outcome) => outcome,
            Err(e) => {
                eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message);
                pass.errored = true;
                break;
            }
        };
        pass.brought_any |= !outcome.brought.is_empty();
        for dir in outcome.brought {
            push_unique(&mut got.all, dir);
        }
        if outcome.start_main.is_some() {
            pass.start_main = outcome.start_main.clone();
            pass.skipped_busy = outcome.skipped_busy;
            pass.busy_locks = outcome.busy_locks;
            pass.enlisted = outcome.enlisted;
        }
        let cur_main = center.git.ref_commit(MAIN).ok().flatten();
        if cur_main != aligned.main {
            aligned = align(center, after_batch, got);
        }
        if outcome.skipped_busy && cur_main == outcome.start_main {
            break;
        }
        if !needs_spread(center).unwrap_or(false) {
            break;
        }
    }
    pass.aligned_main = aligned.main;
    pass.aligned_branch = aligned.branch;
    pass.align_busy = aligned.busy;
    pass
}

/// What the post-release recheck found for the walk.
pub(super) enum Recheck {
    Done,
    Work,
    BusyFreed,
}

/// After letting go of the walk lock: walk again if main moved, a directory
/// was connected, a skipped transient lock was freed, or the branch `main`
/// still needs aligning. Without a walk of its own this round (`pass` is
/// `None`), a process only walks for what it changed itself.
pub(super) fn recheck(center: &Center, pass: Option<&WalkPass>, busy_reloops: u8) -> Recheck {
    let cur_main = center.git.ref_commit(MAIN).ok().flatten();
    let Some(pass) = pass else {
        let due = needs_spread_at(center, cur_main.as_deref()).unwrap_or(false)
            || mirror::needs_align(center, cur_main.as_deref()).unwrap_or(false);
        return if due { Recheck::Work } else { Recheck::Done };
    };
    let busy_freed =
        |locks: &[BusyLock]| busy_reloops < MAX_BUSY_RELOOPS && locks.iter().any(BusyLock::is_free);
    if !pass.errored && mirror::branch::follows(center) {
        if pass.start_main.is_some()
            && enlisted_gitdirs(center)
                .ok()
                .is_some_and(|now_dirs| now_dirs.iter().any(|d| !pass.enlisted.contains(d)))
        {
            let _ = center.cli.delete(SPREAD_SEEN);
            return Recheck::Work;
        }
        if needs_spread_at(center, cur_main.as_deref()).unwrap_or(false) {
            if !pass.skipped_busy || cur_main != pass.start_main {
                return Recheck::Work;
            }
            if busy_freed(&pass.busy_locks) {
                return Recheck::BusyFreed;
            }
        }
    }
    if mirror::needs_align(center, cur_main.as_deref()).unwrap_or(false) {
        let cur_branch = mirror::state::branch_at(center).ok().flatten();
        if cur_main != pass.aligned_main || cur_branch != pass.aligned_branch {
            return Recheck::Work;
        }
        if busy_freed(pass.align_busy.as_slice()) {
            return Recheck::BusyFreed;
        }
    }
    if busy_freed(&pass.close_busy) {
        return Recheck::BusyFreed;
    }
    Recheck::Done
}
