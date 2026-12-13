//! The walk phase of `aigit queue run`: aligning the branch `main` and
//! spreading main to idle work directories, under `spread.lock` only.
//!
//! The walk lock is taken without waiting. Whoever finds it held leaves the
//! walk to its holder, which looks at the real state again after letting go
//! (`Walker::recheck`). `runner.lock` is never held here, so a slow
//! `followCommand` never keeps a new check from being asked.
use super::progress::{
    self, BusyLock, WalkNeed, WalkTurn, needs_spread, needs_spread_at, walk_need,
};
use super::spread::{self, enlisted_gitdirs};
use crate::center::Center;
use crate::mirror::{self, AlignMode, AlignResult};
use crate::plugin;
use crate::workdir;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use std::path::PathBuf;

/// Cap on consecutive zero-progress re-walks triggered solely by transient
/// locks freeing.
const MAX_BUSY_RELOOPS: u8 = 4;

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// Opaque record of one walk under `spread.lock`: passed back to
/// [`Walker::recheck`] after the lock is released.
pub(crate) struct WalkPass {
    start_main: Option<String>,
    brought_any: bool,
    errored: bool,
    busy_locks: Vec<BusyLock>,
    enlisted: Vec<PathBuf>,
    aligned_main: Option<String>,
    aligned_branch: Option<String>,
    align_busy: Option<BusyLock>,
    close_busy: Vec<BusyLock>,
}

impl WalkPass {
    fn skipped_busy(&self) -> bool {
        !self.busy_locks.is_empty()
    }
}

/// Multi-round walk state owned by `follow` for one `aigit queue run`.
pub(crate) struct Walker {
    /// Directories main was brought into (`brought` in the reply).
    brought: Vec<String>,
    /// Main checkouts whose `followCommand` already failed in the current round.
    skip: Vec<PathBuf>,
    /// A transient lock that blocked the first alignment (from `prepare`).
    initial_busy: Option<BusyLock>,
    busy_reloops: u8,
    first_round: bool,
}

impl Walker {
    pub(crate) fn new(initial: AlignResult) -> Self {
        let mut walker = Self {
            brought: Vec::new(),
            skip: Vec::new(),
            initial_busy: None,
            busy_reloops: 0,
            first_round: true,
        };
        walker.initial_busy = walker.record_align(initial);
        walker
    }

    pub(crate) fn into_brought(self) -> Vec<String> {
        self.brought
    }

    fn record_align(&mut self, res: AlignResult) -> Option<BusyLock> {
        if let Some(dir) = res.caught_up {
            push_unique(&mut self.brought, dir.to_string_lossy().into_owned());
        }
        if let Some(dir) = res.failed {
            push_unique(&mut self.skip, dir);
        }
        res.busy
    }

    /// Take the walk lock and walk. `None`: another process is walking; it
    /// looks again after letting go. On the first round (`recheck`) the
    /// directories are looked at even when main has not moved since the last
    /// walk, so one that was held or busy then follows now; if another process
    /// is walking, its next look is made to cover them.
    pub(crate) fn step(&mut self, center: &Center) -> Result<Option<WalkPass>> {
        let recheck = self.first_round;
        if self.first_round {
            self.first_round = false;
        } else {
            self.skip.clear();
        }
        let Some(turn) = progress::try_walk(center)? else {
            if recheck {
                progress::hand_over(center);
            }
            return Ok(None);
        };
        hand_events_before_follow(center);
        let aligned = self.first_align(center);
        let mut pass = self.spread_loop(center, &turn, recheck, aligned);
        pass.close_busy = workdir::close_done_at_main(center, true).unwrap_or_default();
        Ok(Some(pass))
    }

    /// After releasing `spread.lock`, decide whether another walk round is
    /// needed (main moved, a directory was connected, a skipped transient lock
    /// was freed, or `aigit.main` still needs aligning).
    pub(crate) fn recheck(
        &mut self,
        center: &Center,
        pass: Option<&WalkPass>,
        external_progress: bool,
    ) -> bool {
        if external_progress || pass.is_some_and(|p| p.brought_any) {
            self.busy_reloops = 0;
        }
        match recheck_walk(center, pass, self.busy_reloops) {
            Recheck::Done => false,
            Recheck::Work => {
                self.busy_reloops = 0;
                true
            }
            Recheck::BusyFreed => {
                self.busy_reloops += 1;
                true
            }
        }
    }

    fn align(&mut self, center: &Center) -> Aligned {
        let main = center.git.ref_commit(MAIN).ok().flatten();
        let busy = self.record_align(align_after_batch(center));
        let branch = mirror::state::branch_at(center).ok().flatten();
        Aligned { main, branch, busy }
    }

    /// Align the branch `main` once at the start of a walk unless it already
    /// stands on main (or does not follow it), so an idle run stays cheap.
    fn first_align(&mut self, center: &Center) -> Aligned {
        let main = center.git.ref_commit(MAIN).ok().flatten();
        let branch = mirror::state::branch_at(center).ok().flatten();
        let aligned = !mirror::branch::follows(center) || branch.is_none() || branch == main;
        if aligned {
            return Aligned {
                main,
                branch,
                busy: self.initial_busy.take(),
            };
        }
        let mut res = self.align(center);
        res.busy = res.busy.or_else(|| self.initial_busy.take());
        res
    }

    /// Run up to 8 `spread` rounds while main advances, keeping `aigit.main`
    /// aligned if main moved during a round.
    fn spread_loop(
        &mut self,
        center: &Center,
        turn: &WalkTurn,
        recheck: bool,
        mut aligned: Aligned,
    ) -> WalkPass {
        let mut pass = WalkPass {
            start_main: None,
            brought_any: false,
            errored: false,
            busy_locks: Vec::new(),
            enlisted: Vec::new(),
            aligned_main: None,
            aligned_branch: None,
            align_busy: None,
            close_busy: Vec::new(),
        };
        for round in 0..8 {
            let outcome = match spread::run_pass(center, turn, &self.skip, recheck && round == 0) {
                Ok(outcome) => outcome,
                Err(e) => {
                    eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message);
                    pass.errored = true;
                    break;
                }
            };
            let skipped_busy = outcome.skipped_busy();
            pass.brought_any |= !outcome.brought.is_empty();
            for dir in outcome.brought {
                push_unique(&mut self.brought, dir);
            }
            if outcome.start_main.is_some() {
                pass.start_main = outcome.start_main.clone();
                pass.busy_locks = outcome.busy_locks;
                pass.enlisted = outcome.enlisted;
            }
            let cur_main = center.git.ref_commit(MAIN).ok().flatten();
            if cur_main != aligned.main {
                aligned = self.align(center);
            }
            if skipped_busy && cur_main == outcome.start_main {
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
}

/// Where the branch `main` stood after an alignment.
struct Aligned {
    main: Option<String>,
    branch: Option<String>,
    busy: Option<BusyLock>,
}

/// Carry landed commits to the branch `main` once for a batch of work.
fn align_after_batch(center: &Center) -> AlignResult {
    match mirror::align(center, AlignMode::AfterBatch) {
        Ok(res) => res,
        Err(e) => {
            let name = &center.main_branch;
            eprintln!("aigit: 没能让分支 {name} 跟上主干：{}", e.message);
            AlignResult::default()
        }
    }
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

/// What the post-release recheck found for the walk.
enum Recheck {
    Done,
    Work,
    BusyFreed,
}

/// After letting go of the walk lock: walk again if main moved, a directory
/// was connected, a skipped transient lock was freed, or the branch `main`
/// still needs aligning. Without a walk of its own this round (`pass` is
/// `None`), a process only walks for what it changed itself.
fn recheck_walk(center: &Center, pass: Option<&WalkPass>, busy_reloops: u8) -> Recheck {
    let cur_main = center.git.ref_commit(MAIN).ok().flatten();
    let Some(pass) = pass else {
        return match walk_need(center, cur_main.as_deref()) {
            WalkNeed::None => Recheck::Done,
            WalkNeed::Spread | WalkNeed::AlignOnly => Recheck::Work,
        };
    };
    let busy_freed =
        |locks: &[BusyLock]| busy_reloops < MAX_BUSY_RELOOPS && locks.iter().any(BusyLock::is_free);
    if !pass.errored && mirror::branch::follows(center) {
        if pass.start_main.is_some()
            && enlisted_gitdirs(center)
                .ok()
                .is_some_and(|now_dirs| now_dirs.iter().any(|d| !pass.enlisted.contains(d)))
        {
            let _ = progress::reset_seen(center);
            return Recheck::Work;
        }
        if needs_spread_at(center, cur_main.as_deref()).unwrap_or(false) {
            if !pass.skipped_busy() || cur_main != pass.start_main {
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

#[cfg(test)]
mod tests {
    use super::Walker;
    use crate::follow::BusyLock;
    use crate::mirror::AlignResult;
    use std::path::PathBuf;

    #[test]
    fn walker_records_initial_align_and_deduplicates_brought_and_skip() {
        let mut walker = Walker::new(AlignResult {
            caught_up: Some(PathBuf::from("/repo")),
            failed: Some(PathBuf::from("/repo")),
            busy: Some(BusyLock::AlreadyFreed),
        });
        assert_eq!(walker.initial_busy, Some(BusyLock::AlreadyFreed));
        assert_eq!(walker.skip, vec![PathBuf::from("/repo")]);

        // Recording the same caught_up/failed path again does not duplicate entries.
        let busy = walker.record_align(AlignResult {
            caught_up: Some(PathBuf::from("/repo")),
            failed: Some(PathBuf::from("/repo")),
            busy: None,
        });
        assert_eq!(busy, None);
        assert_eq!(walker.skip, vec![PathBuf::from("/repo")]);
        assert_eq!(walker.into_brought(), vec!["/repo"]);
    }
}
