//! One queue invocation accumulates its own results. Neither directory
//! selection nor rechecking depends on another invocation completing a pass.
use super::progress::BusyLock;
use super::{scheduler, spread};
use crate::center::Center;
use crate::mirror::{self, AlignMode, AlignResult};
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

pub(crate) struct WalkPass {
    aligned: Aligned,
    main: Option<String>,
    close_busy: Vec<BusyLock>,
    progressed: bool,
}

/// Multi-round walk state owned by `follow` for one `aigit queue run`.
pub(crate) struct FollowRun {
    /// Directories main was brought into (`brought` in the reply).
    brought: Vec<String>,
    /// Main checkouts whose `followCommand` already failed in the current round.
    skip: Vec<PathBuf>,
    /// A transient lock that blocked the first alignment (from `prepare`).
    initial_busy: Option<BusyLock>,
    busy_reloops: u8,
    first_round: bool,
}

impl FollowRun {
    pub(crate) fn new(initial: AlignResult) -> Self {
        let mut run = Self {
            brought: Vec::new(),
            skip: Vec::new(),
            initial_busy: None,
            busy_reloops: 0,
            first_round: true,
        };
        run.initial_busy = run.record_align(initial);
        run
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

    pub(crate) fn step(&mut self, center: &Center) -> Result<WalkPass> {
        let first = std::mem::take(&mut self.first_round);
        if !first {
            self.skip.clear();
        }
        let aligned = self.first_align(center);
        let pass = spread::run_pass(center, &self.skip, first)?;
        let progressed = !pass.brought.is_empty();
        for dir in pass.brought {
            push_unique(&mut self.brought, dir);
        }
        let close_busy = workdir::close_done_at_main(center, true)?;
        Ok(WalkPass {
            aligned,
            main: pass.start_main,
            close_busy,
            progressed,
        })
    }

    pub(crate) fn recheck(
        &mut self,
        center: &Center,
        pass: Option<&WalkPass>,
        external_progress: bool,
    ) -> Result<bool> {
        if external_progress || pass.is_some_and(|p| p.progressed) {
            self.busy_reloops = 0;
        }
        let Some(main) = center.git.ref_commit(MAIN)? else {
            return Ok(false);
        };
        if !mirror::branch::follows(center) || !center.main_branch_current()? {
            return Ok(false);
        }
        if pass.is_some_and(|p| p.main.as_ref().is_some_and(|m| m != &main))
            || scheduler::pending(center, &main, false)?
        {
            return Ok(true);
        }
        // Alignment errors are reported by the mirror. A broken local branch
        // must not turn independent worktree follow into a queue failure.
        let align = mirror::needs_align(center, Some(&main)).unwrap_or(false);
        let Some(pass) = pass else { return Ok(align) };
        // Unlike directory waits, releasing a branch lock doesn't advance
        // the wake ID. Yield before the last probe so an unlock immediately
        // after it can be picked up by a different command.
        if align && pass.aligned.busy.is_some() {
            crate::queue::release_follow(center);
        }
        if align
            && (pass.aligned.main.as_ref() != Some(&main)
                || pass.aligned.branch != mirror::state::branch_at(center).ok().flatten())
        {
            return Ok(true);
        }
        if self.busy_reloops < MAX_BUSY_RELOOPS
            && (scheduler::wake_ready(center)?
                || (align && pass.aligned.busy.as_ref().is_some_and(BusyLock::is_free))
                || pass.close_busy.iter().any(BusyLock::is_free))
        {
            self.busy_reloops += 1;
            return Ok(true);
        }
        Ok(false)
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
            complain!("aigit: 没能让分支 {name} 跟上主干：{}", e.message);
            AlignResult::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FollowRun;
    use crate::follow::BusyLock;
    use crate::mirror::AlignResult;
    use std::path::PathBuf;

    #[test]
    fn run_records_initial_align_and_deduplicates_brought_and_skip() {
        let mut run = FollowRun::new(AlignResult {
            caught_up: Some(PathBuf::from("/repo")),
            failed: Some(PathBuf::from("/repo")),
            busy: Some(BusyLock::AlreadyFreed),
        });
        assert_eq!(run.initial_busy, Some(BusyLock::AlreadyFreed));
        assert_eq!(run.skip, vec![PathBuf::from("/repo")]);

        // Recording the same caught_up/failed path again does not duplicate entries.
        let busy = run.record_align(AlignResult {
            caught_up: Some(PathBuf::from("/repo")),
            failed: Some(PathBuf::from("/repo")),
            busy: None,
        });
        assert_eq!(busy, None);
        assert_eq!(run.skip, vec![PathBuf::from("/repo")]);
        assert_eq!(run.into_brought(), vec!["/repo"]);
    }
}
