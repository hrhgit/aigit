//! Finalizing `merging` records and moving a worktree's HEAD and index onto
//! main (delegating `aigit.main` moves to `mirror::branch::advance`).
use super::WorkDir;
use super::apply::IndexReset;
use super::reverted::{adjust_base_for_reverts, own_reverts};
use super::state::Merging;
use crate::center::Center;
use crate::mirror::{self, Advance, AdvanceOutcome, Checkout, Who};
use aigit_core::error::{Error, Result, err};
use aigit_core::platform::{failpoint, now, test_pause};
use aigit_core::{ExistingEntry, RefUpdate, TreeEdit, TreeEditor};

/// Outcome of `WorkDir::finalize`: decided cleanly without lock-outside guessing or spin-retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FinalizeOutcome {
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
    /// and after `reset_index`, gates test hooks on `with_test_hooks`, checks
    /// `from == to` in one place, rolls back the index on race/busy, and always
    /// clears `self`'s position cache.
    pub(crate) fn advance_index_and_ref(
        &self,
        center: &Center,
        branch: Option<&str>,
        from: &str,
        to: &str,
        message: &str,
        with_test_hooks: bool,
    ) -> Result<AdvanceOutcome> {
        self.ensure_worktree()?;
        let (h1, b1) = self.git.head_position(&self.gitdir)?;
        if h1 != from || b1.as_deref() != branch {
            return Ok(AdvanceOutcome::Moved { now: Some(h1) });
        }
        let from_tree = center.git.tree_of(from)?;
        let to_tree = center.git.tree_of(to)?;
        let changed_index = from_tree != to_tree;
        if changed_index && self.merge_index(&from_tree, &to_tree)? == IndexReset::LockBusy {
            return Ok(AdvanceOutcome::Busy {
                detail: "index.lock 被占用".to_string(),
            });
        }
        if with_test_hooks {
            failpoint("merge_index");
            test_pause("finalize_move_head");
        }
        let (h2, b2) = self.git.head_position(&self.gitdir)?;
        if h2 != from || b2.as_deref() != branch {
            if changed_index && center.git.tree_of(&h2).ok().as_deref() == Some(from_tree.as_str())
            {
                let _ = self.reset_index(&from_tree);
            }
            return Ok(AdvanceOutcome::Moved { now: Some(h2) });
        }
        if from == to {
            self.clear_position();
            return Ok(AdvanceOutcome::AlreadyThere);
        }
        let target = branch.unwrap_or("HEAD");
        let res = match self.git.update_ref(target, to, Some(from), Some(message))? {
            RefUpdate::Moved => Ok(AdvanceOutcome::Advanced),
            RefUpdate::AlreadyThere => Ok(AdvanceOutcome::AlreadyThere),
            RefUpdate::Raced { now } => {
                self.restore_index_if_at(from, &from_tree, changed_index);
                Ok(AdvanceOutcome::Moved { now })
            }
            RefUpdate::LockBusy { detail } => {
                self.restore_index_if_at(from, &from_tree, changed_index);
                Ok(AdvanceOutcome::Busy { detail })
            }
        };
        self.clear_position();
        res
    }

    pub(crate) fn restore_index_if_at(&self, commit: &str, tree: &str, changed: bool) {
        if changed
            && self
                .git
                .head_position(&self.gitdir)
                .ok()
                .is_some_and(|(h, _)| h == commit)
        {
            let _ = self.reset_index(tree);
        }
    }

    /// Move HEAD + index for `abandon`: uses `mirror::advance` for `aigit.main`
    /// and `advance_index_and_ref` for any other branch or detached HEAD.
    pub(super) fn reset_head_and_index(
        &self,
        center: &Center,
        branch: Option<&str>,
        from: &str,
        to: &str,
    ) -> Result<()> {
        let main_ref = mirror::branch::branch_ref(center);
        let outcome = if branch == Some(main_ref.as_str()) {
            mirror::advance(
                center,
                Advance {
                    branch: &main_ref,
                    from,
                    to,
                    checkout: Some(Checkout::IndexOnly {
                        wd: self,
                        with_test_hooks: false,
                    }),
                    who: Who::User,
                    message: "aigit: abandon",
                    sync_seen: true,
                    lock_held: false,
                },
            )?
        } else {
            self.advance_index_and_ref(center, branch, from, to, "aigit: abandon", false)?
        };
        self.clear_position();
        match outcome {
            AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => Ok(()),
            AdvanceOutcome::Moved { .. } => err(
                "busy",
                "这个目录的 HEAD 在中途被别的 git 操作改了，稍后再试",
            ),
            AdvanceOutcome::Busy { .. } => err(
                "busy",
                "这个目录里有别的 git 操作正在更新引用或索引，稍后再试",
            ),
            AdvanceOutcome::Blocked { why, .. } => err("blocked", why),
        }
    }

    /// The files contain `main` now; HEAD is yet to say so (`finalize`).
    pub(super) fn merging_in(&mut self, main: String, auto: bool) -> Result<()> {
        let head = self.head()?;
        let branch = self.branch()?;
        self.state.merging = Some(Merging {
            main,
            head,
            branch,
            auto,
        });
        Ok(())
    }

    /// Compute the target commit for `finalize`: fast-forward straight to `main`
    /// when `head` is an ancestor of `main`, or build a merge commit carrying
    /// `Aigit-Catch-Up: <main>` joining local commits with `main`.
    ///
    /// Adjusts `fork` for own reverts via the shared helper (Req 3) and, when a
    /// genuine conflict was resolved in the worktree, copies ONLY the conflicting
    /// paths from `tree` onto `committed.tree` so uncommitted edits on other
    /// files and untracked files are never silently committed (F08).
    fn compute_finalize_head(
        &self,
        center: &Center,
        head: &str,
        main: &str,
        fork: Option<String>,
        tree: &str,
    ) -> Result<String> {
        if fork.as_deref() == Some(head) {
            return Ok(main.to_string());
        }
        let fork =
            fork.ok_or_else(|| Error::new("unrelated", "这个目录的历史和主干没有共同的提交"))?;
        let ours = center.git.tree_of(head)?;
        let main_tree = center.git.tree_of(main)?;
        let reverts = own_reverts(center, self, &fork, main)?;
        let merge_base = if reverts.is_empty() {
            fork
        } else {
            let fork_tree = center.git.tree_of(&fork)?;
            adjust_base_for_reverts(center, &fork_tree, &ours, &main_tree, &reverts)?.0
        };
        let committed = center.merge_trees(&merge_base, &ours, &main_tree)?;
        let joined = if committed.clean() {
            committed.tree
        } else {
            let mut editor = TreeEditor::new(&center.git);
            let mut edits = Vec::with_capacity(committed.conflicts.len());
            for path in &committed.conflicts {
                let pb = path.as_bytes();
                let edit = match editor.lookup(tree, pb)? {
                    Some(ExistingEntry::File { mode, oid }) => TreeEdit::Set { mode, oid },
                    _ => TreeEdit::Remove,
                };
                edits.push((pb.to_vec(), edit));
            }
            editor.apply(&committed.tree, &edits)?
        };
        let message = format!(
            "aigit: 并入主干 {}\n\n{}: {main}\n",
            &main[..main.len().min(12)],
            aigit_core::trailers::CATCH_UP
        );
        center
            .git
            .commit_tree(&joined, &[head, main], &message, &self.ident(), now())
    }

    /// Finish a pending `merging` record: move index and HEAD onto `merging.main`
    /// in one attempt without spin-waiting. Returns `Done`, `Moved`, or `Busy`
    /// (for `Who::User`, `Busy` is turned into `Err("busy")`).
    pub(super) fn finalize(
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
        let stale_head = !center.git.is_ancestor(&m.head, &head)?
            || ((who == Who::Follow || m.auto) && head != m.head);
        if stale_branch || stale_head {
            self.state.merging = None;
            self.save()?;
            if who == Who::User {
                eprintln!(
                    "aigit: 先前未完成的并入主干（目标 {}）已作废：当前分支或 HEAD 已被改动，未自动快进。",
                    &m.main[..m.main.len().min(12)]
                );
            }
            return Ok(FinalizeOutcome::Moved);
        }
        let on_main = branch.as_deref() == Some(main_ref.as_str());
        let effective_who = if m.auto && on_main { Who::Follow } else { who };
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
            self.state.merging = None;
            self.save()?;
            return Ok(FinalizeOutcome::Done);
        }
        if effective_who == Who::Follow && on_main && fork.as_deref() != Some(head.as_str()) {
            self.state.merging = None;
            self.save()?;
            return Ok(FinalizeOutcome::Moved);
        }
        let new_head = self.compute_finalize_head(center, &head, &m.main, fork, tree)?;
        let msg = if effective_who == Who::Follow {
            "aigit: follow main"
        } else {
            "aigit: sync"
        };
        let outcome = if on_main {
            mirror::advance(
                center,
                Advance {
                    branch: &main_ref,
                    from: &head,
                    to: &new_head,
                    checkout: Some(Checkout::IndexOnly {
                        wd: self,
                        with_test_hooks: true,
                    }),
                    who: effective_who,
                    message: msg,
                    sync_seen: true,
                    lock_held: false,
                },
            )?
        } else {
            self.advance_index_and_ref(center, branch.as_deref(), &head, &new_head, msg, true)?
        };
        self.clear_position();
        self.finish_finalize(center, &m, branch.as_deref(), on_main, who, outcome)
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
                self.state.merging = None;
                self.save()?;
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
            AdvanceOutcome::Busy { .. } => {
                if who == Who::User {
                    err(
                        "busy",
                        "这个目录里有别的 git 操作正在更新引用或索引，稍后再试",
                    )
                } else {
                    Ok(FinalizeOutcome::Busy)
                }
            }
            AdvanceOutcome::Blocked { why, .. } => err("blocked", why),
        }
    }
}
