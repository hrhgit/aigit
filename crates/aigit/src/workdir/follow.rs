//! Main brought into a directory's files by an external program (`aigit.followCommand`),
//! for a directory whose files aigit should not write itself (e.g. CoW lower swap,
//! remote/container filesystem).
use super::WorkDir;
use super::finalize::FinalizeOutcome;
use super::snapshot::SnapshotScope;
use super::state::{Following, Merging};
use crate::center::Center;
use crate::mirror::Who;
use crate::mirror::branch::{branch_ref, seen_key};
use crate::plugin::exec::{self, Called, Places};
use aigit_core::error::Result;
use aigit_core::platform::{self, failpoint};
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;

/// The program, a command line run as git runs `core.editor`.
pub const KEY: &str = "aigit.followCommand";
const TIMEOUT_KEY: &str = "aigit.followTimeout";
const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Outcome of `follow_by` / `settle_follow`: cleanly distinguishes content mismatch
/// (`Blocked`) from finalize lock/race (`Deferred`) and stale-branch/HEAD abort (`Aborted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FollowOutcome {
    /// Files match main and HEAD/index moved onto main.
    CaughtUp,
    /// Blocked by ignored files, failed followCommand, or files not matching main.
    Blocked,
    /// Worktree or branch lock busy / raced before finalize; retry next round.
    Deferred,
    /// Leftover `following` cleared because branch or HEAD moved away since it started.
    Aborted,
}

impl WorkDir {
    /// `aigit.followCommand` as git reads it here, worktree configuration included.
    pub(crate) fn follow_command(&self) -> Result<Option<String>> {
        self.git.config(KEY)
    }

    /// Run `aigit.followCommand` to update worktree files, guarding `locate` and
    /// `ignored_in_the_way` first, then settle via `taken_in` -> `reached_main`.
    pub(super) fn follow_by(
        &mut self,
        center: &Center,
        line: &str,
        run: Following,
    ) -> Result<FollowOutcome> {
        self.ensure_worktree()?;
        let run_main = run.main.clone();
        if let Some(lost) = self.ignored_in_the_way(&run.from, &run.to)? {
            let msg = format!(
                "没有运行 {KEY}：有被 git 忽略的文件挡着主干的新文件（{}）。把它们挪走或者删掉后再试",
                lost.summary()
            );
            self.state.catch_up_error.set(msg, run_main);
            self.save()?;
            return Ok(FollowOutcome::Blocked);
        }
        let paths = center.git.changed_paths(&run.from, &run.to)?;
        // F11 / Req 3: when crossing only own reverts (`run.from == run.to`,
        // `paths` empty), no worktree files need to change — settle directly
        // without invoking external `followCommand`.
        if paths.is_empty() {
            self.state.merging = Some(Merging {
                main: run.main.clone(),
                head: run.head,
                branch: run.branch,
                auto: true,
            });
            return match self.taken_in(center, &run.to, &run.main, &run.base)? {
                FinalizeOutcome::Done => Ok(FollowOutcome::CaughtUp),
                FinalizeOutcome::Busy => Ok(FollowOutcome::Deferred),
                FinalizeOutcome::Moved => Ok(FollowOutcome::Aborted),
            };
        }
        let input = json!({
            "dir": self.root.to_string_lossy(),
            "git_dir": self.gitdir.to_string_lossy(),
            "head": run.head,
            "old_main": run.base,
            "new_main": run.main,
            "tree": run.to,
            "paths": paths,
        });
        self.state.following = Some(run);
        self.save()?;
        let limit = center.git.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
        exec::sweep(
            &center.dir,
            "follow-",
            Duration::from_secs(3600).max(limit * 2),
        );
        let mut cmd = platform::shell_command(line);
        cmd.current_dir(&self.root);
        Called::Follow.prepare(&mut cmd, &Places::of(center));
        let scratch = exec::scratch(&center.dir, &format!("follow-{}", std::process::id()))?;
        let ran = exec::run(cmd, &scratch, &format!("{input}\n"), limit, &|| Ok(false))?;
        failpoint("follow_ran");
        if let Some(why) = ran.failure(limit, 400) {
            self.state.following = None;
            self.state
                .catch_up_error
                .set(format!("{KEY} 没有把主干并进这个目录：{why}"), run_main);
            self.save()?;
            return Ok(FollowOutcome::Blocked);
        }
        // Only `paths` were for it to write. If the worktree vanished meanwhile,
        // `settle` returns `Err("worktree_missing")` without clearing `following`.
        let outcome = self.settle(center, Some(&paths), Who::Follow)?;
        if outcome == FollowOutcome::Blocked {
            let msg = format!("{KEY} 说做完了，但目录里的文件不是主干的样子，这次不算并上");
            self.state.catch_up_error.set(msg, run_main);
            self.save()?;
        }
        Ok(outcome)
    }

    /// Settle a leftover `following` record (from a previously killed `followCommand`).
    pub(super) fn settle_follow(&mut self, center: &Center, who: Who) -> Result<FollowOutcome> {
        self.settle(center, None, who)
    }

    fn settle(
        &mut self,
        center: &Center,
        named: Option<&[String]>,
        who: Who,
    ) -> Result<FollowOutcome> {
        let Some(run) = self.state.following.clone() else {
            return Ok(FollowOutcome::Deferred);
        };
        self.ensure_worktree()?;
        let (cur_head, cur_branch) = self.position()?;
        let main_ref = branch_ref(center);
        let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
        let seen_ok =
            !on_main || center.cli.get(&seen_key(center))?.as_deref() == Some(cur_head.as_str());
        if cur_head != run.head || run.branch.as_deref() != cur_branch.as_deref() || !seen_ok {
            self.state.following = None;
            self.save()?;
            if who == Who::User {
                eprintln!(
                    "aigit: 先前未完成的自动跟主干（目标 {}）已作废：当前分支或 HEAD 已被改动，未自动快进。",
                    &run.main[..run.main.len().min(12)]
                );
            }
            return Ok(FollowOutcome::Aborted);
        }
        let now = match named {
            Some(paths) => {
                self.snapshot_scope(center, SnapshotScope::Named(paths))?
                    .tree
            }
            None => self.snapshot(center)?,
        };
        let paths: HashSet<String> = center
            .git
            .changed_paths(&run.from, &run.to)?
            .into_iter()
            .collect();
        let left = center.git.changed_paths(&now, &run.to)?;
        let done = !left.iter().any(|path| paths.contains(path));
        self.state.following = None;
        if !done {
            self.save()?;
            return Ok(FollowOutcome::Blocked);
        }
        self.state.merging = Some(Merging {
            main: run.main.clone(),
            head: run.head,
            branch: run.branch,
            auto: true,
        });
        match self.taken_in(center, &now, &run.main, &run.base)? {
            FinalizeOutcome::Done => Ok(FollowOutcome::CaughtUp),
            FinalizeOutcome::Busy => Ok(FollowOutcome::Deferred),
            FinalizeOutcome::Moved => Ok(FollowOutcome::Aborted),
        }
    }
}
