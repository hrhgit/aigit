//! 按提交建下层与统一锁/清理协议（`docs/plus/cow/follow.md`）。和系统无关（可执行位、符号链接交给 `imp`）。
//!
//! 统一锁协议（全部经 `aigit-plugin-kit::fsutil::FileLock` 实现，锁文件集中在 `<库>/.locks/`）：
//! - 建下层：`.locks/.tmp-<提交>-<pid>-<序号>.lock` 从建临时目录前持排他锁到 `rename` 之后；
//!   发布前同时持目标 `.locks/<提交>.lock` 共享锁，消除发布到挂载之间的无锁空窗。
//! - 用下层：挂载、换下层的新旧两个下层、硬链接读 `from`，均持 `.locks/<提交>.lock` 共享锁
//!   （`lock_shared_checked` 防删锁分裂），拿不到锁或无权限直接报错不放行；挂载与换入时刷新修改时间。
//! - 清理：统一经 `.prune.lock` 串行化；对单个下层抢 `.locks/<提交>.lock` 排他锁后重新核对引用和宽限期，
//!   再先锁 `.locks/.trash-*.lock` 后改名、删提交锁、放提交锁、持垃圾锁删目录。

mod build;
mod prune;

pub use build::{Built, build};
#[doc(hidden)]
pub use build::{HeldBuild, build_held, diff_paths_raw};
pub use prune::{
    AUTO_PRUNE_THRESHOLD_DEFAULT, DEFAULT_EXPIRE_SECS, EXPIRE_NEVER, KeptCounts, PruneOptions,
    PruneReport, auto_prune_if_needed, parse_duration, parse_expire, prune,
};
#[doc(hidden)]
pub use prune::{
    PruneConfig, prune_auto, read_prune_config, read_prune_config_in, spawn_auto_prune_if_needed,
};

use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git;
use std::path::{Path, PathBuf};

/// 下层库里放各条目锁文件的隐藏目录：`<commit>.lock`、`.tmp-*.lock`、`.trash-*.lock`。
pub(crate) const LOCKS_DIR: &str = ".locks";
/// 下层库全局清理锁：手动 `cow prune` 和后台 `cow prune --auto` 共用。
pub(crate) const PRUNE_LOCK: &str = ".prune.lock";
/// 下层库清理冷却与退避记录文件：手动和自动清理共用。
pub(crate) const LAST_PRUNE: &str = ".last-prune";

pub(crate) fn git_ok(repo: &Path, args: &[&str]) -> Result<git::Out> {
    let out = git::output(git::command(repo).args(args), None)?;
    out.checked(|| format!("git {}", args.join(" ")))
}

/// 提交的完整编号。
pub fn resolve(repo: &Path, commit: &str) -> Result<String> {
    let rev = format!("{commit}^{{commit}}");
    Ok(git_ok(repo, &["rev-parse", "--verify", "--quiet", &rev])?.text())
}

/// 提交号（40 位 SHA-1 或 64 位 SHA-256 小写十六进制）。
pub fn is_commit_hex(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 库 `store` 里提交 `commit` 的那一份在哪（不管建没建）。
pub fn path_in(store: &Path, commit: &str) -> PathBuf {
    store.join(commit)
}

/// 下层库 `store` 中条目 `name`（提交号、`.tmp-*` 或 `.trash-*`）对应的锁文件路径。
pub(crate) fn entry_lock_path(store: &Path, name: &str) -> PathBuf {
    store.join(LOCKS_DIR).join(format!("{name}.lock"))
}

/// 若 `lower` 是下层库中的提交目录（目录名是合法提交号），返回它的锁文件路径；
/// 非提交号普通目录不建锁文件，避免在 `.locks/` 下泄漏永不回收的孤儿锁。
pub(crate) fn lock_path_for(lower: &Path) -> Option<PathBuf> {
    let parent = lower.parent()?;
    let name = lower.file_name()?.to_str()?;
    is_commit_hex(name).then(|| entry_lock_path(parent, name))
}

/// 持住下层 `lower` 的共享锁并复核它仍是目录：只要这把锁还在，任何并发 `cow prune` 都不可能删掉它。
/// 建 `.locks` 或拿锁无权限时一律报错，绝不静默无锁放行。非提交号普通目录校验存在后返回 `Ok(None)`。
pub(crate) fn hold_lower(lower: &Path) -> Result<Option<FileLock>> {
    let Some(lock_path) = lock_path_for(lower) else {
        if !lower.is_dir() {
            return Err(Error::new(
                "io",
                format!("下层 {} 不存在或不是目录", lower.display()),
            ));
        }
        return Ok(None);
    };
    let guard = fsutil::lock_shared_checked(&lock_path).map_err(|e| io_error(&lock_path, e))?;
    if !lower.is_dir() {
        return Err(Error::new(
            "io",
            format!("下层 {} 不存在或已被清理", lower.display()),
        ));
    }
    Ok(Some(guard))
}

/// 在下层库 `store` 里挑一份现成的提交给 `--from` 硬链接用：优先 `commit` 的父提交，
/// 否则挑库里最近修改过、且在这个仓库里找得到的一份。
pub fn pick_from(repo: &Path, store: &Path, commit: &str) -> Option<String> {
    let parent = format!("{commit}^");
    if let Ok(p) = resolve(repo, &parent)
        && p != commit
        && path_in(store, &p).is_dir()
    {
        return Some(p);
    }
    let entries = std::fs::read_dir(store).ok()?;
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_commit_hex(name) || name == commit {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, name.to_string()));
        }
    }
    let (_, candidate) = best?;
    resolve(repo, &candidate).ok()
}
