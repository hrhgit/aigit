//! The user's real index (`<gitdir>/index`) in the write check: which staged
//! differences a step would overwrite, and how a user sync carries them onto
//! the new HEAD. One rule for the check before files are written (`sync`,
//! automatic following, `followCommand`) and for the index write itself
//! (`advance_index_and_ref`):
//! - a path the step changes whose index entry differs from both HEAD and what
//!   arrives holds staged-only content (an unresolved entry counts too);
//! - automatic following stops before writing anything;
//! - a user sync re-applies the staged differences onto what arrives when the
//!   merge is clean on those paths, and refuses otherwise.
use super::super::WorkDir;
use super::apply::{IndexCopy, IndexMove};
use super::checkout_index::IndexEdit;
use super::index_undo::{IndexPathRecord, diff_tree_entries, overlaps, path_to_utf8};
use super::recover_files::WriteStep;
use crate::center::Center;
use aigit_core::error::{Result, err};
use aigit_core::platform::failpoint;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Both indexes represent exactly HEAD. This excludes real-only forced
/// additions even in an ignored directory that the worktree scan skipped.
/// Keep the very same original for the final locked comparison.
pub(in crate::workdir) struct FollowSample {
    copy: IndexCopy,
    files: aigit_core::git::VerifiedWorktree,
}

impl FollowSample {
    pub(in crate::workdir) fn check(
        wd: &WorkDir,
        index: &Path,
        tree: &str,
    ) -> Result<Option<Self>> {
        let Some(files) = wd.git.unchanged_worktree(index, tree) else {
            return Ok(None);
        };
        let copy = IndexCopy::capture(wd, Some(tree))?;
        Ok((copy.plain_tree.as_deref() == Some(tree)).then_some(Self { copy, files }))
    }
}

pub(crate) enum StagedPlan {
    Ready,
    Blocked(Vec<String>),
}

/// One explanation for staged-only content in the way, with one way out.
pub(crate) fn staged_why(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(20).map(String::as_str).collect();
    let more = paths.len().saturating_sub(shown.len());
    let more = if more > 0 {
        format!("，还有 {more} 个")
    } else {
        String::new()
    };
    format!(
        "无法安全保留这些路径的暂存内容、索引标志或冲突阶段：{}{more}。先用 git status 核对并处理这些路径，再运行 aigit sync",
        shown.join("、")
    )
}

/// The original snapshot and the exact entries we intend to change on it.
pub(crate) struct IndexWrite {
    pub(super) records: Vec<IndexPathRecord>,
    already_staged: bool,
    copy: IndexCopy,
    from: String,
    to: String,
    mode: IndexMove,
    edit: IndexEdit,
}

impl IndexWrite {
    pub(super) fn try_checkout_files(
        &mut self,
        wd: &WorkDir,
        from: &str,
        to: &str,
    ) -> Result<bool> {
        if let IndexEdit::Replace(slot) = &mut self.edit
            && self.from == from
            && self.to == to
            && let Some(original) = &self.copy.original
            && original.get(4..8) == Some(2u32.to_be_bytes().as_slice())
            && let Some(sample) = slot.take()
            && let Some(edit) = IndexEdit::replace_files(wd, *sample, &self.records, from, to)?
        {
            self.edit = edit;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn remember_checkout(&mut self, wd: &WorkDir, from: &str, to: &str) {
        if matches!(self.edit, IndexEdit::Replace(_))
            && self.from == from
            && self.to == to
            && let Some(original) = &self.copy.original
            && let Some(checked) = IndexEdit::checkout(wd, to, original)
        {
            self.edit = checked;
        }
    }

    pub(super) fn apply(&self, wd: &WorkDir, journal: Option<&Path>) -> Result<()> {
        self.copy
            .edit(wd, &self.records, self.to.len(), journal, &self.edit)
    }

    /// Checkout files and install the prepared index under `index.lock`,
    /// recording the installed index entries on `pending` as well.
    pub(crate) fn checkout(
        self,
        center: &Center,
        wd: &WorkDir,
        journal: &Path,
        pending: &mut WriteStep,
        head_matches: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        // The main checkout starts with HEAD, not a snapshot. Reject a dirty
        // checkout before journaling, or even an identical untracked file
        // could be mistaken for one we wrote and removed on rollback.
        let env = self.copy.env()?;
        let check = wd.git.exec(
            &["read-tree", "-n", "-m", "-u", &self.from, &self.to],
            &env,
            None,
        )?;
        if check.code != 0 {
            return err("changed", check.stderr.trim());
        }
        if self.already_staged {
            // Paths already staged at their destination predate this step.
            let staged = wd.git.run_env(&["write-tree"], &env, None)?;
            pending.files.from = super::super::resolution::scoped_effective_base(
                center, &self.from, &self.to, &staged,
            )?;
        }
        pending.save(journal)?;
        failpoint("main_checkout_before_files");
        self.copy.checkout(
            wd,
            &self.from,
            &self.to,
            journal,
            &self.records,
            head_matches,
        )?;
        pending.index = Some(self.records);
        Ok(())
    }
}

struct Changes {
    // A rename is a deletion and an addition. A D/F swap also includes every
    // changed leaf. An extra staged ancestor or descendant can block it too.
    incoming: BTreeMap<Vec<u8>, IndexPathRecord>,
    already_there: BTreeSet<Vec<u8>>,
    risk: Vec<String>,
    can_carry: bool,
}

impl Changes {
    fn incoming(wd: &WorkDir, base: &str, to: &str) -> Result<Self> {
        let mut incoming = BTreeMap::new();
        for change in diff_tree_entries(&wd.git, base, to)? {
            let path = path_to_utf8(change.path)?;
            incoming.insert(
                path.as_bytes().to_vec(),
                IndexPathRecord {
                    path,
                    before: change.src,
                    after: change.dst,
                },
            );
        }
        Ok(Self {
            incoming,
            already_there: BTreeSet::new(),
            risk: Vec::new(),
            can_carry: true,
        })
    }

    fn inspect_staged(&mut self, wd: &WorkDir, copy: &IndexCopy, head: &str) -> Result<()> {
        for staged in copy.diff_index_against(&wd.git, head)? {
            if staged.unmerged {
                self.can_carry = false;
            } else if let Some(change) = self.incoming.get(&staged.path) {
                if staged.dst == change.after {
                    self.already_there.insert(staged.path);
                    continue;
                }
            } else if staged.dst.is_some() && overlaps(&self.incoming, &staged.path) {
                // A surviving parent or child cannot coexist with the new
                // file. write-tree can even hide it (git add -N).
                self.can_carry = false;
            } else {
                continue;
            }
            self.risk.push(path_to_utf8(staged.path)?);
        }
        Ok(())
    }

    fn records(self) -> Vec<IndexPathRecord> {
        self.incoming
            .into_iter()
            .filter_map(|(path, entry)| (!self.already_there.contains(&path)).then_some(entry))
            .collect()
    }
}

impl WorkDir {
    /// Preflight and finalization use one snapshot even if a file writer or
    /// external follow command runs between them. The final target may differ
    /// (local commits, conflict resolution), so compare against that tree too.
    pub(crate) fn staged_check(
        &self,
        center: &Center,
        head_tree: &str,
        base_tree: &str,
        theirs_tree: &str,
        carry: bool,
    ) -> Result<StagedPlan> {
        let mode = if carry {
            IndexMove::Sync
        } else {
            IndexMove::Follow
        };
        self.staged_check_on(center, head_tree, base_tree, theirs_tree, mode, None)
    }

    pub(in crate::workdir) fn staged_check_on(
        &self,
        center: &Center,
        head_tree: &str,
        base_tree: &str,
        theirs_tree: &str,
        mode: IndexMove,
        sample: Option<FollowSample>,
    ) -> Result<StagedPlan> {
        let (copy, files) = match sample {
            Some(sample) => (sample.copy, Some(sample.files)),
            None => (IndexCopy::capture(self, Some(head_tree))?, None),
        };
        let plan = self.plan_move(center, copy, head_tree, base_tree, theirs_tree, mode)?;
        match plan {
            Err(paths) => Ok(StagedPlan::Blocked(paths)),
            Ok(mut write) => {
                if let IndexEdit::Replace(slot) = &mut write.edit {
                    *slot = files.map(Box::new);
                }
                self.checked_index.replace(Some(write));
                Ok(StagedPlan::Ready)
            }
        }
    }

    pub(crate) fn staged_write_plan(
        &self,
        center: &Center,
        from: &str,
        to: &str,
        mode: IndexMove,
    ) -> Result<std::result::Result<IndexWrite, Vec<String>>> {
        let copy = match self.checked_index.take() {
            Some(write) if write.from == from && write.to == to && write.mode == mode => {
                return Ok(Ok(write));
            }
            Some(write) => write.copy,
            None => IndexCopy::capture(self, Some(from))?,
        };
        if mode == IndexMove::Abandon {
            return err("busy", "放弃改动前核对的 HEAD 或目标已变，请重试");
        }
        self.plan_move(center, copy, from, from, to, mode)
    }

    fn plan_move(
        &self,
        center: &Center,
        copy: IndexCopy,
        head: &str,
        base: &str,
        to: &str,
        mode: IndexMove,
    ) -> Result<std::result::Result<IndexWrite, Vec<String>>> {
        let mut changes = Changes::incoming(self, base, to)?;
        // The raw tree diff gives every before-entry. If our unprotected
        // index matches that tree, it also proves every touched entry safe.
        // Equal endpoints skip the tree read, so let Git verify HEAD then.
        let clean = head == base && base != to && copy.plain_tree.as_deref() == Some(head);
        if !clean {
            changes.inspect_staged(self, &copy, head)?;
        }
        let already_staged = !changes.already_there.is_empty();
        let records = if changes.risk.is_empty() {
            changes.records()
        } else if mode != IndexMove::Sync || !changes.can_carry {
            return Ok(Err(changes.risk));
        } else if let Some(records) = self.carry_staged(center, &copy, base, to, &changes)? {
            records
        } else {
            return Ok(Err(changes.risk));
        };
        if head == base && !clean {
            let unsafe_paths = copy.unexpected_entries(self, &records)?;
            if !unsafe_paths.is_empty() {
                return Ok(Err(unsafe_paths));
            }
        }
        Ok(Ok(IndexWrite {
            edit: if mode == IndexMove::Follow && copy.plain_tree.as_deref() == Some(base) {
                IndexEdit::Replace(None)
            } else {
                IndexEdit::Replay
            },
            records,
            already_staged,
            copy,
            from: base.into(),
            to: to.into(),
            mode,
        }))
    }

    fn carry_staged(
        &self,
        center: &Center,
        copy: &IndexCopy,
        base: &str,
        to: &str,
        changes: &Changes,
    ) -> Result<Option<Vec<IndexPathRecord>>> {
        let out = self.git.exec(&["write-tree"], &copy.env()?, None)?;
        let now = out.stdout.trim();
        if out.code != 0 || now.is_empty() {
            return Ok(None);
        }
        let merged = center.merge_trees(base, now, to)?;
        if !merged.clean() || merged.tree.is_empty() {
            return Ok(None);
        }
        let mut records = Vec::new();
        for entry in diff_tree_entries(&self.git, now, &merged.tree)? {
            // A rename or a D/F resolution must not silently move unrelated
            // staged content to an unplanned path.
            if !changes.incoming.contains_key(&entry.path) {
                return Ok(None);
            }
            records.push(IndexPathRecord {
                path: path_to_utf8(entry.path)?,
                before: entry.src,
                after: entry.dst,
            });
        }
        Ok(Some(records))
    }

    /// Explicit abandon may reset staged entries, but its undo record cannot
    /// represent multiple conflict stages. Refuse before writing files.
    pub(in crate::workdir) fn check_abandon_index(&self, to: &str) -> Result<()> {
        let copy = IndexCopy::new(self)?;
        let mut records = Vec::new();
        for entry in copy.diff_index_against(&self.git, to)? {
            let path = path_to_utf8(entry.path)?;
            if entry.unmerged {
                return err("blocked", format!("暂存区里 {path} 还有未解冲突，请先处理"));
            }
            records.push(IndexPathRecord {
                path,
                before: entry.dst,
                after: entry.src,
            });
        }
        let unsafe_paths = copy.unexpected_entries(self, &records)?;
        if !unsafe_paths.is_empty() {
            return err("blocked", staged_why(&unsafe_paths));
        }
        self.checked_index.replace(Some(IndexWrite {
            edit: IndexEdit::Replay,
            copy,
            records,
            already_staged: false,
            from: self.git.tree_of(&self.head()?)?,
            to: to.into(),
            mode: IndexMove::Abandon,
        }));
        Ok(())
    }
}
