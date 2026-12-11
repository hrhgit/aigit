//! Durable intent for one checkout update. Every command that changes a
//! worktree's files writes one `WriteStep` first and removes it when done.
//!
//! Recovery is following again: the files on disk are treated as edits the
//! directory made on top of `files.from`, and are brought to `files.to` the way
//! following main treats uncommitted edits. A path equal to `to` is written; a
//! path equal to `from` becomes `to`; anything else is a three-way merge (base
//! `from`, ours the disk, theirs `to`), with conflict markers when it does not
//! merge. A step whose HEAD already reached `to` only loses its record.
use super::{
    WorkDir,
    apply::IndexReset,
    done::reached_main,
    finalize::FinalizeOutcome,
    state::{Merging, TreeMove},
};
use crate::{
    center::Center,
    mainhook::journal,
    mirror::branch::{branch_lock, branch_ref},
    mirror::{Advance, AdvanceOutcome, Who, advance},
};
use aigit_core::{
    Merge,
    error::{Error, Result, err},
    platform::failpoint,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

pub(crate) const MAIN_JOURNAL: &str = "mainhook.json";
pub(super) const WORK_JOURNAL: &str = "aigit-apply.json";

#[derive(Serialize, Deserialize)]
pub(crate) struct WriteStep {
    pub branch: Option<String>,
    pub from: String,
    pub to: String,
    pub files: TreeMove,
    pub action: Action,
}

/// A version this directory takes as its own once the files are written.
#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Taken {
    pub commit: String,
    pub tree: String,
    pub base: String,
    #[serde(default)]
    pub head: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    /// Main checkout fast-forward (`read-tree -m -u`), then the branch moves.
    Follow,
    /// Main checkout rebase of plain commits (`post-commit`), then the branch moves.
    Replay,
    /// Worktree merge of main; HEAD moves in `finalize`.
    Merge {
        follow_base: Option<String>,
        conflicts: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit_base: Option<String>,
    },
    /// `aigit abandon`: files, index and HEAD go to main.
    Abandon,
    /// `adopt`: another writer's version of this change goes into the files.
    Adopt {
        version: Taken,
        conflicts: Vec<String>,
        merging: Option<String>,
    },
}

impl Action {
    fn conflicts(&self) -> &[String] {
        match self {
            Action::Merge { conflicts, .. } | Action::Adopt { conflicts, .. } => conflicts,
            _ => &[],
        }
    }
}

impl WriteStep {
    pub(crate) fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)?;
        if let Some(dir) = path.parent()
            && let Ok(dir) = fs::File::open(dir)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
    pub(crate) fn clear(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }

    /// HEAD reached `to` (or went past it while `from` did not contain it):
    /// the step finished before the record was removed.
    fn done(&self, center: &Center, wd: &WorkDir, head: &str) -> Result<bool> {
        if let Action::Adopt { version, .. } = &self.action {
            return Ok(wd.state.last_version.as_deref() == Some(version.commit.as_str()));
        }
        if matches!(self.action, Action::Abandon) && self.from == self.to {
            return Ok(false);
        }
        Ok(head == self.to
            || (center.git.is_ancestor(&self.to, head)?
                && !center.git.is_ancestor(&self.to, &self.from)?))
    }

    /// Whether the step can still be followed from where HEAD is now. Plain
    /// merges and adopting keep commits made on top of `from` meanwhile.
    fn startable(&self, center: &Center, head: &str) -> Result<bool> {
        if head == self.from {
            return Ok(true);
        }
        let keeps = matches!(
            self.action,
            Action::Adopt { .. }
                | Action::Merge {
                    follow_base: None,
                    ..
                }
        );
        Ok(keeps && center.git.is_ancestor(&self.from, head)?)
    }

    /// Finish an interrupted step (see the module comment).
    pub(crate) fn finish(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        let outer = wd.in_step.replace(true);
        let result = self.finish_inner(center, wd, path);
        wd.in_step.set(outer);
        result
    }

    fn finish_inner(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        let (head, branch) = wd.position()?;
        if branch == self.branch && self.done(center, wd, &head)? {
            Self::clear(path)?;
            return self.tail(center, wd);
        }
        if branch != self.branch || !self.startable(center, &head)? {
            eprintln!("aigit: 改文件中断后分支或 HEAD 已移动，已放弃上次没做完的那一步");
            return Self::clear(path);
        }
        let now = wd.snapshot(center)?;
        let merged = if now == self.files.to || now == self.files.from {
            Merge {
                tree: self.files.to.clone(),
                conflicts: Vec::new(),
            }
        } else {
            center.merge_trees(&self.files.from, &now, &self.files.to)?
        };
        wd.apply(&now, &merged.tree)?;
        let conflicts: Vec<String> = self
            .action
            .conflicts()
            .iter()
            .chain(&merged.conflicts)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.complete(center, wd, path, &merged.tree, conflicts)
    }

    /// The files hold the target now; do what the step does after writing.
    fn complete(
        &self,
        center: &Center,
        wd: &mut WorkDir,
        path: &Path,
        tree: &str,
        conflicts: Vec<String>,
    ) -> Result<()> {
        match &self.action {
            Action::Merge {
                follow_base,
                commit_base,
                ..
            } => {
                wd.begin_merge(
                    self,
                    follow_base.as_deref(),
                    commit_base.clone(),
                    &conflicts,
                )?;
                if conflicts.is_empty() {
                    match wd.finalize(center, tree, Who::User)? {
                        FinalizeOutcome::Done => {
                            reached_main(center, wd, Some(tree), &self.to, true)?;
                        }
                        FinalizeOutcome::Moved => {}
                        FinalizeOutcome::Busy => return err("busy", "目录的索引或引用正忙"),
                    }
                }
            }
            Action::Follow | Action::Replay => {
                if !conflicts.is_empty() {
                    let (from_tree, to_tree) = (
                        center.git.tree_of(&self.from)?,
                        center.git.tree_of(&self.to)?,
                    );
                    if from_tree != to_tree {
                        if wd.merge_index(&to_tree, &from_tree)? == IndexReset::LockBusy {
                            return err("busy", "index.lock 被占用");
                        }
                        wd.git.run(&["update-index", "-q", "--refresh"])?;
                    }
                    wd.begin_merge(self, None, None, &conflicts)?;
                    return Self::clear(path);
                }
                if self.move_branch(center, wd)? {
                    Self::clear(path)?;
                    return self.tail(center, wd);
                }
            }
            Action::Abandon => {
                let head = wd.head()?;
                wd.reset_head_and_index(center, self.branch.as_deref(), &head, &self.to)?;
                wd.end_abandon(conflicts)?;
            }
            Action::Adopt {
                version, merging, ..
            } => {
                if let Some(main) = merging {
                    wd.merging_in(main.clone(), false)?;
                }
                wd.state.unresolved = conflicts;
                wd.note_taken(version)?;
            }
        }
        Self::clear(path)
    }

    /// Main checkout: move the real index and the branch from `from` to `to`.
    /// Returns `false` when someone else moved the branch meanwhile.
    fn move_branch(&self, center: &Center, wd: &mut WorkDir) -> Result<bool> {
        let (from_tree, to_tree) = (
            center.git.tree_of(&self.from)?,
            center.git.tree_of(&self.to)?,
        );
        if wd.merge_index(&from_tree, &to_tree)? == IndexReset::LockBusy {
            return err("busy", "index.lock 被占用");
        }
        // read-tree -i has no worktree stat data for the new entries.
        // Refresh clean entries so the next two-tree checkout accepts them.
        if from_tree != to_tree {
            wd.git.run(&["update-index", "-q", "--refresh"])?;
        }
        let follow = matches!(self.action, Action::Follow);
        let branch = self
            .branch
            .as_deref()
            .ok_or_else(|| Error::new("git", "恢复记录缺少分支"))?;
        let outcome = advance(
            center,
            Advance {
                branch,
                from: &self.from,
                to: &self.to,
                checkout: None,
                who: Who::User,
                message: if follow {
                    "aigit: follow main"
                } else {
                    "aigit: main-hook"
                },
                sync_seen: follow,
                lock_held: true,
            },
        )?;
        match outcome {
            AdvanceOutcome::Busy { detail } | AdvanceOutcome::Blocked { why: detail, .. } => {
                err("busy", format!("恢复主干分支失败：{detail}"))
            }
            AdvanceOutcome::Moved { .. } => Ok(false),
            AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere => Ok(true),
        }
    }

    /// What follows the write once HEAD is at `to`. Never touches files or index.
    fn tail(&self, center: &Center, wd: &mut WorkDir) -> Result<()> {
        match &self.action {
            Action::Follow => self.finish_checkout(center, wd),
            Action::Replay | Action::Adopt { .. } => Ok(()),
            Action::Abandon => wd.end_abandon(Vec::new()),
            Action::Merge { .. } => {
                if let Some(m) = wd.state.merging.clone()
                    && m.main == self.to
                {
                    wd.finish_follow(center, &m)?;
                }
                reached_main(center, wd, None, &self.to, true)?;
                Ok(())
            }
        }
    }

    /// After the main checkout followed main: remember the step and close the
    /// change when the files are main. Uses the change bound from the center
    /// even when `aigit-work.json` is missing.
    pub(crate) fn finish_checkout(&self, center: &Center, wd: &mut WorkDir) -> Result<()> {
        if matches!(self.action, Action::Follow) && (wd.is_enlisted() || wd.state.change.is_some())
        {
            let outer = wd.in_step.replace(true);
            let result = super::after_main_checkout_ff(center, wd, &self.from, &self.to);
            wd.in_step.set(outer);
            result?;
        }
        Self::clear(&center.dir.join(MAIN_JOURNAL))
    }
}

impl WorkDir {
    pub(super) fn begin_merge(
        &mut self,
        step: &WriteStep,
        base: Option<&str>,
        commit_base: Option<String>,
        conflicts: &[String],
    ) -> Result<()> {
        self.state.merging = Some(Merging {
            main: step.to.clone(),
            head: step.from.clone(),
            branch: step.branch.clone(),
            auto: base.is_some() && conflicts.is_empty(),
            follow_step: base
                .map(|base| [base.into(), step.files.from.clone(), step.files.to.clone()]),
            commit_base,
        });
        self.state.unresolved = conflicts.to_vec();
        self.save()
    }

    /// Record `step`, write the files from `files.from` to `files.to`, and keep
    /// the record until the caller removes it. A blocked write (`changed`)
    /// removes the record again: nothing was written.
    pub(super) fn write_step(&mut self, step: &WriteStep, failpoint_name: &str) -> Result<()> {
        let path = self.pending_write();
        step.save(&path)?;
        failpoint(failpoint_name);
        if let Err(e) = self.apply(&step.files.from, &step.files.to) {
            if e.code == "changed" {
                WriteStep::clear(&path)?;
            }
            return Err(e);
        }
        Ok(())
    }

    pub(super) fn apply_merge(
        &mut self,
        main: String,
        follow_base: Option<&str>,
        commit_base: Option<String>,
        from: &str,
        to: &str,
        conflicts: Vec<String>,
    ) -> Result<()> {
        let step = WriteStep {
            branch: self.branch()?,
            from: self.head()?,
            to: main,
            files: TreeMove {
                from: from.into(),
                to: to.into(),
            },
            action: Action::Merge {
                follow_base: follow_base.map(str::to_owned),
                conflicts: conflicts.clone(),
                commit_base: commit_base.clone(),
            },
        };
        self.write_step(&step, "merge_before_files")?;
        self.begin_merge(&step, follow_base, commit_base, &conflicts)?;
        // A conflicting merge now belongs to the author. A clean merge retains
        // its intent until finalize has advanced the index and HEAD.
        if !conflicts.is_empty() {
            self.clear_write_step()?;
        }
        Ok(())
    }
    pub(super) fn clear_write_step(&self) -> Result<()> {
        WriteStep::clear(&self.pending_write())
    }
    pub(super) fn recover_files(&mut self, center: &Center) -> Result<()> {
        let path = self.pending_write();
        let step = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                match super::compat::import_applying(self)? {
                    Some(step) => step,
                    None => return Ok(()),
                }
            }
            Err(e) => return Err(e.into()),
        };
        step.finish(center, self, &path)
    }
    pub(crate) fn pending_write(&self) -> PathBuf {
        self.gitdir.join(WORK_JOURNAL)
    }

    /// A snapshot must not see half-written files. Finish an interrupted write
    /// first; when that is still blocked, refuse and say where it is stuck.
    pub(super) fn check_no_pending_write(&mut self, center: &Center) -> Result<()> {
        if self.in_step.get() {
            return Ok(());
        }
        let own = self.pending_write();
        let main = center.dir.join(MAIN_JOURNAL);
        let main_here =
            main.exists() && self.branch()?.as_deref() == Some(branch_ref(center).as_str());
        if !own.exists() && !main_here {
            return Ok(());
        }
        let mut result = Ok(());
        if own.exists() {
            result = self.recover_files(center);
        }
        if result.is_ok() && main_here && main.exists() {
            result = match branch_lock(center, false)? {
                Some(_turn) => journal::recover(center, Some(self)),
                None => err("busy", "branch.lock 被别的命令占用"),
            };
        }
        let left = if own.exists() {
            Some(own)
        } else if main_here && main.exists() {
            Some(main)
        } else {
            None
        };
        if result.is_ok() && left.is_none() {
            return Ok(());
        }
        let left = left.unwrap_or_else(|| self.pending_write());
        let why = match result {
            Err(e) => match e.data["detail"].as_str().filter(|s| !s.is_empty()) {
                Some(detail) => format!("{}（{detail}）", e.message),
                None => e.message,
            },
            Ok(()) => String::new(),
        };
        let e = Error::new(
            "unfinished_write",
            format!(
                "上一次改这个目录的文件没做完（记录在 {}），现在还接不上：{why}。处理好再运行",
                left.display()
            ),
        );
        Err(e.with(serde_json::json!({"journal": left.to_string_lossy()})))
    }
}
