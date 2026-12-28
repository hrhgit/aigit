//! Read-only comparison with the tree used by publication.
use super::adopt::fetch_change_versions;
use super::snapshot::TempIndex;
use super::write::path_to_utf8;
use super::{Describe, WorkDir, git_busy};
use crate::center::Center;
use aigit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_FILES: usize = 100;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Record {
    Clean,
    Gap { count: usize, files: Vec<String> },
    Unknown { reason: String, message: String },
}

impl Record {
    pub(crate) fn unknown(reason: &str, message: impl Into<String>) -> Self {
        Self::Unknown {
            reason: reason.into(),
            message: message.into(),
        }
    }

    pub(crate) fn failed(error: Error) -> Self {
        let reason = match error.code {
            "path" | "submodule" => "unsupported_path",
            "not_a_workdir" | "worktree_missing" => "worktree_missing",
            "nested" => "command_busy",
            "odd_head" => "odd_head",
            "unfinished_write" | "merging" | "following" | "git_busy" | "unrelated"
            | "unresolved" | "unsupported_path" | "version_missing" | "version_changed" => {
                error.code
            }
            _ => "sample_failed",
        };
        Self::unknown(reason, error.message)
    }

    pub(crate) fn report(&self) -> Value {
        match self {
            Self::Clean => {
                json!({"state": "clean", "count": 0, "files": [], "truncated": false, "reason": null, "message": null})
            }
            Self::Gap { count, files } => {
                json!({"state": "gap", "count": count, "files": files, "truncated": *count > files.len(), "reason": null, "message": null})
            }
            Self::Unknown { reason, message } => {
                json!({"state": "unknown", "count": null, "files": [], "truncated": false, "reason": reason, "message": message})
            }
        }
    }
}

#[cfg(test)]
#[test]
fn non_utf8_paths_are_reported_as_unsupported() {
    let error = path_to_utf8(b"bad-\xff".to_vec()).unwrap_err();
    let record = Record::failed(error).report();
    assert_eq!(record["state"], "unknown");
    assert_eq!(record["reason"], "unsupported_path");
}

pub(crate) struct RecordCheck {
    pub(crate) record: Record,
    pub(crate) last_version: Option<String>,
    snapshot: Option<(TempIndex, String, String)>,
}

impl RecordCheck {
    pub(super) fn report(&self) -> Value {
        let mut value = self.record.report();
        value["last_version"] = json!(self.last_version);
        value
    }

    pub(crate) fn backfill(self, center: &Center, wd: &mut WorkDir) -> Result<bool> {
        let Some((index, base, head)) = self.snapshot else {
            return Ok(false);
        };
        wd.record_blocker(center)?;
        center.done();
        let mut current_version = wd.state.last_version.clone();
        if wd.head()? != head
            || wd.base_against(center, &center.main_info(true)?.main)? != base
            || wd
                .recorded_tree(center, &base, &head, &mut current_version)?
                .is_none()
            || current_version != self.last_version
        {
            return Err(Error::new(
                "version_changed",
                "核对后目录基线或已记版本变化",
            ));
        }
        let tree = index.write_tree(wd)?;
        Ok(wd
            .publish(center, &tree, &base, &Describe::backfill(), None, None)?
            .is_some())
    }
}

impl WorkDir {
    fn record_blocker(&self, center: &Center) -> Result<()> {
        self.ensure_worktree()?;
        if self.has_pending_write(center)? {
            return Err(Error::new("unfinished_write", "写盘记录还没完成"));
        }
        if !self.state.unresolved.is_empty() {
            return Err(Error::new("unresolved", "还有未解冲突"));
        }
        if self.state.merging.is_some() {
            return Err(Error::new("merging", "正在并入主干"));
        }
        if self.state.following.is_some() {
            return Err(Error::new("following", "正在跟随主干"));
        }
        if let Some(operation) = git_busy(&self.gitdir) {
            return Err(Error::new(
                "git_busy",
                format!("git 的 {operation} 还没做完"),
            ));
        }
        Ok(())
    }

    fn check_record_index(&self) -> Result<()> {
        let out = self
            .git
            .exec_bytes(&["ls-files", "-v", "--stage", "-z"], &[], None)?;
        if out.code != 0 {
            return Err(Error::new(
                "git",
                format!("读不了 git 暂存区：{}", out.stderr.trim()),
            ));
        }
        for entry in out.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
                return Err(Error::new("git", "读不懂 git 暂存区条目"));
            };
            if !entry[..tab].ends_with(b" 0") {
                return Err(Error::new("unresolved", "git 暂存区还有未解冲突"));
            }
            if entry.starts_with(b"H 160000 ")
                || entry
                    .first()
                    .is_some_and(|b| *b == b'S' || b.is_ascii_lowercase())
            {
                let path = String::from_utf8_lossy(&entry[tab + 1..]);
                return Err(Error::new(
                    "unsupported_path",
                    format!("无法核对 git 暂存区中的路径（{path}）"),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn check_record(&mut self, center: &Center, main: &str) -> RecordCheck {
        let mut check = RecordCheck {
            record: Record::Clean,
            last_version: self.state.last_version.clone(),
            snapshot: None,
        };
        check.record = self
            .sample_record(center, main, &mut check)
            .unwrap_or_else(Record::failed);
        check
    }

    fn sample_record(
        &mut self,
        center: &Center,
        main: &str,
        check: &mut RecordCheck,
    ) -> Result<Record> {
        self.record_blocker(center)?;
        let head = self.head()?;
        let base = self.base_against(center, main)?;
        let expected = match self.recorded_tree(center, &base, &head, &mut check.last_version)? {
            Some(tree) => tree,
            None => {
                return Ok(Record::unknown(
                    "version_missing",
                    "中心无法确认工作目录记录的版本",
                ));
            }
        };
        self.check_record_index()?;
        let (index, _) = self.sample_full_index(true)?;
        let changed = index.diff(self, &expected)?;
        self.record_blocker(center)?;
        if self.head()? != head {
            return Ok(Record::unknown("head_changed", "取样期间 HEAD 已变化"));
        }
        if changed.is_empty() {
            return Ok(Record::Clean);
        }
        let count = changed.len();
        let mut files = Vec::with_capacity(count.min(MAX_FILES));
        for entry in changed {
            let path = path_to_utf8(entry.path)?;
            if entry.unmerged {
                return Ok(Record::unknown(
                    "unresolved",
                    format!("暂存区还有未解冲突（{path}）"),
                ));
            }
            if entry
                .src
                .iter()
                .chain(entry.dst.iter())
                .any(|item| item.mode == "160000")
            {
                return Ok(Record::unknown(
                    "unsupported_path",
                    format!("子模块或内嵌仓库的指向有变化（{path}）"),
                ));
            }
            if files.len() < MAX_FILES {
                files.push(path);
            }
        }
        check.snapshot = Some((index, base, head));
        Ok(Record::Gap { count, files })
    }

    fn recorded_tree(
        &self,
        center: &Center,
        base: &str,
        head: &str,
        last: &mut Option<String>,
    ) -> Result<Option<String>> {
        let Some(change) = self.state.change.as_deref() else {
            return center.git.tree_of(base).map(Some);
        };
        let ours = center.machine_id()?;
        let Some(versions) = fetch_change_versions(center, change, false)? else {
            return Ok(None);
        };
        if versions.state != "open" {
            return Ok(None);
        }
        if let Some(recorded) = versions.versions.first()
            && last.as_ref() == Some(&recorded.commit)
        {
            return Ok(self.state.last_tree.clone());
        }
        let Some(versions) = fetch_change_versions(center, change, true)? else {
            return Ok(None);
        };
        if versions.state != "open"
            || last
                .as_ref()
                .is_some_and(|last| !versions.versions.iter().any(|v| &v.commit == last))
        {
            return Ok(None);
        }
        let Some(carried) = versions.carried_version(center, head, &ours, last.as_deref())? else {
            return Ok(None);
        };
        let tree = if last.as_ref() == Some(&carried.commit) {
            self.state.last_tree.clone()
        } else {
            Some(carried.tree.clone())
        };
        *last = Some(carried.commit.clone());
        Ok(tree)
    }
}
