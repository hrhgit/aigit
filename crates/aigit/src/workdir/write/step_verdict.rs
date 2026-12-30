//! What an interrupted `WriteStep` can prove, decided once for every caller
//! (`recover_files`, `mainhook::journal`, the read-only `status` diagnosis and
//! `sync --recover`).
//!
//! Before moving a ref the step persists the exact commit it is about to write
//! (`ref_to`); an update git reports as not written clears it again
//! (`WriteStep::move_ref`). Recovery reads that evidence on the recorded branch
//! (or the detached `HEAD` the step moved), never on ancestry alone:
//! - `Done`: the ref is at `ref_to`, or that commit lies on the ref's
//!   first-parent line (ordinary commits on top). Only the idempotent tail runs.
//! - `Received`: a local commit took the installed entries before the ref moved.
//!   Join that history to the recorded target without changing its tree.
//! - `NotStarted`: the record says the ref move never started and this step's
//!   target is not in the history now. Unchanged step writes are rolled back.
//! - `Resume`: the recorded ref has not moved and all installed entries
//!   still match. Complete the exact move without writing files again.
//! - `Undone`: the ref move had started, but HEAD is back on the recorded
//!   branch at `from` and the worktree and real index hold their pre-step state
//!   on every affected path. Nothing is left to undo; only the record goes.
//! - `Unknown`: anything else within the supported record format.
//!   The scene and the record stay; this directory's writes and publishes stop
//!   with one way out (`next_step`).
use super::super::WorkDir;
use super::apply::IndexCopy;
use super::index_undo::{IndexPathRecord, diff_tree_entries, path_to_utf8};
use super::recover_files::{Action, WriteStep};
use crate::center::Center;
use aigit_core::error::{Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The only journal layout that can be written or settled.
pub(super) const STEP_FORMAT: u32 = 2;

pub(in crate::workdir) enum Verdict {
    Done,
    Resume,
    Received { head: String },
    NotStarted,
    Undone,
    Unknown { why: String, at: Option<String> },
}

/// Where the worktree's HEAD is now: commit, and branch when attached.
pub(in crate::workdir) type Position = (String, Option<String>);

impl WriteStep {
    /// The ref this step moved: the recorded branch, or the detached `HEAD`.
    /// A HEAD attached to a branch since then is not that detached HEAD.
    pub(super) fn moved_ref(&self, center: &Center, pos: &Position) -> Result<Option<String>> {
        match self.branch.as_deref() {
            Some(branch) => center.git.ref_commit(branch),
            None if pos.1.is_none() => Ok(Some(pos.0.clone())),
            None => Ok(None),
        }
    }

    pub(super) fn verdict(&self, center: &Center, wd: &WorkDir, path: &Path) -> Result<Verdict> {
        let pos = wd.position()?;
        let settled = match &self.action {
            Action::Adopt { version } => {
                wd.state.last_version.as_deref() == Some(version.commit.as_str())
            }
            Action::Merge { conflicts } if !conflicts.is_empty() => wd
                .state
                .merging
                .as_ref()
                .is_some_and(|m| m.main == self.to && m.head == self.from),
            // Nothing to move: the reset index itself is the mark.
            Action::Abandon if self.from == self.to => match self.index.as_deref() {
                Some(entries) => {
                    self.moved_ref(center, &pos)?.as_deref() == Some(self.to.as_str())
                        && wd.index_entries_settled(entries)?
                }
                None => false,
            },
            _ => return self.ref_verdict(center, wd, &pos, path),
        };
        Ok(if settled {
            Verdict::Done
        } else {
            Verdict::NotStarted
        })
    }

    fn ref_verdict(
        &self,
        center: &Center,
        wd: &WorkDir,
        pos: &Position,
        path: &Path,
    ) -> Result<Verdict> {
        let at = self.moved_ref(center, pos)?;
        let Some(want) = self.ref_to.as_deref() else {
            if self.target_in_history(center, at.as_deref(), &pos.0)? {
                let why = "记录说还没动引用，可现在的历史里已经有这一步要并进来的提交";
                return Ok(unknown(why, at));
            }
            return self.before_ref_move(center, wd, pos, at);
        };
        if let Some(now) = at.as_deref()
            && center.git.is_first_parent_ancestor(want, now)?
        {
            return Ok(Verdict::Done);
        }
        if at.as_deref() == Some(self.from.as_str()) {
            if pos.0 == self.from && pos.1 == self.branch {
                if self.ref_unchanged(wd, path) && self.writes_installed(center, wd, want)? {
                    return Ok(Verdict::Resume);
                }
                if self.writes_undone(center, wd)? {
                    return Ok(Verdict::Undone);
                }
            }
            let why = "引用在原处，可这一步可能已经动过它，文件或暂存区也没回到写之前";
            return Ok(unknown(why, at));
        }
        // Recovery itself may have stopped at ref_recorded. Only resume the
        // exact, tree-preserving join prepared on this successor.
        if pos.1 == self.branch && at.as_ref() == Some(&pos.0) && pos.0 != self.from {
            let join = center.git.commit_info(want)?;
            if join.parents == [pos.0.as_str(), self.to.as_str()]
                && join.tree == center.git.tree_of(&pos.0)?
                && join
                    .trailers(aigit_core::trailers::CATCH_UP)
                    .contains(&self.to)
            {
                return Ok(Verdict::Received {
                    head: pos.0.clone(),
                });
            }
        }
        let why = "引用既不在记下的提交上，也不是从它按第一父往前接着提交的";
        Ok(unknown(why, at))
    }

    /// A normal Git commit can consume the staged checkout while the branch
    /// still points to the old base. A path-limited commit can skip it entirely.
    /// Check the first commit touching the write, so later edits stay local.
    fn before_ref_move(
        &self,
        center: &Center,
        wd: &WorkDir,
        pos: &Position,
        at: Option<String>,
    ) -> Result<Verdict> {
        let git = &center.git;
        if pos.0 == self.from || matches!(self.action, Action::Abandon) {
            return Ok(Verdict::NotStarted);
        }
        let records = self.index.as_deref().unwrap_or_default();
        let mut paths: BTreeSet<_> = diff_tree_entries(git, &self.files.from, &self.files.to)?
            .into_iter()
            .map(|e| e.path)
            .collect();
        paths.extend(records.iter().map(|r| r.path.as_bytes().to_vec()));
        if paths.is_empty() || !git.is_first_parent_ancestor(&self.from, &pos.0)? {
            return Ok(Verdict::NotStarted);
        }
        for commit in git.log_first_parent(Some(&self.from), &pos.0)? {
            let parent = commit.parent.as_deref().unwrap_or(&self.from);
            let changed: BTreeMap<_, _> = diff_tree_entries(git, parent, &commit.id)?
                .into_iter()
                .filter(|e| paths.contains(&e.path))
                .map(|e| (e.path, e.dst))
                .collect();
            if changed.is_empty() {
                continue;
            }
            if pos.1 == self.branch
                && at.as_ref() == Some(&pos.0)
                && matches!(self.action, Action::Merge { .. } | Action::Follow)
                && !records.is_empty()
                && !wd.index_install_pending()?
                && records
                    .iter()
                    .all(|r| changed.get(r.path.as_bytes()) == Some(&r.after))
                && self.received_all(center, wd, &commit.id, records)?
            {
                return Ok(Verdict::Received {
                    head: pos.0.clone(),
                });
            }
            return Ok(unknown(
                "后来的提交涉及这次写入，但无法确认它收下了整次同步",
                at,
            ));
        }
        Ok(Verdict::NotStarted)
    }

    /// The journal omits paths already staged at their destination. Those
    /// paths must be present in the commit too, including modes and deletions.
    fn received_all(
        &self,
        center: &Center,
        wd: &WorkDir,
        commit: &str,
        records: &[IndexPathRecord],
    ) -> Result<bool> {
        let git = &center.git;
        let base = match wd
            .state
            .merging
            .as_ref()
            .filter(|m| m.head == self.from && m.main == self.to)
            .and_then(|m| m.commit_base.clone())
        {
            Some(tree) => tree,
            None => match git.merge_base(&self.from, &self.to)? {
                Some(base) => base,
                None => return Ok(false),
            },
        };
        let recorded: BTreeSet<_> = records.iter().map(|r| r.path.as_bytes()).collect();
        let missing: BTreeSet<_> = diff_tree_entries(git, &base, &self.to)?
            .into_iter()
            .filter(|e| !recorded.contains(e.path.as_slice()))
            .map(|e| e.path)
            .collect();
        Ok(missing.is_empty()
            || !diff_tree_entries(git, &self.to, commit)?
                .iter()
                .any(|e| missing.contains(&e.path)))
    }

    /// `to` arrived in the history after the step began (someone merged it by hand).
    fn target_in_history(&self, center: &Center, at: Option<&str>, head: &str) -> Result<bool> {
        if self.from == self.to || center.git.is_ancestor(&self.to, &self.from)? {
            return Ok(false);
        }
        for now in at.into_iter().chain([head]) {
            if center.git.is_ancestor(&self.to, now)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // The intended worktree can include unstaged local changes. Compare it
    // with files.to, and compare the index separately with the exact entries
    // installed, including paths already staged at their destination.
    fn writes_installed(&self, center: &Center, wd: &WorkDir, want: &str) -> Result<bool> {
        if wd.index_install_pending()? {
            return Ok(false);
        }
        let git = &center.git;
        if wd.peek_tree_for_step(self)? != self.files.to {
            return Ok(false);
        }
        let mut expected = BTreeMap::new();
        for entry in diff_tree_entries(git, &self.from, want)? {
            let path = path_to_utf8(entry.path)?;
            expected.insert(
                path.clone(),
                IndexPathRecord {
                    path,
                    before: entry.dst,
                    after: None,
                },
            );
        }
        for entry in self.index.iter().flatten() {
            expected.insert(
                entry.path.clone(),
                IndexPathRecord {
                    path: entry.path.clone(),
                    before: entry.after.clone(),
                    after: None,
                },
            );
        }
        let records: Vec<_> = expected.into_values().collect();
        Ok(IndexCopy::new(wd)?
            .unexpected_entries(wd, &records)?
            .is_empty())
    }

    /// Independent evidence for a ref back at `from`: HEAD is on the recorded
    /// branch (or detached) at `from`, every affected worktree path equals
    /// `files.from`, and every affected real-index entry holds its pre-step
    /// value (recorded `before`, otherwise HEAD's entry).
    fn writes_undone(&self, center: &Center, wd: &WorkDir) -> Result<bool> {
        // Use the same raw, no-renames diff as the index writer. Both ends
        // of a rename matter and lossy filenames cannot prove equality.
        let git = &center.git;
        let affected = diff_tree_entries(git, &self.files.from, &self.files.to)?;
        if !affected.is_empty() {
            let now = wd.peek_tree_for_step(self)?;
            let moved: BTreeSet<_> = diff_tree_entries(git, &self.files.from, &now)?
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            if affected.iter().any(|e| moved.contains(&e.path)) {
                return Ok(false);
            }
        }
        let mut expected: BTreeMap<_, _> = self
            .index
            .iter()
            .flatten()
            .map(|r| (r.path.clone(), r.clone()))
            .collect();
        let head = git.tree_of(&self.from)?;
        let mut head_changes: BTreeMap<_, _> = diff_tree_entries(git, &self.files.from, &head)?
            .into_iter()
            .map(|e| (e.path, e.dst))
            .collect();
        for entry in affected {
            let before = head_changes.remove(&entry.path).unwrap_or(entry.src);
            let path = path_to_utf8(entry.path)?;
            expected.entry(path.clone()).or_insert(IndexPathRecord {
                path,
                before,
                after: None,
            });
        }
        let records: Vec<_> = expected.into_values().collect();
        Ok(records.is_empty()
            || IndexCopy::new(wd)?
                .unexpected_entries(wd, &records)?
                .is_empty())
    }

    /// The one way out of `Unknown`: put a missing ref back at the exact commit
    /// and let `aigit sync` finish, or preview `aigit sync --recover`.
    fn next_step(&self, at: Option<&str>) -> (&'static str, String) {
        let want = self.ref_to.as_deref().unwrap_or(&self.to);
        match (at, self.branch.as_deref()) {
            (None, Some(branch)) => {
                let name = branch.strip_prefix("refs/heads/").unwrap_or(branch);
                let text = format!(
                    "分支 {name} 不见了：先用 git branch {name} {want} 把它放回那次确切提交，再运行 aigit sync"
                );
                ("restore_branch", text)
            }
            (None, None) => {
                let text = format!(
                    "这一步动的是分离的 HEAD，现在 HEAD 挂到了分支上：先用 git switch --detach {want} 回到那次确切提交，再运行 aigit sync"
                );
                ("restore_branch", text)
            }
            _ => {
                let text = "运行 aigit sync --recover 预演，核对列出的文件和提交后按它给的确认码执行（只保全并归档这一步，不动文件、暂存区和分支）".to_string();
                ("recover", text)
            }
        }
    }

    /// Read-only description of `Unknown` for `status` and the refusal.
    pub(super) fn diagnosis(&self, center: &Center, why: &str, at: Option<&str>) -> Value {
        let mut paths: BTreeSet<_> = center
            .git
            .changed_paths(&self.files.from, &self.files.to)
            .unwrap_or_default()
            .into_iter()
            .collect();
        paths.extend(self.index.iter().flatten().map(|entry| entry.path.clone()));
        let (next, hint) = self.next_step(at);
        json!({
            "verdict": "unsettled",
            "why": why,
            "branch": self.branch,
            "expected": self.ref_to.as_deref().unwrap_or(&self.to),
            "actual": at,
            "paths": paths.iter().take(20).collect::<Vec<_>>(),
            "paths_count": paths.len(),
            "next": next,
            "hint": hint,
        })
    }

    /// The refusal for `Verdict::Unknown`.
    pub(super) fn unsettled(
        &self,
        center: &Center,
        path: &Path,
        why: &str,
        at: Option<&str>,
    ) -> Error {
        let d = self.diagnosis(center, why, at);
        let short = |c: &str| c[..c.len().min(12)].to_string();
        let shown: Vec<&str> = d["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let more = d["paths_count"].as_u64().unwrap_or(0) as usize - shown.len();
        let more = if more > 0 {
            format!("，还有 {more} 个")
        } else {
            String::new()
        };
        let text = format!(
            "{} 上一步写盘（记录 {}）要把引用写到 {}，现在在 {}：{why}，判断不了这一步做完没有，aigit 没有回退任何东西。涉及的文件：{}{more}。{}",
            self.branch.as_deref().unwrap_or("分离的 HEAD"),
            path.display(),
            short(d["expected"].as_str().unwrap_or_default()),
            at.map_or_else(|| "（不存在）".to_string(), short),
            shown.join("、"),
            d["hint"].as_str().unwrap_or_default(),
        );
        Error::new("unsettled", text).with(d)
    }
}

fn unknown(why: &str, at: Option<String>) -> Verdict {
    Verdict::Unknown {
        why: why.into(),
        at,
    }
}
