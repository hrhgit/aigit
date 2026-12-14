//! 按提交建下层与统一锁/清理协议（`docs/plus/cow/follow.md`）。和系统无关（可执行位、符号链接、错误分类交给 `imp`）。
//!
//! 统一锁协议（全部经 `aigit-plugin-kit::fsutil::FileLock` 实现，锁文件集中在 `<库>/.locks/`）：
//! - 建下层：`.locks/.tmp-<提交>-<pid>-<序号>.lock` 从建临时目录前持排他锁到 `rename` 之后；
//!   发布前同时持目标 `.locks/<提交>.lock` 共享锁，消除发布到挂载之间的无锁空窗。
//! - 用下层：挂载、换下层的新旧两个下层、硬链接读 `from`，均持 `.locks/<提交>.lock` 共享锁
//!   （`lock_shared_checked` 防删锁分裂），拿不到锁或无权限直接报错不放行；挂载、换入与硬链接源均刷新修改时间。
//! - 清理：统一经 `.prune.lock` 串行化；对单个下层抢 `.locks/<提交>.lock` 排他锁后重新核对引用和宽限期，
//!   再先锁 `.locks/.trash-*.lock` 后改名、删提交锁、放提交锁、持垃圾锁删目录。

mod build;
mod prune;

pub use build::{Built, build};
#[doc(hidden)]
pub use build::{HeldBuild, build_held, build_held_resolved, diff_paths_raw};
pub use prune::{
    AUTO_PRUNE_THRESHOLD_DEFAULT, DEFAULT_EXPIRE_SECS, EXPIRE_NEVER, KeptCounts, PruneOptions,
    PruneReport, auto_prune_if_needed, parse_duration, parse_expire, prune,
};
#[doc(hidden)]
pub use prune::{
    PruneConfig, prune_auto, prune_auto_with_ctx, prune_with_common_dir, read_prune_config_from,
    read_prune_config_in, spawn_auto_prune_if_needed,
};

use crate::linefile;
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 下层库里放各条目锁文件的隐藏目录：`<commit>.lock`、`.tmp-*.lock`、`.trash-*.lock`。
pub(crate) const LOCKS_DIR: &str = ".locks";
/// 下层库全局清理锁：手动 `cow prune` 和后台 `cow prune --auto` 共用。
pub(crate) const PRUNE_LOCK: &str = ".prune.lock";
/// 下层库清理调度协调锁：串行化自动清理探测、唯一 runner 启动、Backoff 更新与冷却提交。
pub(crate) const PRUNE_SCHEDULE_LOCK: &str = ".prune-schedule.lock";
/// 下层库清理调度状态文件（仅在 `.prune-schedule.lock` 内读写）。
pub(crate) const PRUNE_SCHEDULE_STATE: &str = ".prune-schedule.json";
/// 下层库清理冷却与退避记录文件：手动和自动清理共用。
pub(crate) const LAST_PRUNE: &str = ".last-prune";
/// 下层库里记下的所属仓库 `common_dir`，供仓外身份核对查找仓库（C11）。
pub(crate) const STORE_REPO: &str = ".repo";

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

/// 判断 `lower` 是否属于下层库 `store`：先规范化路径，再校验末段是合法提交号（C4）。
pub fn commit_in_store(lower: &Path, store: &Path) -> Option<String> {
    let store_norm = fsutil::normalize_path(store);
    let lower_norm = fsutil::normalize_path(lower);
    if lower_norm.parent() != Some(store_norm.as_path()) {
        return None;
    }
    let name = lower_norm.file_name()?.to_str()?;
    is_commit_hex(name).then(|| name.to_string())
}

/// 记录下层库所属的仓库 `common_dir`（若未变则跳过写盘；零子进程把工作树路径折回永久 `.git` 目录）。
pub(crate) fn write_store_repo(store: &Path, repo_dir: &Path) {
    let common = resolve_common_dir_best_effort(repo_dir);
    let record = store.join(STORE_REPO);
    if linefile::read_path_file(&record).ok().flatten().as_deref() == Some(common.as_path()) {
        return;
    }
    let _ = linefile::write_path_file(&record, &common);
}

fn resolve_common_dir_best_effort(dir: &Path) -> PathBuf {
    let norm = fsutil::normalize_path(dir);
    let gitdir = if norm.join("HEAD").is_file() {
        norm
    } else if norm.join(".git").is_dir() {
        norm.join(".git")
    } else if norm.join(".git").is_file() {
        match std::fs::read_to_string(norm.join(".git")) {
            Ok(raw) => crate::config::resolve_gitdir_pointer(&norm, &raw),
            Err(_) => return norm,
        }
    } else {
        return norm;
    };
    if let Ok(raw) = std::fs::read_to_string(gitdir.join("commondir")) {
        let rel = raw.trim();
        if !rel.is_empty() {
            let p = Path::new(rel);
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                gitdir.join(p)
            };
            return fsutil::normalize_path(&joined);
        }
    }
    gitdir
}

/// 读下层库记下的仓库目录。
pub(crate) fn read_store_repo(store: &Path) -> Option<PathBuf> {
    linefile::read_path_file(&store.join(STORE_REPO))
        .ok()
        .flatten()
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

/// 在下层库 `store` 里挑一份现成的提交给 `--from` 硬链接用：
/// 库为空直接返回 `None`（省掉 `git rev-parse`）；否则优先 `commit` 的父提交，
/// 其次挑库里最近使用过（按目录与锁文件的较大 mtime，C7）、且在仓库里找得到的一份。
pub fn pick_from(repo: &Path, store: &Path, commit: &str) -> Option<String> {
    let entries = std::fs::read_dir(store).ok()?;
    let mut best: Option<(SystemTime, String)> = None;
    let mut has_any = false;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_commit_hex(name) || name == commit {
            continue;
        }
        has_any = true;
        let dir_t = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let lock_t = std::fs::metadata(entry_lock_path(store, name))
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let used = dir_t.max(lock_t);
        if best.as_ref().is_none_or(|(t, _)| used > *t) {
            best = Some((used, name.to_string()));
        }
    }
    if !has_any {
        return None;
    }
    let parent = format!("{commit}^");
    if let Ok(p) = resolve(repo, &parent)
        && p != commit
        && path_in(store, &p).is_dir()
    {
        return Some(p);
    }
    let (_, candidate) = best?;
    resolve(repo, &candidate).ok()
}
