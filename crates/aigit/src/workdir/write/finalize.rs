//! Finalizing `merging` records and moving a worktree's HEAD and index onto
//! main (delegating `aigit.main` moves to `mirror::branch::advance`).
use super::super::WorkDir;
use super::super::git_locks;
use super::super::state::Merging;
use super::apply::IndexMove;
use super::recover_files::{MAIN_JOURNAL, WriteStep, raced_past};
use crate::center::Center;
use crate::mirror::{self, Advance, AdvanceOutcome, Checkout, Who};
use aigit_core::RefUpdate;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform::{failpoint, now, test_pause};
use std::path::Path;

/// Staged-only content in the way of an index move: nothing was written.
fn staged_blocked(paths: &[String]) -> AdvanceOutcome {
    AdvanceOutcome::Blocked {
        why: super::index_guard::staged_why(paths),
        dirty: true,
    }
}

/// Outcome of `WorkDir::finalize`: decided cleanly without lock-outside guessing or spin-retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workdir) enum FinalizeOutcome {
    /// HEAD and index moved onto `merging.main`, and `merging` was cleared.
    Done,
    /// HEAD/branch/main moved elsewhere concurrently; stale `merging` was cleared.
    Moved,
    /// Ref lock, `index.lock`, or `branch.lock` is busy right now; `merging` kept for next round.
    Busy,
}

impl WorkDir {
    /// Unified index-and-ref advancement for both `aigit.main` (called inside
    /// `mirror::branch::advance` under `branch.lock`) and any other branch /
    /// detached HEAD: verifies worktree liveness, checks `<gitdir>/HEAD` before
    /// and after moving the index, checks
    /// `from == to` in one place. When a commit wins a race, the journal
    /// determines whether the commit took the installed index.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn advance_index_and_ref(
        &self,
        center: &Center,
        branch: Option<&str>,
        from: &str,
        to: &str,
        message: &str,
        mode: IndexMove,
        journal: Option<&Path>,
    ) -> Result<AdvanceOutcome> {
        self.ensure_worktree()?;
        let (h1, b1) = self.git.head_position(&self.gitdir)?;
        if h1 != from || b1.as_deref() != branch {
            return Ok(AdvanceOutcome::Moved { now: Some(h1) });
        }
        let from_tree = center.git.tree_of(from)?;
        let to_tree = center.git.tree_of(to)?;
        let write = match self.staged_write_plan(center, &from_tree, &to_tree, mode)? {
            Ok(write) => write,
            Err(paths) => return Ok(staged_blocked(&paths)),
        };
        if let Err(e) = write.apply(self, journal) {
            if e.code == "busy" {
                return Ok(AdvanceOutcome::Busy { detail: e.message });
            }
            return Err(e);
        }
        let records = write.records;
        if let Some(jpath) = journal
            && mode == IndexMove::Abandon
            && records.is_empty()
        {
            WriteStep::record_index(jpath, Vec::new())?;
        }
        if mode != IndexMove::Abandon {
            failpoint("merge_index");
            test_pause("finalize_move_head");
        }
        let (h2, b2) = self.git.head_position(&self.gitdir)?;
        if h2 != from || b2.as_deref() != branch {
            // A concurrent commit may already own these entries. Leave both
            // index and files to the same journal verdict on the next open.
            if journal.is_none() {
                self.rollback_index_entries(&records, from.len())?;
            }
            return Ok(AdvanceOutcome::Moved { now: Some(h2) });
        }
        if from == to {
            self.clear_position();
            return Ok(AdvanceOutcome::AlreadyThere);
        }
        let target = branch.unwrap_or("HEAD");
        let advance = || {
            if mode == IndexMove::Follow && target.starts_with("refs/heads/aigit/") {
                self.git.advance_checkout_branch(target, to, from, message)
            } else {
                self.git.update_ref(target, to, Some(from), Some(message))
            }
        };
        let res = match WriteStep::move_ref(&self.git, journal, target, to, advance)? {
            RefUpdate::Moved => Ok(AdvanceOutcome::Advanced),
            RefUpdate::AlreadyThere => Ok(AdvanceOutcome::AlreadyThere),
            res @ RefUpdate::Raced { .. } if raced_past(&self.git, &res, to)? => {
                Ok(AdvanceOutcome::AlreadyThere)
            }
            RefUpdate::Raced { now } => {
                if journal.is_none() {
                    self.rollback_index_entries(&records, from.len())?;
                }
                Ok(AdvanceOutcome::Moved { now })
            }
            RefUpdate::LockBusy { detail } => {
                self.rollback_index_entries(&records, from.len())?;
                Ok(AdvanceOutcome::Busy { detail })
            }
        };
        self.clear_position();
        res
    }

    /// Move HEAD + index for `abandon`: uses `mirror::advance` for `aigit.main`
    /// and `advance_index_and_ref` for any other branch or detached HEAD.
    pub(in crate::workdir) fn reset_head_and_index(
        &self,
        center: &Center,
        branch: Option<&str>,
        from: &str,
        to: &str,
    ) -> Result<()> {
        let main_ref = mirror::branch::branch_ref(center);
        let jpath = self.pending_write();
        let outcome = if branch == Some(main_ref.as_str()) {
            mirror::advance(
                center,
                Advance {
                    branch: &main_ref,
                    from,
                    to,
                    checkout: Some(Checkout::IndexOnly {
                        wd: self,
                        mode: IndexMove::Abandon,
                        journal: Some(&jpath),
                    }),
                    who: Who::User,
                    message: "aigit: abandon",
                    sync_seen: true,
                    lock_held: false,
                },
            )?
        } else {
            self.advance_index_and_ref(
                center,
                branch,
                from,
                to,
                "aigit: abandon",
                IndexMove::Abandon,
                Some(&jpath),
            )?
        };
        self.clear_position();
        match outcome {
            AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => Ok(()),
            AdvanceOutcome::Moved { .. } => err(
                "busy",
                "这个目录的 HEAD 在中途被别的 git 操作改了，稍后再试",
            ),
            AdvanceOutcome::Busy { detail } => Err(self.explain_git_locks(git_locks::busy(detail))),
            AdvanceOutcome::Blocked { why, .. } => err("blocked", why),
        }
    }

    /// The files contain `main` now; HEAD is yet to say so (`finalize`).
    pub(in crate::workdir) fn merging_in(&mut self, main: String, auto: bool) -> Result<()> {
        let head = self.head()?;
        let branch = self.branch()?;
        self.state.merging = Some(Merging {
            main,
            head,
            branch,
            auto,
            follow_step: None,
            commit_base: None,
        });
        Ok(())
    }

    /// Compute the target commit for `finalize`: fast-forward straight to `main`
    /// when `head` is an ancestor of `main`, or build a merge commit carrying
    /// `Aigit-Catch-Up: <main>` joining local commits with `main`.
    ///
    /// Separable marker resolutions enter the commit. Binary or overlapping edits use the whole resolved path.
    fn compute_finalize_head(
        &self,
        center: &Center,
        head: &str,
        main: &str,
        fork: Option<String>,
        commit_base: Option<&str>,
        tree: &str,
    ) -> Result<String> {
        if fork.as_deref() == Some(head) {
            return Ok(main.to_string());
        }
        let fork =
            fork.ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))?;
        let base_tree = match commit_base {
            Some(tree) => tree.to_string(),
            None => center.git.tree_of(&fork)?,
        };
        let ours = center.git.tree_of(head)?;
        let main_tree = center.git.tree_of(main)?;
        let committed = center.merge_trees(&base_tree, &ours, &main_tree)?;
        let joined =
            super::super::resolution::resolved_tree(center, committed, &ours, &main_tree, tree)?;
        self.catch_up_commit(center, head, main, &joined)
    }

    fn catch_up_commit(
        &self,
        center: &Center,
        head: &str,
        main: &str,
        tree: &str,
    ) -> Result<String> {
        let message = format!(
            "aigit: 并入主干 {}\n\n{}: {main}\n",
            &main[..main.len().min(12)],
            aigit_core::trailers::CATCH_UP
        );
        center
            .git
            .commit_tree(tree, &[head, main], &message, &self.ident(), now())
    }

    /// The successor already contains the incoming changes. Only join its
    /// history to that exact main, never fold in later staged or disk edits.
    pub(super) fn join_received(
        &mut self,
        center: &Center,
        step: &WriteStep,
        head: &str,
        path: &Path,
    ) -> Result<()> {
        let joined = match &step.ref_to {
            Some(commit) => commit.clone(),
            None => self.catch_up_commit(center, head, &step.to, &center.git.tree_of(head)?)?,
        };
        let outcome = self.advance_finalize(
            center,
            step.branch.as_deref(),
            head,
            &joined,
            Who::User,
            Some(path),
        )?;
        self.clear_position();
        match outcome {
            AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => Ok(()),
            AdvanceOutcome::Blocked { why, .. } => err("blocked", why),
            AdvanceOutcome::Busy { detail } => err("busy", detail),
            AdvanceOutcome::Moved { .. } => err("busy", "恢复期间分支有变化，稍后再试"),
        }
    }

    /// Finish a pending `merging` record: move index and HEAD onto `merging.main`
    /// in one attempt without spin-waiting. Returns `Done`, `Moved`, or `Busy`
    /// (for `Who::User`, `Busy` is turned into `Err("busy")`).
    pub(in crate::workdir) fn finalize(
        &mut self,
        center: &Center,
        tree: &str,
        who: Who,
    ) -> Result<FinalizeOutcome> {
        let Some(m) = self.state.merging.clone() else {
            return Ok(FinalizeOutcome::Moved);
        };
        if !self.state.unresolved.is_empty() {
            return Ok(FinalizeOutcome::Moved);
        }
        let (head, branch) = self.position()?;
        let main_ref = mirror::branch::branch_ref(center);
        let stale_branch = m.branch.as_deref() != branch.as_deref();
        if !stale_branch && m.auto && head != m.head && center.git.is_ancestor(&m.main, &head)? {
            self.finish_follow(center, &m)?;
            return Ok(FinalizeOutcome::Done);
        }
        let stale_head = !center.git.is_ancestor(&m.head, &head)?
            || ((who == Who::Follow || m.auto) && head != m.head);
        if stale_branch || stale_head {
            self.state.merging = None;
            self.save()?;
            if who == Who::User {
                complain!(
                    "aigit: 先前未完成的并入主干（目标 {}）已作废：当前分支或 HEAD 已被改动，未自动快进。",
                    &m.main[..m.main.len().min(12)]
                );
            }
            return Ok(FinalizeOutcome::Moved);
        }
        let on_main = branch.as_deref() == Some(main_ref.as_str());
        let effective_who = if m.auto && on_main && !self.in_step.get() {
            Who::Follow
        } else {
            who
        };
        let fork = center.git.merge_base(&head, &m.main)?;
        if fork.as_deref() == Some(m.main.as_str()) {
            if on_main && head == m.main {
                let _ = mirror::advance(
                    center,
                    Advance {
                        branch: &main_ref,
                        from: &head,
                        to: &head,
                        checkout: None,
                        who,
                        message: "aigit: sync",
                        sync_seen: true,
                        lock_held: false,
                    },
                )?;
            }
            self.finish_follow(center, &m)?;
            return Ok(FinalizeOutcome::Done);
        }
        if effective_who == Who::Follow && on_main && fork.as_deref() != Some(head.as_str()) {
            self.state.merging = None;
            self.save()?;
            return Ok(FinalizeOutcome::Moved);
        }
        let new_head = self.compute_finalize_head(
            center,
            &head,
            &m.main,
            fork,
            m.commit_base.as_deref(),
            tree,
        )?;
        let path = self.pending_write();
        let outcome = self.advance_finalize(
            center,
            branch.as_deref(),
            &head,
            &new_head,
            effective_who,
            path.is_file().then_some(path.as_path()),
        )?;
        self.clear_position();
        self.finish_finalize(center, &m, branch.as_deref(), on_main, who, outcome)
    }

    fn advance_finalize(
        &mut self,
        center: &Center,
        branch: Option<&str>,
        head: &str,
        new_head: &str,
        effective_who: Who,
        journal: Option<&Path>,
    ) -> Result<AdvanceOutcome> {
        let msg = if effective_who == Who::Follow {
            "aigit: follow main"
        } else {
            "aigit: sync"
        };
        let mode = if effective_who == Who::Follow {
            IndexMove::Follow
        } else {
            IndexMove::Sync
        };
        let main_ref = mirror::branch::branch_ref(center);
        if branch == Some(main_ref.as_str()) {
            mirror::advance(
                center,
                Advance {
                    branch: &main_ref,
                    from: head,
                    to: new_head,
                    checkout: Some(Checkout::IndexOnly {
                        wd: self,
                        mode,
                        journal,
                    }),
                    who: effective_who,
                    message: msg,
                    sync_seen: true,
                    lock_held: journal == Some(center.dir.join(MAIN_JOURNAL).as_path()),
                },
            )
        } else {
            self.advance_index_and_ref(center, branch, head, new_head, msg, mode, journal)
        }
    }

    fn finish_finalize(
        &mut self,
        center: &Center,
        m: &Merging,
        branch: Option<&str>,
        on_main: bool,
        who: Who,
        outcome: AdvanceOutcome,
    ) -> Result<FinalizeOutcome> {
        match outcome {
            AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => {
                failpoint("merge_head");
                self.finish_follow(center, m)?;
                Ok(FinalizeOutcome::Done)
            }
            AdvanceOutcome::Moved { .. } => {
                let keep = !on_main
                    && !m.auto
                    && self
                        .git
                        .head_position(&self.gitdir)
                        .ok()
                        .is_some_and(|(h, b)| {
                            b.as_deref() == branch
                                && center.git.is_ancestor(&m.head, &h).unwrap_or(false)
                        });
                if !keep {
                    self.state.merging = None;
                    self.save()?;
                }
                Ok(if keep {
                    FinalizeOutcome::Busy
                } else {
                    FinalizeOutcome::Moved
                })
            }
            AdvanceOutcome::Busy { detail } => {
                if who == Who::User {
                    Err(self.explain_git_locks(git_locks::busy(detail)))
                } else {
                    Ok(FinalizeOutcome::Busy)
                }
            }
            AdvanceOutcome::Blocked { why, .. } => err("blocked", why),
        }
    }
}
