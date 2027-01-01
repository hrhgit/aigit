//! 什么算有人在用：统一的“清 / 留”判断函数与 `aigit hold --list` 查询。

use crate::find::{CacheCandidate, CacheProtection};
use crate::measure::MeasuredCache;
use crate::{Error, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::fsutil::{self, FileLock};
use std::path::Path;

pub const REASON_LOCKED: &str = "locked";
pub const REASON_CHANGED: &str = "changed";
pub const REASON_PRIVATE: &str = "private";
pub const REASON_DECLARATION: &str = "declaration_error";
pub const REASON_RECENT: &str = "recent";
pub const REASON_SPACE: &str = "space_ok";
pub const REASON_HELD: &str = "held";
pub const REASON_WORKTREE_BUSY: &str = "worktree_busy";
pub const REASON_CWD: &str = "cwd";
pub const REASON_LINK: &str = "link";
pub const REASON_MOUNT: &str = "mount";
pub const REASON_WORKTREE: &str = "worktree";

/// 一块缓存的清理结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Clean,
    Keep { reason: &'static str },
}

impl Verdict {
    pub fn keep(reason: &'static str) -> Self {
        Self::Keep { reason }
    }

    pub fn is_clean(&self) -> bool {
        matches!(self, Self::Clean)
    }

    pub fn verdict_str(&self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Keep { .. } => "keep",
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Clean => None,
            Self::Keep { reason } => Some(reason),
        }
    }
}

/// 统一判断一块缓存是“清”还是“留”以及原因。
///
/// 平时都留着。`tight`（整仓或缓存超出预算，或剩余空间低于 `minFree`）时才清，
/// `idle` 之内写过的仍然留着。`now_mode`（`--now`）不看空间和写入时间。
/// 谁在用由使用的一方用 `aigit hold` 登记，这里不猜。
pub fn decide(
    cache: &MeasuredCache,
    held: bool,
    tight: bool,
    now_mode: bool,
    idle_secs: u64,
    now_secs: i64,
) -> Verdict {
    if let Some(reason) = protection_reason(&cache.candidate) {
        return Verdict::keep(reason);
    }
    if cache.candidate.is_symlink {
        return Verdict::keep(REASON_LINK);
    }
    if cache.has_mount {
        return Verdict::keep(REASON_MOUNT);
    }
    if cache.candidate.has_worktree {
        return Verdict::keep(REASON_WORKTREE);
    }
    if !now_mode {
        if !tight {
            return Verdict::keep(REASON_SPACE);
        }
        let idle = i64::try_from(idle_secs).unwrap_or(i64::MAX);
        if now_secs.saturating_sub(cache.written) < idle {
            return Verdict::keep(REASON_RECENT);
        }
    }
    if held {
        return Verdict::keep(REASON_HELD);
    }
    Verdict::Clean
}

pub(crate) fn protection_reason(cache: &CacheCandidate) -> Option<&'static str> {
    match (&cache.protection, cache.locked) {
        (_, true) => Some(REASON_LOCKED),
        (Some(CacheProtection::Private(_)), _) => Some(REASON_PRIVATE),
        (Some(CacheProtection::Keep), _) => Some("keep"),
        (Some(CacheProtection::DeclarationError), _) => Some(REASON_DECLARATION),
        (Some(CacheProtection::Changed), _) => Some(REASON_CHANGED),
        _ => None,
    }
}

/// 占位写入者和移走缓存的一方共用命令行的工作目录锁。只试一次，
/// 避免持有清理锁等另一个正在操作工作目录的命令。拿到后还要重新查占位。
pub(crate) fn try_worktree_lock(gitdir: &Path) -> Result<Option<FileLock>> {
    Ok(fsutil::try_lock_in_existing_dir(
        &gitdir.join("aigit-work.lock"),
    )?)
}

/// 询问一个工作目录是否正被 `aigit hold` 占着。
pub fn is_worktree_held(worktree: &Path) -> Result<bool> {
    let mut cmd = aigit::command(worktree);
    cmd.args(["hold", "--list", "--json"]);
    let out = aigit::output_result(&mut cmd, None)?;
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if out.code == 0 && val["ok"] == true {
        return val["held"].as_bool().ok_or_else(|| {
            Error::new(
                "aigit",
                format!(
                    "工作目录 {} 的占位结果缺少布尔字段 held",
                    worktree.display()
                ),
            )
        });
    }
    let msg = val["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| out.stderr.trim().to_string());
    Err(Error::new(
        "aigit",
        format!(
            "查询工作目录 {} 的占位失败：{}",
            worktree.display(),
            if msg.is_empty() {
                "退出码非 0"
            } else {
                &msg
            }
        ),
    ))
}

/// 给人看的不清原因中文说明。
pub fn describe_reason(reason: Option<&str>) -> String {
    match reason {
        None => "可清".into(),
        Some(REASON_LOCKED) => "工作目录被 Git 锁定".into(),
        Some(REASON_CHANGED) => "扫描后有变化或无法复核".into(),
        Some("keep") => "与留底目录相交".into(),
        Some(REASON_PRIVATE) => "含声明为私密的文件".into(),
        Some(REASON_DECLARATION) => "无法核对文件分类声明".into(),
        Some(REASON_RECENT) => "刚被写过".into(),
        Some(REASON_SPACE) => "空间够用，先留着".into(),
        Some(REASON_HELD) => "目录被 aigit hold 占着".into(),
        Some(crate::build::BUSY) => "共享编译结果正在使用".into(),
        Some(REASON_WORKTREE_BUSY) => "工作目录正在执行其他操作".into(),
        Some(REASON_CWD) => "当前命令就在这个工作目录里运行".into(),
        Some(REASON_LINK) => "缓存根是软链接，不动".into(),
        Some(REASON_MOUNT) => "里面挂着别的文件系统，不动".into(),
        Some(REASON_WORKTREE) => "里面有工作目录，不动".into(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
#[path = "inuse_tests.rs"]
mod tests;
