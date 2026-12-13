//! `prune` 工作目录身份与路径核验：防止把软链接、主检出、另一仓库或已替换目录当成目标工作树操作。

use crate::inuse::{REASON_LINK, REASON_WORKTREE};
use crate::prune_report::{REASON_LOCKED, REASON_REMOVE_FAILED};
use aigit_plugin_kit::fsutil;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// 经核实属于本仓库的真实链接工作目录身份（规范路径与其在 `<common_dir>/worktrees/` 下的管理目录）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedWorktree {
    pub wt_canon: PathBuf,
    pub admin_dir: PathBuf,
}

/// 去掉末尾分隔符，避免 POSIX `lstat("/path/link/")` 跟着末尾 `/` 解析软链接。
pub(crate) fn strip_trailing_sep(path: &Path) -> PathBuf {
    let cleaned: PathBuf = path.components().collect();
    if cleaned.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        cleaned
    }
}

/// 路径本身（最后一段，不跟着软链接）是否是软链接。
pub(crate) fn is_symlink_path(path: &Path) -> bool {
    let clean = strip_trailing_sep(path);
    fs::symlink_metadata(&clean).is_ok_and(|m| m.file_type().is_symlink())
}

/// 只规范化父目录、保留最后一段原名（绝不把指向别处的软链接解析成目标目录）。
pub(crate) fn lexical_with_canon_parent(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let lex = fsutil::lexical(&abs);
    if let (Some(parent), Some(name)) = (lex.parent(), lex.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    lex
}

/// 核验 `wt_path` 是本仓库下真实存在的链接工作目录，且 `.git` 与 `<common_dir>/worktrees/<name>/gitdir`
/// 双向互指、且未被 `git worktree lock` 锁住。
pub(crate) fn verify_linked_worktree(
    common_dir: &Path,
    wt_path: &Path,
) -> std::result::Result<VerifiedWorktree, (&'static str, String)> {
    let clean = strip_trailing_sep(wt_path);
    let meta = fs::symlink_metadata(&clean)
        .map_err(|_| (REASON_REMOVE_FAILED, "工作目录已不存在".to_string()))?;
    if meta.file_type().is_symlink() {
        return Err((REASON_LINK, "工作目录根是软链接，不动".to_string()));
    }
    if !meta.file_type().is_dir() {
        return Err((REASON_WORKTREE, "工作目录根不是真实目录，不动".to_string()));
    }
    let wt_canon = fs::canonicalize(&clean)
        .map_err(|_| (REASON_REMOVE_FAILED, "无法定位工作目录真实路径".to_string()))?;

    let admin_dir = resolve_admin_dir(common_dir, &clean)?;
    verify_backlink(&admin_dir, &wt_canon)?;
    check_not_locked(&admin_dir)?;
    Ok(VerifiedWorktree {
        wt_canon,
        admin_dir,
    })
}

/// 动手前再次确认 `wt_path` 仍是同那一个真实链接工作目录（未被替换、移动或加锁）。
pub(crate) fn verify_same_worktree(
    common_dir: &Path,
    wt_path: &Path,
    expected: &VerifiedWorktree,
) -> std::result::Result<(), (&'static str, String)> {
    let current = verify_linked_worktree(common_dir, wt_path)?;
    if current != *expected {
        return Err((
            REASON_WORKTREE,
            "工作目录在检查后被替换或移动，不动".to_string(),
        ));
    }
    Ok(())
}

/// 供暂存与恢复使用：核实 `wt_path` 仍是真实目录且 `.git` 与 `expected_admin_dir` 双向互指。
pub(crate) fn verify_exact_worktree_dir(wt_path: &Path, expected_admin_dir: &Path) -> bool {
    let clean = strip_trailing_sep(wt_path);
    let Ok(meta) = fs::symlink_metadata(&clean) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return false;
    }
    let Ok(wt_canon) = fs::canonicalize(&clean) else {
        return false;
    };
    let Ok(expected_admin) = fs::canonicalize(expected_admin_dir) else {
        return false;
    };
    let Some(actual_admin) = read_dot_git_target(&clean) else {
        return false;
    };
    actual_admin == expected_admin && verify_backlink(&expected_admin, &wt_canon).is_ok()
}

/// 供中断恢复使用：核实 `wt_path` 与 `expected_admin_dir` 双向互指且管理目录属于本仓库
/// （即便目录被 `git worktree lock` 锁住，仍允许把上次中断暂存的生成物安全放回原处）。
pub(crate) fn verify_exact_worktree_in_repo(
    common_dir: &Path,
    wt_path: &Path,
    expected_admin_dir: &Path,
) -> bool {
    let Ok(expected_admin) = fs::canonicalize(expected_admin_dir) else {
        return false;
    };
    let common_canon = fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let worktrees_root = common_canon.join("worktrees");
    if !expected_admin.starts_with(&worktrees_root) || expected_admin == worktrees_root {
        return false;
    }
    verify_exact_worktree_dir(wt_path, &expected_admin)
}

fn read_dot_git_target(wt_path: &Path) -> Option<PathBuf> {
    let dot_git = wt_path.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let raw = text
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        wt_path.join(p)
    };
    fs::canonicalize(joined).ok()
}

fn resolve_admin_dir(
    common_dir: &Path,
    wt_path: &Path,
) -> std::result::Result<PathBuf, (&'static str, String)> {
    let Some(admin_dir) = read_dot_git_target(wt_path) else {
        return Err((
            REASON_WORKTREE,
            "工作目录的 .git 不是有效的链接工作树文件，不动".to_string(),
        ));
    };
    let common_canon = fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let worktrees_root = common_canon.join("worktrees");
    if !admin_dir.starts_with(&worktrees_root) || admin_dir == worktrees_root {
        return Err((
            REASON_WORKTREE,
            "工作目录的 .git 不属于本仓库，不动".to_string(),
        ));
    }
    Ok(admin_dir)
}

fn verify_backlink(
    admin_dir: &Path,
    wt_canon: &Path,
) -> std::result::Result<(), (&'static str, String)> {
    let gitdir_file = admin_dir.join("gitdir");
    let text = fs::read_to_string(&gitdir_file).map_err(|_| {
        (
            REASON_WORKTREE,
            "无法核对仓库工作树管理记录，不动".to_string(),
        )
    })?;
    let raw = text.trim_end_matches(['\r', '\n']);
    if raw.is_empty() {
        return Err((REASON_WORKTREE, "仓库工作树管理记录为空，不动".to_string()));
    }
    let back_dot_git = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        admin_dir.join(raw)
    };
    if back_dot_git.file_name() != Some(OsStr::new(".git")) {
        return Err((
            REASON_WORKTREE,
            "工作目录路径与仓库工作树记录不一致，不动".to_string(),
        ));
    }
    let Some(back_wt) = back_dot_git.parent() else {
        return Err((
            REASON_WORKTREE,
            "工作目录路径与仓库工作树记录不一致，不动".to_string(),
        ));
    };
    if is_symlink_path(back_wt) {
        return Err((REASON_LINK, "工作目录根是软链接，不动".to_string()));
    }
    let Ok(back_canon) = fs::canonicalize(back_wt) else {
        return Err((
            REASON_WORKTREE,
            "工作目录路径与仓库工作树记录不一致，不动".to_string(),
        ));
    };
    if back_canon != wt_canon {
        return Err((
            REASON_WORKTREE,
            "工作目录路径与仓库工作树记录不一致，不动".to_string(),
        ));
    }
    Ok(())
}

fn check_not_locked(admin_dir: &Path) -> std::result::Result<(), (&'static str, String)> {
    let lock_file = admin_dir.join("locked");
    if fs::symlink_metadata(&lock_file).is_err() {
        return Ok(());
    }
    let reason = fs::read_to_string(&lock_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let msg = match reason {
        Some(r) => format!("已被 git worktree lock 锁住（{r}）"),
        None => "已被 git worktree lock 锁住".to_string(),
    };
    Err((REASON_LOCKED, msg))
}
