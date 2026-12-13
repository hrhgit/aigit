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
//! - `NotStarted`: the record says the ref move never started and this step's
//!   target is not in the history now. Unchanged step writes are rolled back.
//! - `Undone`: the ref move had started, but HEAD is back on the recorded
//!   branch at `from` and the worktree and real index hold their pre-step state
//!   on every affected path. Nothing is left to undo; only the record goes.
//! - `Unknown`: anything else, including records of an unknown newer format.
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

/// `WriteStep::format` written by this version; older records carry `0`.
pub(super) const STEP_FORMAT: u32 = 2;

pub(in crate::workdir) enum Verdict {
    Done,
    NotStarted,
    Undone,
    Unknown { why: String, at: Option<String> },
}

/// Where the worktree's HEAD is now: commit, and branch when attached.
pub(in crate::workdir) type Position = (String, Option<String>);

impl WriteStep {
    /// The ref this step moved: the recorded branch, or the detached `HEAD`.
    /// A HEAD attached to a branch since then is not that detached HEAD.
    pub(in crate::workdir) fn moved_ref(
        &self,
        center: &Center,
        pos: &Position,
    ) -> Result<Option<String>> {
        match self.branch.as_deref() {
            Some(branch) => center.git.ref_commit(branch),
            None if pos.1.is_none() => Ok(Some(pos.0.clone())),
            None => Ok(None),
        }
    }

    pub(super) fn verdict(&self, center: &Center, wd: &mut WorkDir) -> Result<Verdict> {
        let pos = wd.position()?;
        if self.format > STEP_FORMAT {
            let why = "记录是更新版本的 aigit 写的，这个版本读不懂";
            let at = self.moved_ref(center, &pos)?;
            return Ok(unknown(why, at));
        }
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
            _ if self.format < STEP_FORMAT => {
                return super::super::compat::legacy_verdict(self, center, wd, &pos);
            }
            _ => return self.ref_verdict(center, wd, &pos),
        };
        Ok(if settled {
            Verdict::Done
        } else {
            Verdict::NotStarted
        })
    }

    fn ref_verdict(&self, center: &Center, wd: &mut WorkDir, pos: &Position) -> Result<Verdict> {
        let at = self.moved_ref(center, pos)?;
        let Some(want) = self.ref_to.as_deref() else {
            if self.target_in_history(center, at.as_deref(), &pos.0)? {
                let why = "记录说还没动引用，可现在的历史里已经有这一步要并进来的提交";
                return Ok(unknown(why, at));
            }
            return Ok(Verdict::NotStarted);
        };
        if let Some(now) = at.as_deref()
            && center.git.is_first_parent_ancestor(want, now)?
        {
            return Ok(Verdict::Done);
        }
        if at.as_deref() == Some(self.from.as_str()) {
            if self.writes_undone(center, wd, pos)? {
                return Ok(Verdict::Undone);
            }
            let why = "引用在原处，可这一步可能已经动过它，文件或暂存区也没回到写之前";
            return Ok(unknown(why, at));
        }
        let why = "引用既不在记下的提交上，也不是从它按第一父往前接着提交的";
        Ok(unknown(why, at))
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

    /// Independent evidence for a ref back at `from`: HEAD is on the recorded
    /// branch (or detached) at `from`, every affected worktree path equals
    /// `files.from`, and every affected real-index entry holds its pre-step
    /// value (recorded `before`, otherwise HEAD's entry).
    pub(in crate::workdir) fn writes_undone(
        &self,
        center: &Center,
        wd: &mut WorkDir,
        pos: &Position,
    ) -> Result<bool> {
        if pos.0 != self.from || pos.1 != self.branch {
            return Ok(false);
        }
        // Use the same raw, no-renames diff as the index writer. Both ends
        // of a rename matter and lossy filenames cannot prove equality.
        let git = &center.git;
        let affected = diff_tree_entries(git, &self.files.from, &self.files.to)?;
        if !affected.is_empty() {
            let now = wd.peek_tree(center)?;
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
        if self.format > STEP_FORMAT {
            return ("upgrade", "请用能读取该记录的新版 aigit 恢复。".into());
        }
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
        let paths = center
            .git
            .changed_paths(&self.files.from, &self.files.to)
            .unwrap_or_default();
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
