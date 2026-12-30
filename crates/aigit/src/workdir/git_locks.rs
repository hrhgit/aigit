//! Diagnose Git's on-disk lock files. Their contents do not identify a holder.
use super::WorkDir;
use aigit_core::error::Error;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

pub(super) fn busy(detail: String) -> Error {
    let message = if detail.is_empty() {
        "Git 没能更新分支或暂存区".to_string()
    } else {
        detail
    };
    Error::new("busy", message)
}

pub(crate) fn paths(
    common: &Path,
    gitdir: &Path,
    branch: Option<&str>,
) -> Vec<(&'static str, PathBuf)> {
    let mut paths = Vec::with_capacity(6);
    paths.push(("index", gitdir.join("index.lock")));
    if let Some(name) = branch.filter(|name| {
        name.starts_with("refs/")
            && Path::new(name)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    }) {
        paths.push(("branch", common.join(format!("{name}.lock"))));
    }
    paths.push(("head", gitdir.join("HEAD.lock")));
    paths.push(("packed_refs", common.join("packed-refs.lock")));
    paths.push(("reftable", common.join("reftable/tables.list.lock")));
    if gitdir != common {
        paths.push(("reftable", gitdir.join("reftable/tables.list.lock")));
    }
    paths
}

pub(crate) fn observed(common: &Path, gitdir: &Path, branch: Option<&str>) -> Vec<Value> {
    let now = SystemTime::now();
    paths(common, gitdir, branch)
        .into_iter()
        .filter_map(|(kind, path)| {
            let meta = path.symlink_metadata().ok()?;
            let age = meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok());
            let (owner, action) = if kind == "index" && super::write::witnessed_index_lock(&path) {
                ("aigit", "retry_sync")
            } else {
                ("unknown", "move_aside_after_git_exits")
            };
            Some(json!({
                "path": path.to_string_lossy(), "kind": kind, "owner": owner,
                "age_seconds": age.map(|age| age.as_secs()),
                "action": action,
            }))
        })
        .collect()
}

pub(crate) fn lines(locks: &[Value]) -> Vec<String> {
    let mut lines: Vec<_> = locks
        .iter()
        .map(|lock| {
            let path = lock["path"].as_str().unwrap_or_default();
            let age = lock["age_seconds"].as_u64().map_or_else(
                || "时间未知".to_string(),
                |seconds| format!("距上次写入 {seconds} 秒"),
            );
            if lock["owner"] == "aigit" {
                format!("看到 AIGit 暂存区锁 {path}（{age}），运行 aigit sync 会核对并清理。")
            } else {
                format!("看到 Git 锁 {path}（{age}，占用者未知）。")
            }
        })
        .collect();
    if locks.iter().any(|lock| lock["owner"] == "unknown") {
        lines.push("先让这个仓库及其所有检出里的 Git 操作结束（含编辑器或后台任务）。确认没有 Git 在用该仓库后，把仍在挡路的上述锁移到别处，再运行 aigit sync。".into());
    }
    lines
}

impl WorkDir {
    pub(super) fn explain_git_locks(&self, mut error: Error) -> Error {
        if !matches!(error.code, "busy" | "git" | "unfinished_write" | "changed")
            || error.data["git_locks"].is_array()
        {
            return error;
        }
        let branch = super::worktree::read_head_symref(&self.gitdir);
        let locks = observed(&self.git.common, &self.gitdir, branch.as_deref());
        if !locks.is_empty() && (error.data.is_object() || error.data.is_null()) {
            error.message.push('\n');
            error.message.push_str(&lines(&locks).join("\n"));
            error.data["git_locks"] = json!(locks);
        }
        error
    }
}
