//! 跨进程锁与重入保护（`AIGIT_LOCKS`）：
//! - `manage.lock`：串行化 `install` / `uninstall`；
//! - `uninstall.lock`：仅由 `uninstall` 在持 `manage.lock` 期间持有，供 `check.lock` 内非阻塞探测；
//! - `check.lock`：短暂保护 `state.json`、`check.generation` 与 `tell-locks/<hash>.seq`；
//! - `tell-locks/<hash>.lock`：按规范化目录身份串行化单个工作目录的外部 `tell` / `--clear`。
//!
//! 锁顺序严格单向：`manage.lock` → `uninstall.lock` → `check.lock` → 非阻塞 `try_lock(tell-locks/<hash>.lock)`。
//! `check` / `on-event` 仅在已串行的 `check.lock` 内非阻塞探测 `uninstall.lock`，绝不反向阻塞等待，
//! 也不与普通并发检查或 `install` 互斥。

use crate::Result;
use crate::git::Repo;
use aigit_plugin_kit::{aigit, fsutil, hash, platform};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHECK_LOCK: &str = "check.lock";
const MANAGE_LOCK: &str = "manage.lock";
const UNINSTALL_LOCK: &str = "uninstall.lock";
const TELL_LOCKS_DIR: &str = "tell-locks";

pub(crate) fn check_lock_path(repo: &Repo) -> PathBuf {
    repo.state_dir.join(CHECK_LOCK)
}

fn manage_lock_path(repo: &Repo) -> PathBuf {
    repo.state_dir.join(MANAGE_LOCK)
}

fn uninstall_lock_path(repo: &Repo) -> PathBuf {
    repo.state_dir.join(UNINSTALL_LOCK)
}

/// 按规范化目录路径生成稳定的目录锁键（软链与真实路径归并到同一把锁）。
pub fn dir_lock_key(dir: &str) -> String {
    let canon = fsutil::dir_key(Path::new(dir));
    hash::sha256_hex(canon.as_os_str().as_encoded_bytes())
}

fn dir_lock_path(repo: &Repo, lock_key: &str) -> PathBuf {
    repo.state_dir
        .join(TELL_LOCKS_DIR)
        .join(format!("{lock_key}.lock"))
}

fn dir_seq_path(repo: &Repo, lock_key: &str) -> PathBuf {
    repo.state_dir
        .join(TELL_LOCKS_DIR)
        .join(format!("{lock_key}.seq"))
}

fn parse_env_locks() -> Result<Vec<Value>> {
    match std::env::var("AIGIT_LOCKS") {
        Ok(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw)
            .map_err(|e| crate::Error::new("nested", format!("AIGIT_LOCKS 无法解析：{e}"))),
        Ok(_) | Err(std::env::VarError::NotPresent) => Ok(vec![]),
        Err(std::env::VarError::NotUnicode(_)) => {
            crate::err("nested", "AIGIT_LOCKS 不是合法 UTF-8")
        }
    }
}

/// 判断 `held` 是否为本仓库 `crosscheck` 模块的任一把锁（`manage.lock`、`uninstall.lock`、
/// `check.lock` 或 `tell-locks/*.lock`），路径均经规范化归并软链。
fn is_repo_lock(state_dir: &Path, held: &Path) -> bool {
    let held_norm = fsutil::dir_key(held);
    if held_norm == fsutil::dir_key(&state_dir.join(MANAGE_LOCK))
        || held_norm == fsutil::dir_key(&state_dir.join(UNINSTALL_LOCK))
        || held_norm == fsutil::dir_key(&state_dir.join(CHECK_LOCK))
    {
        return true;
    }
    let Some(parent) = held_norm.parent() else {
        return false;
    };
    let Some(name) = held_norm.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".lock")
        && name.len() > ".lock".len()
        && parent == fsutil::dir_key(&state_dir.join(TELL_LOCKS_DIR))
}

/// 核对活着的调用方祖先进程未持有本仓库 `crosscheck` 的任一把锁，避免重入自锁或跨进程形成环
/// （例如 A 持目录锁，U 持 `manage.lock` 等 A，A 的回调再同步调 `install`/`uninstall`）。
pub(crate) fn check_no_reentry(repo: &Repo) -> Result<()> {
    let locks = parse_env_locks()?;
    for item in &locks {
        if let Some(held) = item["path"].as_str()
            && let Some(pid) = item["pid"].as_u64().and_then(|p| u32::try_from(p).ok())
            && platform::is_process_alive(pid)
            && is_repo_lock(&repo.state_dir, Path::new(held))
        {
            return crate::err(
                "nested",
                format!("嵌套调用会等待调用方 PID {pid} 持有的 {held}"),
            );
        }
    }
    Ok(())
}

/// 构造传给外部子进程的 `AIGIT_LOCKS`：继承外层锁并追加当前实际持有的锁路径。
pub(crate) fn child_locks_env(extra_paths: &[&Path]) -> Result<Option<String>> {
    let mut locks = parse_env_locks()?;
    let pid = std::process::id();
    for path in extra_paths {
        locks.push(json!({"pid": pid, "path": path}));
    }
    if locks.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::to_string(&locks)?))
    }
}

/// 准备一条带当前持锁清单的 `aigit` 命令。
pub(crate) fn command_with_locks(repo: &Repo, extra_paths: &[&Path]) -> Result<Command> {
    let mut cmd = aigit::command(&repo.common_dir);
    if let Some(env) = child_locks_env(extra_paths)? {
        cmd.env("AIGIT_LOCKS", env);
    }
    Ok(cmd)
}

/// `install` 持有的生命周期互斥锁。
pub struct ManageLock {
    _guard: fsutil::FileLock,
}

/// 获取 `install` 生命周期锁，获取前核对无祖先持有本仓库任一 `crosscheck` 锁。
pub fn lock_manage(repo: &Repo) -> Result<ManageLock> {
    check_no_reentry(repo)?;
    let guard = fsutil::lock_exclusive(&manage_lock_path(repo))?;
    Ok(ManageLock { _guard: guard })
}

/// `uninstall` 持有的生命周期锁：同时占用 `manage.lock` 与 `uninstall.lock`，
/// 既与 `install` 互斥，又允许 `check` / `on-event` 仅在卸载期间（而非安装期间）非阻塞识别卸载进行中。
pub struct UninstallLock {
    manage_path: PathBuf,
    uninstall_path: PathBuf,
    _uninstall: fsutil::FileLock,
    _manage: fsutil::FileLock,
}

impl UninstallLock {
    pub fn held_paths(&self) -> [&Path; 2] {
        [&self.manage_path, &self.uninstall_path]
    }
}

/// 获取 `uninstall` 生命周期锁，获取前核对无祖先持有本仓库任一 `crosscheck` 锁。
pub fn lock_uninstall(repo: &Repo) -> Result<UninstallLock> {
    check_no_reentry(repo)?;
    let manage_path = manage_lock_path(repo);
    let uninstall_path = uninstall_lock_path(repo);
    let manage = fsutil::lock_exclusive(&manage_path)?;
    let uninstall = fsutil::lock_exclusive(&uninstall_path)?;
    Ok(UninstallLock {
        manage_path,
        uninstall_path,
        _uninstall: uninstall,
        _manage: manage,
    })
}

/// 仅在已持有 `check.lock` 时调用：非阻塞探测当前是否有 `uninstall` 正在进行（不阻塞、不新建锁文件，
/// 且因 `check.lock` 已串行化所有检查者而不会出现并发检查互相误判）。
pub(crate) fn is_uninstalling(repo: &Repo) -> Result<bool> {
    Ok(fsutil::probe_lock_busy(&uninstall_lock_path(repo))?)
}

/// 单个工作目录的外部 `tell` / `--clear` 排他锁。
pub(crate) struct DirLock {
    path: PathBuf,
    _guard: fsutil::FileLock,
}

impl DirLock {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// 非阻塞试拿目录投递锁（供持 `check.lock` 时原子获取，永不阻塞 `check.lock`）。
pub(crate) fn try_lock_dir(repo: &Repo, lock_key: &str) -> Result<Option<DirLock>> {
    check_no_reentry(repo)?;
    let path = dir_lock_path(repo, lock_key);
    Ok(fsutil::try_lock_exclusive(&path)?.map(|guard| DirLock {
        path,
        _guard: guard,
    }))
}

/// 在不持 `check.lock` 时阻塞等待前一个同目录外部调用释放目录锁，醒来后立刻释放以便重新持 `check.lock` 复核。
pub(crate) fn wait_dir_free(repo: &Repo, lock_key: &str) -> Result<()> {
    check_no_reentry(repo)?;
    let _guard = fsutil::lock_exclusive(&dir_lock_path(repo, lock_key))?;
    Ok(())
}

/// 读取目录当前已提交的投递计划序号（须在持 `check.lock` 时调用）。
pub(crate) fn read_dir_seq(repo: &Repo, lock_key: &str) -> Result<u64> {
    let path = dir_seq_path(repo, lock_key);
    match fsutil::retry_on_sharing_violation(|| fs::read(&path)) {
        Ok(bytes) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                crate::Error::new(
                    "state",
                    format!("crosscheck/tell-locks/{lock_key}.seq 损坏"),
                )
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

/// 原子写入目录的新投递计划序号（须在持 `check.lock` 时调用）。
pub(crate) fn write_dir_seq(repo: &Repo, lock_key: &str, seq: u64) -> Result<()> {
    fsutil::write_atomic(
        &dir_seq_path(repo, lock_key),
        seq.to_string().as_bytes(),
        true,
        true,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(unix)]
    #[test]
    fn dir_lock_key_and_repo_lock_matching_handle_symlinks_and_scope() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "aigit-crosscheck-locks-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let real = root.join("real");
        let state_dir = root.join("repo-data/crosscheck");
        let other_dir = root.join("other-data/crosscheck");
        fs::create_dir_all(state_dir.join(TELL_LOCKS_DIR)).unwrap();
        fs::create_dir_all(other_dir.join(TELL_LOCKS_DIR)).unwrap();
        fs::create_dir_all(&real).unwrap();

        let link = root.join("link");
        let state_link = root.join("state-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        std::os::unix::fs::symlink(&state_dir, &state_link).unwrap();

        let k_real = dir_lock_key(real.to_str().unwrap());
        assert_eq!(k_real, dir_lock_key(link.to_str().unwrap()));
        assert_eq!(k_real, dir_lock_key(real.join(".").to_str().unwrap()));
        assert_eq!(k_real.len(), 64);

        assert!(is_repo_lock(&state_dir, &state_link.join(MANAGE_LOCK)));
        assert!(is_repo_lock(&state_dir, &state_link.join(UNINSTALL_LOCK)));
        assert!(is_repo_lock(&state_dir, &state_link.join(CHECK_LOCK)));
        assert!(is_repo_lock(
            &state_dir,
            &state_link
                .join(TELL_LOCKS_DIR)
                .join(format!("{k_real}.lock"))
        ));
        assert!(!is_repo_lock(
            &state_dir,
            &state_link
                .join(TELL_LOCKS_DIR)
                .join(format!("{k_real}.seq"))
        ));
        assert!(!is_repo_lock(
            &state_dir,
            &other_dir
                .join(TELL_LOCKS_DIR)
                .join(format!("{k_real}.lock"))
        ));
        assert!(!is_repo_lock(
            &state_dir,
            &root.join("repo-data/event-locks/crosscheck.event.lock")
        ));

        let _ = fs::remove_dir_all(&root);
    }
}
