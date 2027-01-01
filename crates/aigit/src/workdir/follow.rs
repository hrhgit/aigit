//! Main brought into a directory's files by an external program (`aigit.followCommand`),
//! for a directory whose files aigit should not write itself (e.g. CoW lower swap,
//! remote/container filesystem).
//!
//! The `following` record is written before the program runs and stays until
//! the files prove the run complete (then HEAD moves) or prove nothing was
//! written, or until the directory's base contains the record's main (a
//! `sync` brought main in). Meanwhile the written part is main's content, not
//! this directory's: `publish` refuses (`check_follow_settled`) and `sync`
//! brings main in before publishing (`follow_pending`).
use super::WorkDir;
use super::snapshot::SnapshotScope;
use super::state::{Following, Merging};
use super::write::FinalizeOutcome;
use crate::center::Center;
use crate::mirror::Who;
use crate::mirror::branch::{branch_ref, seen_key};
use crate::plugin;
use crate::plugin::exec::{self, Called, Places};
use aigit_core::error::{Error, Result};
use aigit_core::git::MAIN;
use aigit_core::platform::{self, failpoint};
use serde_json::json;
use std::collections::BTreeSet;

/// The program, a command line run as git runs `core.editor`.
pub const KEY: &str = "aigit.followCommand";
const TIMEOUT_KEY: &str = "aigit.followTimeout";
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const KEPT: &str =
    "；写进来的那部分是主干的内容，不算这个目录的修改，发布先停下：运行 aigit sync 把主干并进来";

/// Outcome of `follow_by` / `settle_follow`: cleanly distinguishes content mismatch
/// (`Blocked`) from finalize lock/race (`Deferred`) and a moved branch/HEAD (`Aborted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FollowOutcome {
    /// Files match main and HEAD/index moved onto main.
    CaughtUp,
    /// Blocked by ignored files, failed followCommand, or files not matching main.
    /// `following` stays when part of main was written (`state.following`).
    Blocked,
    /// Worktree or branch lock busy / raced before finalize; retry next round.
    Deferred,
    /// Branch or HEAD moved since the run started: the record went only when
    /// nothing was written or the base already contains its main.
    Aborted,
}

/// What `settle` did with the record.
enum Settled {
    Ended(FollowOutcome),
    /// Kept; `again` when the files allow running the same input once more.
    Kept {
        again: bool,
    },
}

/// What the files show of a run. "Given" paths are those the program was
/// to write (`from..to`); "checked" adds the own edits it had to keep.
struct Found {
    /// Every checked path is at `to`: the current tree, to finish with.
    done: Option<String>,
    /// Every given path still holds its `from` content: nothing was written.
    untouched: bool,
    /// Some given path is still at `from`: writing again can make progress.
    unwritten: bool,
    /// Some given path holds neither content: edited since, or cut off
    /// mid-file. Writing again would overwrite it.
    third: bool,
}

impl WorkDir {
    /// `aigit.followCommand` as git reads it here, worktree configuration included.
    pub(crate) fn follow_command(&self) -> Result<Option<String>> {
        self.git.config(KEY)
    }

    /// Run `aigit.followCommand` for one catch-up step, then settle by the files.
    /// `paths` are what it is to write; with `own` they are what is checked.
    pub(super) fn follow_by(
        &mut self,
        center: &Center,
        line: &str,
        mut run: Following,
        paths: &[String],
        mut own: BTreeSet<String>,
        error_main: &str,
    ) -> Result<FollowOutcome> {
        self.ensure_worktree()?;
        own.extend(paths.iter().cloned());
        run.paths = own.into_iter().collect();
        self.write_by(center, line, run, paths, error_main)
    }

    /// Settle a leftover `following` record (a killed or half-written run).
    /// Automatic catch-up runs the program once more on the same input when
    /// the files allow it and main moved since it last failed.
    pub(super) fn settle_follow(&mut self, center: &Center, who: Who) -> Result<FollowOutcome> {
        let ran_ok = !self.state.following.as_ref().is_some_and(|run| run.failed);
        let again = match self.settle(center, ran_ok)? {
            Settled::Ended(outcome) => return Ok(outcome),
            Settled::Kept { again } => again && who == Who::Follow,
        };
        let Some(main) = center.git.ref_commit(MAIN)? else {
            return Ok(FollowOutcome::Blocked);
        };
        if !again || self.state.catch_up_error.matches_main(&main) || self.midway(false).is_some() {
            return Ok(FollowOutcome::Blocked);
        }
        let (Some(line), Some(run)) = (self.follow_command()?, self.state.following.clone()) else {
            return Ok(FollowOutcome::Blocked);
        };
        let paths = center.git.changed_paths(&run.from, &run.to)?;
        self.write_by(center, &line, run, &paths, &main)
    }

    /// Whether a kept record still holds publishing back. It goes once the
    /// directory's base contains its main: main's content is then the base.
    pub(super) fn follow_pending(&mut self, center: &Center) -> Result<bool> {
        let Some(run) = self.state.following.clone() else {
            return Ok(false);
        };
        if !self.absorbed(center, &run)? {
            return Ok(true);
        }
        self.state.following = None;
        self.save()?;
        Ok(false)
    }

    /// Refuse to publish while a record is kept: the files hold part of main
    /// that would be taken as this directory's own edit.
    pub(super) fn check_follow_settled(&mut self, center: &Center) -> Result<()> {
        if !self.follow_pending(center)? {
            return Ok(());
        }
        let Some(run) = self.state.following.clone() else {
            return Ok(());
        };
        let (head, branch) = self.position()?;
        let paths = center.git.changed_paths(&run.from, &run.to)?;
        let short = |c: &str| c[..c.len().min(12)].to_string();
        let name = |b: &Option<String>| match b {
            Some(b) => b.strip_prefix("refs/heads/").unwrap_or(b).to_string(),
            None => "（分离的 HEAD）".to_string(),
        };
        let listed: Vec<&str> = paths.iter().take(10).map(String::as_str).collect();
        let more = paths.len().saturating_sub(listed.len());
        let message = format!(
            "{KEY} 把主干 {} 写进这个目录时没有写完或无法核实（当时在 {} 的 {}，现在在 {} 的 {}），涉及 {}{}。写进来的是主干的内容，不算这个目录的修改，先不发布。运行 aigit sync 把主干并进来后再发布",
            short(&run.main),
            name(&run.branch),
            short(&run.head),
            name(&branch),
            short(&head),
            listed.join("、"),
            if more > 0 {
                format!(" 等共 {} 个文件", paths.len())
            } else {
                String::new()
            },
        );
        Err(Error::new("stale_follow", message).with(json!({
            "following": run.main,
            "branch": run.branch,
            "head": run.head,
            "now_branch": branch,
            "now_head": head,
            "paths": paths,
        })))
    }

    /// Guard ignored files, record the run, call the program, settle by the files.
    fn write_by(
        &mut self,
        center: &Center,
        line: &str,
        run: Following,
        paths: &[String],
        error_main: &str,
    ) -> Result<FollowOutcome> {
        if let Some(lost) = self.ignored_in_the_way(&run.from, &run.to)? {
            let msg = format!(
                "没有运行 {KEY}：有被 git 忽略的文件挡着主干的新文件（{}）。把它们挪走或者删掉后再试",
                lost.summary()
            );
            self.state.catch_up_error.set(msg, error_main.to_string());
            self.save()?;
            return Ok(FollowOutcome::Blocked);
        }
        let failure = self.call(center, line, run, paths)?;
        // If the worktree vanished meanwhile, `settle` returns
        // `Err("worktree_missing")` without touching `following`.
        let outcome = match self.settle(center, failure.is_none())? {
            Settled::Ended(outcome) => outcome,
            Settled::Kept { .. } => FollowOutcome::Blocked,
        };
        if outcome == FollowOutcome::Blocked
            || (failure.is_some() && outcome != FollowOutcome::CaughtUp)
        {
            let mut msg = match &failure {
                Some(why) => format!("{KEY} 没有把主干并进这个目录：{why}"),
                None => format!("{KEY} 说做完了，但目录里的文件和目标树不一致，这次不算并上"),
            };
            if let Some(kept) = self.state.following.as_mut() {
                kept.failed = failure.is_some();
                msg.push_str(KEPT);
            }
            self.state.catch_up_error.set(msg, error_main.to_string());
            self.save()?;
        }
        Ok(outcome)
    }

    /// Save the record, then run the program; returns why it failed, if it did.
    fn call(
        &mut self,
        center: &Center,
        line: &str,
        mut run: Following,
        paths: &[String],
    ) -> Result<Option<String>> {
        run.failed = false;
        let input = json!({
            "dir": self.root.to_string_lossy(),
            "git_dir": self.gitdir.to_string_lossy(),
            "head": run.head,
            "old_main": run.base,
            "new_main": run.main,
            "tree": run.to,
            "paths": paths,
        });
        let main_checkout = run.branch.as_ref() == Some(&branch_ref(center));
        self.state.following = Some(run);
        self.save()?;
        // An external program can wait on a subscriber. Hand over pending
        // events at the actual call site, including the main checkout during
        // initial branch alignment, before the walk has even started.
        let _waiting = crate::queue::FollowWait::enter(center, main_checkout);
        let names = plugin::on_event_names(center).unwrap_or_default();
        plugin::kick(center, &names, None, true, false);
        let limit = center.git.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
        exec::sweep_dead(&center.dir, "follow");
        let mut cmd = platform::shell_command(line);
        cmd.current_dir(&self.root);
        Called::Follow.prepare(&mut cmd, &Places::of(center));
        let scratch = exec::unique_scratch(&center.dir, "follow")?;
        let ran = exec::run(cmd, &scratch, &format!("{input}\n"), limit, &|| Ok(false))?;
        failpoint("follow_ran");
        Ok(ran.failure(limit, 400))
    }

    /// Look at the files for the record: finish, drop or keep it. `ran_ok`
    /// is false when the program's last run failed, true when it said yes
    /// or was cut off before anyone heard.
    fn settle(&mut self, center: &Center, ran_ok: bool) -> Result<Settled> {
        let Some(run) = self.state.following.clone() else {
            return Ok(Settled::Ended(FollowOutcome::Deferred));
        };
        self.ensure_worktree()?;
        let moved = self.moved_since(center, &run)?;
        let dropped = if moved {
            FollowOutcome::Aborted
        } else {
            FollowOutcome::Blocked
        };
        if moved && self.absorbed(center, &run)? {
            return self.drop_record(dropped);
        }
        let found = self.examine(center, &run)?;
        match found.done {
            // Files right after a failed run do not prove its other work
            // (e.g. a CoW lower) was done: never finish on them.
            Some(now) if ran_ok && !moved => return self.finish(center, run, &now),
            _ if found.untouched => return self.drop_record(dropped),
            _ => {}
        }
        Ok(Settled::Kept {
            again: !moved && !found.third && (found.unwritten || !ran_ok),
        })
    }

    fn drop_record(&mut self, outcome: FollowOutcome) -> Result<Settled> {
        self.state.following = None;
        self.save()?;
        Ok(Settled::Ended(outcome))
    }

    /// Branch or HEAD changed since the run started (on the main checkout,
    /// also the branch moved by someone other than aigit).
    fn moved_since(&self, center: &Center, run: &Following) -> Result<bool> {
        let (head, branch) = self.position()?;
        let on_main = branch.as_deref() == Some(branch_ref(center).as_str());
        let seen_ok =
            !on_main || center.cli.get(&seen_key(center))?.as_deref() == Some(head.as_str());
        Ok(head != run.head || run.branch.as_deref() != branch.as_deref() || !seen_ok)
    }

    /// The directory's base already contains the main the run brought in.
    fn absorbed(&mut self, center: &Center, run: &Following) -> Result<bool> {
        let Some(main) = center.git.ref_commit(MAIN)? else {
            return Ok(false);
        };
        match self.base_against(center, &main) {
            Ok(base) => center.git.is_ancestor(&run.main, &base),
            // Unrelated history (e.g. an orphan branch): nothing proves it.
            Err(e) if e.code == "unrelated" => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn examine(&mut self, center: &Center, run: &Following) -> Result<Found> {
        let given: BTreeSet<String> = center
            .git
            .changed_paths(&run.from, &run.to)?
            .into_iter()
            .collect();
        // Check both the requested writes and local content the target keeps
        // relative to main. A follow program could have replaced either.
        // Records without `paths` (older ones, or nothing to name) check the
        // whole tree on the step's path sets.
        let (now, checked) = if run.paths.is_empty() {
            let mut paths = given.clone();
            paths.extend(center.git.changed_paths(&run.main, &run.to)?);
            paths.extend(center.git.changed_paths(&run.base, &run.main)?);
            (self.snapshot(center)?, paths)
        } else {
            let scope = SnapshotScope::Named(&run.paths);
            let tree = self.snapshot_scope(center, scope)?.tree;
            (tree, run.paths.iter().cloned().collect())
        };
        let left = center.git.changed_paths(&now, &run.to)?;
        let done =
            left.is_empty() || (!checked.is_empty() && !left.iter().any(|p| checked.contains(p)));
        let off_from: BTreeSet<String> = center
            .git
            .changed_paths(&now, &run.from)?
            .into_iter()
            .filter(|p| given.contains(p))
            .collect();
        let off_to = || left.iter().filter(|p| given.contains(*p));
        Ok(Found {
            untouched: off_from.is_empty(),
            unwritten: off_to().any(|p| !off_from.contains(p)),
            third: off_to().any(|p| off_from.contains(p)),
            done: done.then_some(now),
        })
    }

    /// Complete and in place: hand the protection over to `merging` and move
    /// HEAD. If HEAD moved meanwhile, the record comes back.
    fn finish(&mut self, center: &Center, run: Following, now: &str) -> Result<Settled> {
        self.state.following = None;
        self.state.merging = Some(Merging {
            main: run.main.clone(),
            head: run.head.clone(),
            branch: run.branch.clone(),
            auto: true,
            follow_step: Some([run.base.clone(), run.from.clone(), run.to.clone()]),
            commit_base: run.commit_base.clone(),
        });
        self.save()?;
        let outcome = match self.taken_in(center, now, &run.main)? {
            FinalizeOutcome::Done => FollowOutcome::CaughtUp,
            FinalizeOutcome::Busy => FollowOutcome::Deferred,
            FinalizeOutcome::Moved => {
                self.state.following = Some(run);
                self.save()?;
                FollowOutcome::Aborted
            }
        };
        Ok(Settled::Ended(outcome))
    }
}
