//! Durable intent for one checkout update (`aigit-apply.json` / `mainhook.json`).
//!
//! Recovery follows what the record can prove (`step_verdict`): a finished
//! step only runs its idempotent `tail()`. A commit that took the installed
//! entries joins the exact target. Otherwise a step that provably never moved
//! its ref rolls back only what it wrote and nobody modified since (worktree
//! files `files.to -> files.from` at file level, plus recorded real index
//! entries); anything else keeps the scene and the record. The record is
//! removed only after the tail or the rollback succeeded.
use super::super::{
    WorkDir,
    done::reached_main,
    state::{Merging, TreeMove},
    sync::close_change,
    worktree,
};
use super::{
    index_undo::IndexPathRecord,
    step_verdict::{STEP_FORMAT, Verdict},
};
use crate::{center::Center, mainhook::journal, mirror::branch::branch_lock};
use aigit_core::{
    Git, RefUpdate,
    error::{Error, Result, err},
    platform::failpoint,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

pub(crate) const MAIN_JOURNAL: &str = "mainhook.json";
pub(crate) const WORK_JOURNAL: &str = "aigit-apply.json";

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct WriteStep {
    /// Worktree gitdir relative to `center.git.common` (`"."` or `"worktrees/<name>"`).
    pub(super) git_dir: String,
    pub(super) branch: Option<String>,
    pub(super) from: String,
    pub(super) to: String,
    pub(super) files: TreeMove,
    /// The last attempt to restore files, restricted to paths still ours.
    /// Keep the original diff for deciding whether a commit took the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) rollback: Option<TreeMove>,
    pub(super) action: Action,
    /// Real-index entries recorded right before modifying `<gitdir>/index`.
    /// `None` means this step has not touched the real index yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) index: Option<Vec<IndexPathRecord>>,
    /// Record layout (`step_verdict::STEP_FORMAT`).
    pub(super) format: u32,
    /// The exact commit the ref is being moved to, persisted right before
    /// `update-ref` and cleared when git reports it did not write.
    /// `None` in a current-format record: the ref move has not started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ref_to: Option<String>,
}

/// A version this directory takes as its own once the files are written.
#[derive(Serialize, Deserialize, Clone)]
pub(in crate::workdir) struct Taken {
    pub(in crate::workdir) commit: String,
    pub(in crate::workdir) tree: String,
    pub(in crate::workdir) base: String,
    #[serde(default)]
    pub(in crate::workdir) head: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::workdir) enum Action {
    Follow,
    Replay,
    Merge {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<String>,
    },
    Abandon,
    Adopt {
        version: Taken,
    },
}

impl WriteStep {
    /// Every entry point, including journal edits and explicit recovery, must
    /// reject a different layout before drawing any conclusions from its data.
    pub(crate) fn parse(path: &Path, bytes: &[u8]) -> Result<Self> {
        let refuse = |why: String| {
            Error::new(
                "unfinished_write",
                format!(
                    "无法识别写盘记录 {}（{why}），已保留现场，不自动恢复",
                    path.display()
                ),
            )
        };
        let step: Self = serde_json::from_slice(bytes).map_err(|e| refuse(e.to_string()))?;
        if step.format != STEP_FORMAT {
            return Err(refuse(format!(
                "不支持格式 {}，当前格式为 {STEP_FORMAT}",
                step.format
            )));
        }
        if step.git_dir != "." {
            let mut parts = Path::new(&step.git_dir).components();
            if !matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(Component::Normal(parent)), Some(Component::Normal(_)), None) if parent == "worktrees"
            ) {
                return Err(refuse("工作目录标识无效".into()));
            }
        }
        Ok(step)
    }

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
        Self::forget_witness(path)?;
        match fs::remove_file(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }

    /// Remove `path` first so a crash before removing `aigit-index.install`
    /// never drops the install-pending proof while the journal still exists;
    /// any orphan left by such a crash is cleared on the next write open.
    pub(crate) fn clear_for(center: &Center, wd: &WorkDir, path: &Path) -> Result<()> {
        Self::clear(path)?;
        wd.clear_settled_index_install(center)
    }

    /// Persist real-index rollback entries onto an existing journal before
    /// modifying `<gitdir>/index`.
    pub(super) fn record_index(path: &Path, entries: Vec<IndexPathRecord>) -> Result<()> {
        Self::edit(path, |s| s.index = Some(entries))
    }

    /// A fresh record of the current layout.
    pub(super) fn new(
        git_dir: String,
        branch: Option<String>,
        from: String,
        to: String,
        files: TreeMove,
        action: Action,
    ) -> Self {
        WriteStep {
            git_dir,
            branch,
            from,
            to,
            files,
            rollback: None,
            action,
            index: None,
            format: STEP_FORMAT,
            ref_to: None,
        }
    }

    fn edit(path: &Path, change: impl FnOnce(&mut WriteStep)) -> Result<()> {
        let bytes = fs::read(path)?;
        let mut step = WriteStep::parse(path, &bytes)?;
        change(&mut step);
        step.save(path)
    }

    /// Move `name` from `from` to `to` for the step recorded at `journal`:
    /// the exact target is persisted first, and cleared again when git says it
    /// did not write, so recovery can tell "not started" from "unknown". A
    /// race whose winner already carries `to` on its first-parent line keeps it.
    pub(crate) fn move_ref(
        git: &Git,
        journal: Option<&Path>,
        name: &str,
        to: &str,
        advance: impl FnOnce() -> Result<RefUpdate>,
    ) -> Result<RefUpdate> {
        if let Some(path) = journal {
            Self::forget_witness(path)?;
            let mut step = Self::parse(path, &fs::read(path)?)?;
            step.ref_to = Some(to.to_string());
            // Publish the proof first. A crash before the rename still sees
            // the old journal without ref_to and follows the normal rollback.
            step.remember_ref(git, path, name)?;
            step.save(path)?;
            failpoint("ref_recorded");
        }
        let res = advance()?;
        if let Some(path) = journal
            && !res.is_at_target()
            && !raced_past(git, &res, to)?
        {
            Self::forget_witness(path)?;
            Self::edit(path, |s| s.ref_to = None)?;
        }
        Ok(res)
    }

    /// Settle an interrupted step by `verdict`, removing the record only after success.
    pub(crate) fn finish(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        let outer = wd.in_step.replace(true);
        let result = self.finish_inner(center, wd, path);
        wd.in_step.set(outer);
        result
    }

    fn finish_inner(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        match self.verdict(center, wd, path)? {
            Verdict::Done => self.tail(center, wd)?,
            Verdict::Resume => {
                self.resume_ref(center, wd, path)?;
                failpoint("resume_ref");
                self.tail(center, wd)?;
            }
            Verdict::Received { head } => {
                wd.join_received(center, self, &head, path)?;
                self.tail(center, wd)?;
            }
            Verdict::NotStarted => self.rollback_inner(center, wd, path)?,
            Verdict::Undone => self.drop_stale_merging(wd)?,
            Verdict::Unknown { why, at } => {
                return Err(self.unsettled(center, path, &why, at.as_deref()));
            }
        }
        Self::clear_for(center, wd, path)
    }

    /// A concurrent commit can have taken the installed index. Use the same
    /// evidence as crash recovery, including the latest entries from disk.
    pub(crate) fn finish_at(center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let step = WriteStep::parse(path, &bytes)?;
        step.finish(center, wd, path)
    }

    /// A failed read-tree may have written an unknown subset. In-process
    /// checkout knows exactly how far it got, even if an unwritten file now
    /// contains the target bytes. Narrow the journal before settling it.
    pub(crate) fn apply_files(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        if let Err(e) = wd.apply(&self.files.from, &self.files.to) {
            if let Some(written) = e.data["written_tree"].as_str() {
                if written == self.files.from {
                    Self::clear(path)?;
                } else {
                    let mut step = self.clone();
                    step.files.to = written.to_owned();
                    step.save(path)?;
                    step.finish(center, wd, path)?;
                }
            } else if e.data["ignored"].is_array() {
                Self::clear(path)?;
            } else if e.code == "changed" {
                self.finish(center, wd, path)?;
            }
            return Err(e);
        }
        Ok(())
    }

    fn rollback_inner(&self, center: &Center, wd: &mut WorkDir, path: &Path) -> Result<()> {
        let mut files_written = false;
        if self.files.from != self.files.to {
            let now = wd.snapshot(center)?;
            let target = self.rollback_target(center, wd, &now)?;
            if target != now {
                let mut step = self.clone();
                step.rollback = Some(TreeMove {
                    from: now.clone(),
                    to: target.clone(),
                });
                step.save(path)?;
                failpoint("rollback_before_files");
                if let Err(e) = wd.apply(&now, &target) {
                    if e.code == "changed" && !e.data["ignored"].is_array() {
                        return Err(Error::new("busy", e.message).with(e.data));
                    }
                    return Err(e);
                }
                files_written = true;
            }
        }
        let index_updated = match self.index.as_deref() {
            Some(entries) => wd.rollback_index_entries(entries, self.from.len())?,
            None => false,
        };
        if files_written && !index_updated {
            wd.try_refresh_index_stat();
        }
        self.drop_stale_merging(wd)
    }

    /// A clean merge step that did not settle leaves no `merging` behind.
    pub(super) fn drop_stale_merging(&self, wd: &mut WorkDir) -> Result<()> {
        if matches!(self.action, Action::Merge { ref conflicts } if conflicts.is_empty())
            && wd
                .state
                .merging
                .as_ref()
                .is_some_and(|m| m.main == self.to && m.head == self.from)
        {
            wd.state.merging = None;
            wd.save()?;
        }
        Ok(())
    }

    /// Idempotent post-settlement tail. Never touches worktree files or real index.
    fn tail(&self, center: &Center, wd: &mut WorkDir) -> Result<()> {
        match &self.action {
            Action::Follow => self.finish_checkout_body(center, wd),
            Action::Replay | Action::Adopt { .. } => Ok(()),
            Action::Abandon => {
                close_abandoned_if_open(center, wd)?;
                wd.end_abandon(center, &self.files.to, Vec::new())
            }
            Action::Merge { conflicts } => {
                if !conflicts.is_empty() {
                    return Ok(());
                }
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

    fn finish_checkout_body(&self, center: &Center, wd: &mut WorkDir) -> Result<()> {
        if matches!(self.action, Action::Follow) && (wd.is_enlisted() || wd.state.change.is_some())
        {
            let outer = wd.in_step.replace(true);
            let result = super::super::after_main_checkout_ff(center, wd, &self.from, &self.to);
            wd.in_step.set(outer);
            result?;
        }
        Ok(())
    }

    /// After the main checkout followed main: remember the step, close the
    /// change when files match main, and only then clear `mainhook.json`.
    pub(crate) fn finish_checkout(&self, center: &Center, wd: &mut WorkDir) -> Result<()> {
        self.finish_checkout_body(center, wd)?;
        Self::clear_for(center, wd, &center.dir.join(MAIN_JOURNAL))
    }
}

/// A lost race whose winner already has `to` on its first-parent line: the
/// move this step wanted is there, so nothing it wrote may be undone.
pub(crate) fn raced_past(git: &Git, res: &RefUpdate, to: &str) -> Result<bool> {
    match res {
        RefUpdate::Raced { now: Some(now) } => git.is_first_parent_ancestor(to, now),
        _ => Ok(false),
    }
}

fn close_abandoned_if_open(center: &Center, wd: &WorkDir) -> Result<()> {
    if let Some(id) = wd.state.change.as_deref()
        && let Err(e) = close_change(center, id, "abandoned")
        && e.code != "not_found"
    {
        return Err(e);
    }
    Ok(())
}

impl WorkDir {
    fn begin_merge(
        &mut self,
        center: &Center,
        step: &WriteStep,
        base: Option<&str>,
        commit_base: Option<String>,
        merged_tree: &str,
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
        let theirs_tree = (!conflicts.is_empty())
            .then(|| center.git.tree_of(&step.to))
            .transpose()?;
        let sources = theirs_tree
            .as_deref()
            .map(|t| (step.files.from.as_str(), t));
        self.set_unresolved(center, merged_tree, sources, conflicts.to_vec())?;
        self.save()
    }

    /// Record `step`, write the files from `files.from` to `files.to`, and keep
    /// the record until the caller removes it after settlement.
    pub(in crate::workdir) fn write_step(
        &mut self,
        center: &Center,
        step: &WriteStep,
        failpoint_name: &str,
    ) -> Result<()> {
        let path = self.pending_write();
        // `abandon` can be the first writing command in a plain worktree.
        super::super::origin::ensure_dir_id(&self.gitdir)?;
        step.save(&path)?;
        failpoint(failpoint_name);
        step.apply_files(center, self, &path)?;
        if step.files.from != step.files.to {
            failpoint("merge_files");
            if matches!(step.action, Action::Adopt { .. }) {
                self.try_refresh_index_stat();
            }
        }
        Ok(())
    }

    pub(in crate::workdir) fn apply_merge(
        &mut self,
        center: &Center,
        main: String,
        follow_base: Option<&str>,
        commit_base: Option<String>,
        files: TreeMove,
        conflicts: Vec<String>,
    ) -> Result<()> {
        let step = WriteStep::new(
            self.git_dir_rel(center),
            self.branch()?,
            self.head()?,
            main,
            files,
            Action::Merge {
                conflicts: conflicts.clone(),
            },
        );
        self.write_step(center, &step, "merge_before_files")?;
        self.begin_merge(
            center,
            &step,
            follow_base,
            commit_base,
            &step.files.to,
            &conflicts,
        )?;
        if !conflicts.is_empty() {
            if step.files.from != step.files.to {
                self.try_refresh_index_stat();
            }
            self.clear_write_step()?;
        }
        Ok(())
    }

    pub(in crate::workdir) fn clear_write_step(&self) -> Result<()> {
        WriteStep::clear(&self.pending_write())?;
        self.clear_index_install()
    }

    /// Whether a write journal for this workdir (or an unreadable
    /// `mainhook.json` whose target workdir cannot be ruled out) is on disk.
    fn may_have_pending_journal(&self, center: &Center) -> Result<bool> {
        match fs::symlink_metadata(self.pending_write()) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        match self.main_journal_here(center) {
            Err(e) if e.code == "unfinished_write" => Ok(true),
            result => result,
        }
    }

    /// Clear any prepared `aigit-index.install` regular file once no pending
    /// write journal remains for this workdir.
    pub(super) fn clear_settled_index_install(&self, center: &Center) -> Result<()> {
        if !self.may_have_pending_journal(center)? {
            self.clear_index_install()?;
        }
        Ok(())
    }

    /// Whether `mainhook.json` exists and belongs to this work directory
    /// (by recorded `git_dir`, even if HEAD switched branches or detached).
    pub(super) fn main_journal_here(&self, center: &Center) -> Result<bool> {
        let path = center.dir.join(MAIN_JOURNAL);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let step = WriteStep::parse(&path, &bytes)?;
        Ok(worktree::same_gitdir(
            &self.gitdir,
            &worktree::resolve_gitdir(&center.git.common, step.git_dir()),
        ))
    }

    pub(in crate::workdir) fn has_pending_write(&self, center: &Center) -> Result<bool> {
        if self.pending_write().try_exists()? {
            return Ok(true);
        }
        self.main_journal_here(center)
    }

    pub(in crate::workdir) fn recover_files(&mut self, center: &Center) -> Result<()> {
        let path = self.pending_write();
        let step = match fs::read(&path) {
            Ok(bytes) => WriteStep::parse(&path, &bytes)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return self.clear_settled_index_install(center);
            }
            Err(e) => return Err(e.into()),
        };
        step.finish(center, self, &path)
    }

    pub(in crate::workdir) fn pending_write(&self) -> PathBuf {
        self.gitdir.join(WORK_JOURNAL)
    }

    /// A snapshot must not see half-written files. Finish or roll back an
    /// interrupted write first; when still blocked, refuse and say where it is stuck.
    pub(in crate::workdir) fn check_no_pending_write(&mut self, center: &Center) -> Result<()> {
        if self.in_step.get() {
            return Ok(());
        }
        let own = self.pending_write();
        let main = center.dir.join(MAIN_JOURNAL);
        let main_here = self.main_journal_here(center)?;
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
        let left = own
            .exists()
            .then_some(own)
            .or_else(|| (main_here && main.exists()).then_some(main));
        if result.is_ok() && left.is_none() {
            return Ok(());
        }
        let left = left.unwrap_or_else(|| self.pending_write());
        let mut data = serde_json::json!({});
        let why = result.err().map_or_else(String::new, |e| {
            if e.code == "unsettled" {
                data = e.data.clone();
                data["reason"] = "unsettled".into();
            }
            match e.data["detail"].as_str().filter(|s| !s.is_empty()) {
                Some(detail) => format!("{}（{detail}）", e.message),
                None => e.message,
            }
        });
        let e = Error::new(
            "unfinished_write",
            format!(
                "上一次改这个目录的文件没做完（记录在 {}），现在还接不上：{why}。处理好再运行",
                left.display()
            ),
        );
        data["journal"] = left.to_string_lossy().into();
        Err(self.explain_git_locks(e.with(data)))
    }
}
