//! 跨平台（Linux / macOS / Windows）不跟软链接的安全缓存删除与 `disk/` 状态目录管理。
//!
//! - `disk/`、`disk/lock`、`disk/state.json`、`disk/trash`、`disk/prune-stage`、`disk/preserved`
//!   均经 `symlink_metadata` 核实非软链接，遇软链接直接报 `unsafe_path` 失败关闭；
//! - 清缓存优先原子改名进 `disk/trash/` 后不跟软链接自底向上删除；
//! - 跨文件系统（`CrossesDevices` / `EXDEV`）无法改名进 `trash/` 时，原地安全不跟软链接自底向上删除；
//! - 删除目录树时绝不跟随内部软链接、绝不跨文件系统挂载点递归、受深度上限保护。

use crate::find::has_cachedir_tag;
use crate::now;
use crate::prune_guard::strip_trailing_sep;
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::owned::parents_real;
use aigit_plugin_kit::platform;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_TREE_DEPTH: usize = 64;

static SLOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// 实际采用的删除方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMethod {
    ViaTrash,
    InPlace,
    AlreadyGone,
    Changed,
}

/// 删除与 `disk/` 状态目录管理中的错误分类：`UnsafePath` 表示关键路径为软链接或非预期类型，必须中止。
#[derive(Debug)]
pub(crate) enum RemoveError {
    UnsafePath(String),
    Io(io::Error),
}

impl RemoveError {
    pub(crate) fn into_io(self) -> io::Error {
        match self {
            Self::UnsafePath(msg) => io::Error::new(ErrorKind::InvalidInput, msg),
            Self::Io(e) => e,
        }
    }
}

pub(crate) fn map_error(e: RemoveError) -> crate::Error {
    match e {
        RemoveError::UnsafePath(msg) => crate::Error::new("unsafe_path", msg),
        RemoveError::Io(io_err) => io_err.into(),
    }
}

/// 跨平台 `<数据目录>/disk` 状态目录句柄。
#[derive(Debug, Clone)]
pub(crate) struct DiskWorkspace {
    state_dir: PathBuf,
}

impl DiskWorkspace {
    pub(crate) fn open_or_create(state_dir: &Path) -> Result<Self, RemoveError> {
        let clean = strip_trailing_sep(state_dir);
        ensure_real_dir(&clean, &clean.display().to_string())?;
        Ok(Self { state_dir: clean })
    }

    pub(crate) fn try_lock(&self) -> Result<Option<FileLock>, RemoveError> {
        try_lock_in(&self.state_dir)
    }

    /// 持锁开头整理 `disk/`：核验关键子路径非软链接，并安全清空 `trash/`（绝不动 `prune-stage/` 与 `preserved/`）。
    pub(crate) fn prepare_workspace(&self) -> Result<(), RemoveError> {
        ensure_real_dir(&self.state_dir, "disk")?;
        check_optional_real_dir(&self.state_dir.join("prune-stage"), "disk/prune-stage")?;
        check_optional_real_dir(&self.state_dir.join("preserved"), "disk/preserved")?;
        check_optional_regular_file(&self.state_dir.join("state.json"), "disk/state.json")?;
        empty_trash_dir(&self.state_dir.join("trash"))
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

/// 校验已存在路径是真实目录（绝非软链接），不存在时安全创建。
pub(crate) fn ensure_real_dir(path: &Path, label: &str) -> Result<(), RemoveError> {
    let clean = strip_trailing_sep(path);
    match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(RemoveError::UnsafePath(format!(
            "{label} 不是真实目录（可能是软链接）"
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(parent) = clean.parent()
                && !parent.as_os_str().is_empty()
                && fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(RemoveError::UnsafePath(format!(
                    "{label} 的父目录是软链接，拒绝创建"
                )));
            }
            fs::create_dir_all(&clean).map_err(RemoveError::Io)?;
            match fs::symlink_metadata(&clean) {
                Ok(m) if m.file_type().is_dir() => Ok(()),
                Ok(_) => Err(RemoveError::UnsafePath(format!(
                    "{label} 不是真实目录（可能是软链接）"
                ))),
                Err(e) => Err(RemoveError::Io(e)),
            }
        }
        Err(e) => Err(RemoveError::Io(e)),
    }
}

pub(crate) fn check_optional_real_dir(path: &Path, label: &str) -> Result<(), RemoveError> {
    let clean = strip_trailing_sep(path);
    match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(RemoveError::UnsafePath(format!(
            "{label} 不是真实目录（可能是软链接）"
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RemoveError::Io(e)),
    }
}

pub(crate) fn check_optional_regular_file(path: &Path, label: &str) -> Result<(), RemoveError> {
    let clean = strip_trailing_sep(path);
    match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_file() => Ok(()),
        Ok(_) => Err(RemoveError::UnsafePath(format!(
            "{label} 不是普通文件（可能是软链接或目录）"
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RemoveError::Io(e)),
    }
}

/// 在不跟随软链接的前提下尝试获取 `<state_dir>/lock` 非阻塞排他锁。
pub(crate) fn try_lock_in(state_dir: &Path) -> Result<Option<FileLock>, RemoveError> {
    ensure_real_dir(state_dir, "disk")?;
    let lock_path = state_dir.join("lock");
    check_optional_regular_file(&lock_path, "disk/lock")?;
    fsutil::try_lock_exclusive_checked(&lock_path).map_err(|e| {
        if e.kind() == ErrorKind::InvalidInput {
            RemoveError::UnsafePath(format!("disk/lock 不是安全普通文件：{e}"))
        } else {
            RemoveError::Io(e)
        }
    })
}

/// 安全清空 `trash_dir`：拒绝软链接、非目录或跨文件系统挂载点，绝不跟随内部软链接。
pub fn empty_trash(trash_dir: &Path) -> io::Result<()> {
    empty_trash_dir(trash_dir).map_err(RemoveError::into_io)
}

pub(crate) fn empty_trash_dir(trash_dir: &Path) -> Result<(), RemoveError> {
    let clean = strip_trailing_sep(trash_dir);
    let meta = match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_dir() => m,
        Ok(_) => {
            return Err(RemoveError::UnsafePath(format!(
                "{} 不是真实目录（可能是软链接）",
                clean.display()
            )));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(parent) = clean.parent()
                && !parent.as_os_str().is_empty()
                && fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(RemoveError::UnsafePath(format!(
                    "{} 不是真实目录（可能是软链接）",
                    parent.display()
                )));
            }
            return Ok(());
        }
        Err(e) => return Err(RemoveError::Io(e)),
    };
    let root_fs = platform::file_disk_info(&meta).fs_id;
    empty_dir_contents_nofollow(&clean, root_fs, 0)
}

/// 自底向上删除目录树：严格使用 `symlink_metadata`，绝不跟随软链接、绝不跨文件系统递归。
pub(crate) fn remove_tree_nofollow(root: &Path) -> Result<(), RemoveError> {
    let clean = strip_trailing_sep(root);
    let meta = match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_dir() => m,
        Ok(_) => {
            return Err(RemoveError::UnsafePath(format!(
                "{} 不是真实目录（可能是软链接）",
                clean.display()
            )));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(RemoveError::Io(e)),
    };
    let root_fs = platform::file_disk_info(&meta).fs_id;
    empty_dir_contents_nofollow(&clean, root_fs, 0)?;
    match fs::remove_dir(&clean) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RemoveError::Io(e)),
    }
}

fn empty_dir_contents_nofollow(
    dir: &Path,
    root_fs: Option<u64>,
    depth: usize,
) -> Result<(), RemoveError> {
    if depth > MAX_TREE_DEPTH {
        return Err(RemoveError::UnsafePath(format!(
            "目录层级超过安全上限（{MAX_TREE_DEPTH}），停止删除：{}",
            dir.display()
        )));
    }
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(RemoveError::Io(e)),
    };
    for entry in rd {
        let entry = entry.map_err(RemoveError::Io)?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(RemoveError::Io(e)),
        };
        if meta.file_type().is_symlink() {
            unlink_symlink(&path).map_err(RemoveError::Io)?;
        } else if meta.file_type().is_dir() {
            if let Some(expected_fs) = root_fs
                && platform::file_disk_info(&meta).fs_id != Some(expected_fs)
            {
                return Err(RemoveError::UnsafePath(format!(
                    "目录内存在跨文件系统挂载点，停止删除：{}",
                    path.display()
                )));
            }
            empty_dir_contents_nofollow(&path, root_fs, depth + 1)?;
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(RemoveError::Io(e)),
            }
        } else {
            fsutil::remove_file_with_retry(&path).map_err(RemoveError::Io)?;
        }
    }
    Ok(())
}

/// 删除符号链接本身（Windows 上目录符号链接需用 `remove_dir`），绝不触及目标。
fn unlink_symlink(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(first_err) => match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err(first_err),
        },
    }
}

/// 删掉一块缓存（供独立调用方使用）：优先原子改名进 `trash/` 后不跟软链接自底向上删除，
/// 跨文件系统时原地安全不跟软链接删除。
pub fn remove_cache(cache_path: &Path, trash_dir: &Path) -> io::Result<RemoveMethod> {
    let clean_trash = strip_trailing_sep(trash_dir);
    let Some(state_dir) = clean_trash.parent() else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("trash 路径缺少父目录：{}", trash_dir.display()),
        ));
    };
    let res = remove_cache_in_scope(state_dir, cache_path, None, false, remove_tree_nofollow)
        .map_err(RemoveError::into_io)?;
    if res == RemoveMethod::Changed {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "缓存或上层目录不是安全真实目录，已保留并中止删除",
        ));
    }
    Ok(res)
}

/// 跨平台安全删一块缓存：核验非软链接与作用域真实父目录，优先原子改名进 `disk/trash/` 后
/// 交给调用方在工作目录锁外删除。跨卷不能改名，持有调用方的锁直到原地删除结束。
pub(crate) fn remove_cache_in_scope(
    state_dir: &Path,
    cache_path: &Path,
    scope_root: Option<&Path>,
    require_tag: bool,
    after_rename: impl FnOnce(&Path) -> Result<(), RemoveError>,
) -> Result<RemoveMethod, RemoveError> {
    let clean_cache = strip_trailing_sep(cache_path);
    ensure_real_dir(state_dir, "disk")?;
    let meta = match fs::symlink_metadata(&clean_cache) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(RemoveMethod::AlreadyGone),
        Err(e) => return Err(RemoveError::Io(e)),
    };
    if !meta.file_type().is_dir() {
        return Ok(RemoveMethod::Changed);
    }
    if let Some(root) = scope_root {
        let clean_root = strip_trailing_sep(root);
        if !fs::symlink_metadata(&clean_root).is_ok_and(|m| m.file_type().is_dir()) {
            return Ok(RemoveMethod::Changed);
        }
        let Ok(rel) = clean_cache.strip_prefix(&clean_root) else {
            return Ok(RemoveMethod::Changed);
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() || !parents_real(&clean_root, &rel_str) {
            return Ok(RemoveMethod::Changed);
        }
    }
    if require_tag && !has_cachedir_tag(&clean_cache) {
        return Ok(RemoveMethod::Changed);
    }

    let trash_dir = state_dir.join("trash");
    ensure_real_dir(&trash_dir, "disk/trash")?;
    let slot = unique_path_in(&trash_dir, "")?;
    crate::testhook::pause("before_cache_rename");
    match fs::rename(&clean_cache, &slot) {
        Ok(()) => {
            crate::testhook::failpoint("after_cache_rename");
            after_rename(&slot)?;
            Ok(RemoveMethod::ViaTrash)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(RemoveMethod::AlreadyGone),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            crate::testhook::pause("before_in_place_delete");
            remove_tree_nofollow(&clean_cache)?;
            Ok(RemoveMethod::InPlace)
        }
        Err(e) => Err(RemoveError::Io(e)),
    }
}

fn unique_path_in(dir: &Path, prefix: &str) -> Result<PathBuf, RemoveError> {
    for _ in 0..32 {
        let seq = SLOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("{prefix}{}-{}-{seq}", now(), std::process::id()));
        match fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(e) => return Err(RemoveError::Io(e)),
        }
    }
    Err(RemoveError::UnsafePath("无法分配不冲突的临时槽位".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::CACHEDIR_TAG_SIGNATURE;

    fn tmp_root(tag: &str) -> PathBuf {
        let seq = SLOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aigit-disk-remove-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn remove_cleans_tagged_cache_and_empties_trash_without_touching_preserved() {
        let root = tmp_root("basic");
        let state_dir = root.join("disk");
        let wt = root.join("wt");
        let cache = wt.join("target");
        fs::create_dir_all(cache.join("nested")).unwrap();
        fs::write(cache.join("CACHEDIR.TAG"), CACHEDIR_TAG_SIGNATURE).unwrap();
        fs::write(cache.join("nested/a.bin"), b"payload").unwrap();

        fs::create_dir_all(state_dir.join("preserved/keep-slot")).unwrap();
        fs::write(state_dir.join("preserved/keep-slot/keep.txt"), b"keep").unwrap();
        fs::create_dir_all(state_dir.join("trash/old-trash")).unwrap();
        fs::write(state_dir.join("trash/old-trash/gone.txt"), b"gone").unwrap();

        let ws = DiskWorkspace::open_or_create(&state_dir).unwrap();
        ws.prepare_workspace().unwrap();
        assert_eq!(fs::read_dir(state_dir.join("trash")).unwrap().count(), 0);
        assert_eq!(
            fs::read(state_dir.join("preserved/keep-slot/keep.txt")).unwrap(),
            b"keep"
        );

        let res = remove_cache_in_scope(&state_dir, &cache, Some(&wt), true, remove_tree_nofollow)
            .unwrap();
        assert_eq!(res, RemoveMethod::ViaTrash);
        assert!(!cache.exists());

        // Missing CACHEDIR.TAG when required -> Changed (kept).
        let untagged = wt.join("no-tag");
        fs::create_dir_all(&untagged).unwrap();
        let res2 =
            remove_cache_in_scope(&state_dir, &untagged, Some(&wt), true, remove_tree_nofollow)
                .unwrap();
        assert_eq!(res2, RemoveMethod::Changed);
        assert!(untagged.is_dir());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn remove_and_trash_refuse_symlinks_without_touching_outside() {
        use std::os::unix::fs::symlink;

        let root = tmp_root("symlinks");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"keep").unwrap();

        let state_dir = root.join("disk");
        fs::create_dir_all(&state_dir).unwrap();
        symlink(&outside, state_dir.join("trash")).unwrap();
        assert!(empty_trash(&state_dir.join("trash")).is_err());
        fs::remove_file(state_dir.join("trash")).unwrap();

        let wt = root.join("wt");
        let cache = wt.join("target");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("CACHEDIR.TAG"), CACHEDIR_TAG_SIGNATURE).unwrap();
        symlink(&outside, cache.join("escape")).unwrap();
        let res = remove_cache_in_scope(&state_dir, &cache, Some(&wt), true, remove_tree_nofollow)
            .unwrap();
        assert_eq!(res, RemoveMethod::ViaTrash);
        assert!(!cache.exists());
        assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"keep");

        // Symlinked cache root is refused (Changed).
        let link_cache = wt.join("link-cache");
        symlink(&outside, &link_cache).unwrap();
        let res2 = remove_cache_in_scope(
            &state_dir,
            &link_cache,
            Some(&wt),
            false,
            remove_tree_nofollow,
        )
        .unwrap();
        assert_eq!(res2, RemoveMethod::Changed);
        assert!(remove_cache(&link_cache, &state_dir.join("trash")).is_err());
        assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"keep");

        let _ = fs::remove_dir_all(&root);
    }
}
