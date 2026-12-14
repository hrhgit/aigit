//! 已钉住 `disk/` 状态目录句柄、`lock` 排他锁、`staging/` 遗留保全与 `trash/` 安全清空。

use super::tree::empty_dir_contents_pinned;
use crate::now;
use crate::prune_guard::strip_trailing_sep;
use aigit_plugin_kit::fsutil::FileLock;
use aigit_plugin_kit::platform::{DirFd, EntryType, FileIdentity, is_symlink_or_not_dir_error};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) static SLOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// 删除与工作目录状态管理中的错误分类：`UnsafePath` 表示关键目录或条目为软链接/非预期类型，必须中止。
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

pub(crate) fn classify_dir_err(err: io::Error, what: &str) -> RemoveError {
    if is_symlink_or_not_dir_error(&err) {
        RemoveError::UnsafePath(format!("{what} 不是真实目录（可能是软链接）：{err}"))
    } else {
        RemoveError::Io(err)
    }
}

/// 已从 `/` 逐段无跟随打开并钉住的 `<数据目录>/disk` 工作目录句柄。
pub(crate) struct PinnedDisk {
    pub fd: DirFd,
    pub path: PathBuf,
    pub ids: Vec<FileIdentity>,
}

impl PinnedDisk {
    /// 逐段打开或 `mkdirat` 创建 `state_dir`，拒绝沿途任何符号链接。
    pub(crate) fn open_or_create(state_dir: &Path) -> Result<Self, RemoveError> {
        let clean = strip_trailing_sep(state_dir);
        let (fd, ids) = DirFd::ensure_absolute(&clean)
            .map_err(|e| classify_dir_err(e, &clean.display().to_string()))?;
        Ok(Self {
            fd,
            path: clean,
            ids,
        })
    }

    /// 逐段打开已存在的 `state_dir`（不存在时返回 `Ok(None)`，绝不创建目录或跟随符号链接）。
    pub(crate) fn open_existing(state_dir: &Path) -> Result<Option<Self>, RemoveError> {
        let clean = strip_trailing_sep(state_dir);
        match DirFd::open_absolute(&clean) {
            Ok((fd, ids)) => Ok(Some(Self {
                fd,
                path: clean,
                ids,
            })),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(classify_dir_err(e, &clean.display().to_string())),
        }
    }

    /// 核实 `state_dir` 路径从 `/` 重新打开后仍落到同一条真实目录链。
    pub(crate) fn matches_path_now(&self) -> bool {
        DirFd::open_absolute(&self.path).is_ok_and(|(_, ids)| ids == self.ids)
    }

    /// 相对已钉住的 `disk/` 句柄拿 `lock` 排他锁（绝不经路径打开）。
    pub(crate) fn try_lock(&self) -> Result<Option<FileLock>, RemoveError> {
        self.fd.try_lock_file(OsStr::new("lock")).map_err(|e| {
            if e.kind() == ErrorKind::IsADirectory {
                RemoveError::UnsafePath(format!("disk/lock 不是普通文件：{e}"))
            } else {
                classify_dir_err(e, "disk/lock")
            }
        })
    }

    /// 持锁开头整理 `disk/`：`staging/` 与 `quarantine/` 全部遗留/未知项转入持久 `preserved/`，
    /// `trash/` 经 `DirFd` 安全清空，并核实 `preserved/` 与 `state.json` 不含软链接。
    pub(crate) fn prepare_workspace(&self) -> Result<(), RemoveError> {
        if !self.matches_path_now() {
            return Err(RemoveError::UnsafePath(format!(
                "disk 状态目录链已变化：{}",
                self.path.display()
            )));
        }
        recover_staging(&self.fd)?;
        recover_quarantine(&self.fd)?;
        empty_trash_pinned(&self.fd)?;
        check_optional_real_dir(&self.fd, OsStr::new("prune-stage"), "disk/prune-stage")?;
        check_optional_real_dir(&self.fd, OsStr::new("preserved"), "disk/preserved")?;
        check_optional_regular_file(&self.fd, OsStr::new("state.json"), "disk/state.json")?;
        Ok(())
    }
}

fn check_optional_real_dir(parent: &DirFd, name: &OsStr, label: &str) -> Result<(), RemoveError> {
    match parent.open_dir(name) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(classify_dir_err(e, label)),
    }
}

fn check_optional_regular_file(
    parent: &DirFd,
    name: &OsStr,
    label: &str,
) -> Result<(), RemoveError> {
    match parent.stat_entry(name) {
        Ok(st) if st.kind == EntryType::File => Ok(()),
        Ok(_) => Err(RemoveError::UnsafePath(format!(
            "{label} 不是普通文件（可能是软链接或目录）"
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RemoveError::Io(e)),
    }
}

/// 将 `staging/` 中的全部中断遗留或未知条目经 `rename_noreplace` 移入持久 `preserved/`（绝不删除）。
fn recover_staging(disk_fd: &DirFd) -> Result<(), RemoveError> {
    let staging_fd = match disk_fd.open_dir(OsStr::new("staging")) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(classify_dir_err(e, "disk/staging")),
    };
    let mut entries = staging_fd.read_entries().map_err(RemoveError::Io)?;
    entries.sort();
    if entries.is_empty() {
        return Ok(());
    }
    let preserved_fd = disk_fd
        .ensure_dir(OsStr::new("preserved"))
        .map_err(|e| classify_dir_err(e, "disk/preserved"))?;
    for entry in entries {
        let dst = unique_slot_in(&preserved_fd, "interrupted-")?;
        match staging_fd.rename_noreplace(&entry, &preserved_fd, &dst) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(RemoveError::Io(e)),
        }
    }
    Ok(())
}

/// 将 `quarantine/` 中进程中断留下的隔离槽位或未知项迁入持久 `preserved/`（绝不自动清空）。
/// 仅能以 `AT_REMOVEDIR` 原子移除的真正空容器目录才会移除，其余一律保全。
fn recover_quarantine(disk_fd: &DirFd) -> Result<(), RemoveError> {
    let quarantine_fd = match disk_fd.open_dir(OsStr::new("quarantine")) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(classify_dir_err(e, "disk/quarantine")),
    };
    let mut entries = quarantine_fd.read_entries().map_err(RemoveError::Io)?;
    entries.sort();
    if entries.is_empty() {
        return Ok(());
    }
    let mut preserved_fd: Option<DirFd> = None;
    for entry in entries {
        match quarantine_fd.unlink_dir(&entry) {
            Ok(()) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => {}
        }
        let target_fd = match &preserved_fd {
            Some(fd) => fd,
            None => {
                let fd = disk_fd
                    .ensure_dir(OsStr::new("preserved"))
                    .map_err(|e| classify_dir_err(e, "disk/preserved"))?;
                preserved_fd.insert(fd)
            }
        };
        let dst = unique_slot_in(target_fd, "quarantined-")?;
        match quarantine_fd.rename_noreplace(&entry, target_fd, &dst) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(RemoveError::Io(e)),
        }
    }
    Ok(())
}

/// 相对已钉住的 `disk/` 句柄安全清空 `trash/`；遇到软链接或挂载点立即返回错误，绝不静默吞掉。
fn empty_trash_pinned(disk_fd: &DirFd) -> Result<(), RemoveError> {
    let trash_fd = match disk_fd.open_dir(OsStr::new("trash")) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(classify_dir_err(e, "disk/trash")),
    };
    empty_dir_contents_pinned(&trash_fd)
}

/// 安全清空 `trash_dir`：必须从 `/` 无跟随打开为真实目录，遇软链接、非目录或跨文件系统挂载立即返回错误。
pub fn empty_trash(trash_dir: &Path) -> io::Result<()> {
    let clean = strip_trailing_sep(trash_dir);
    let trash_fd = match DirFd::open_absolute(&clean) {
        Ok((fd, _)) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(parent) = clean.parent() {
                match DirFd::open_absolute(parent) {
                    Ok(_) => return Ok(()),
                    Err(pe) if pe.kind() == ErrorKind::NotFound => return Ok(()),
                    Err(pe) => {
                        return Err(classify_dir_err(pe, &parent.display().to_string()).into_io());
                    }
                }
            }
            return Ok(());
        }
        Err(e) => return Err(classify_dir_err(e, &clean.display().to_string()).into_io()),
    };
    empty_dir_contents_pinned(&trash_fd).map_err(RemoveError::into_io)
}

pub(crate) fn unique_slot_in(dir: &DirFd, prefix: &str) -> Result<OsString, RemoveError> {
    for _ in 0..32 {
        let seq = SLOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = OsString::from(format!("{prefix}{}-{}-{seq}", now(), std::process::id()));
        match dir.stat_entry(&name) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(name),
            Ok(_) => continue,
            Err(e) => return Err(RemoveError::Io(e)),
        }
    }
    Err(RemoveError::UnsafePath("无法分配不冲突的临时槽位".into()))
}
