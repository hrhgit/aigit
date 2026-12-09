//! 写时复制上浮（`copy_up`）辅助：
//! - M24：只读下层目录（如 `0555`）复制到上层后，在往里放子文件前临时放开 `u+wx` 并在结束后恢复；
//!   所有临时文件由 RAII 守卫兜底清理，失败绝不泄漏 `work/copy-*`；
//! - L6：`O_TRUNC` 打开下层普通文件时直接建空上层文件并继承权限/时间，不整文件拷贝；
//! - M20：提供上层父目录链 `fsync`，供首次显式 `fsync(fd)` 持久化新建目录项。

use super::{Cow, Layers};
use crate::imp;
use std::fs::{File, FileTimes, Metadata};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// 临时路径守卫：改名成功前发生任何错误自动清理 `work/copy-*`。
struct TempGuard(Option<PathBuf>);

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir_all(p);
            } else {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// 临时放开只读父目录的属主写执行位（`u+wx`），`Drop` 时恢复原权限（M24）。
pub(super) struct WritableDirGuard {
    dir: PathBuf,
    orig_mode: Option<u32>,
}

impl WritableDirGuard {
    pub(super) fn enter(dir: &Path) -> Result<Self> {
        let meta = std::fs::symlink_metadata(dir)?;
        let mode = imp::file_mode(&meta);
        let orig_mode = if mode & 0o300 != 0o300 {
            imp::set_mode(dir, mode | 0o300)?;
            Some(mode)
        } else {
            None
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            orig_mode,
        })
    }
}

impl Drop for WritableDirGuard {
    fn drop(&mut self) {
        if let Some(orig) = self.orig_mode {
            let _ = imp::set_mode(&self.dir, orig);
        }
    }
}

/// 把 `rel` 复制到上层；`truncate` 为真且下层是普通文件时只建 0 字节空文件并继承权限（L6）。
pub(super) fn copy_up_unlocked(
    layers: &Layers,
    cow: &Cow,
    rel: &Path,
    truncate: bool,
) -> Result<PathBuf> {
    let up = layers.upper(rel);
    if std::fs::symlink_metadata(&up).is_ok() {
        return Ok(up);
    }
    let (low, meta) = layers.lower_unlocked(cow, rel).ok_or(ErrorKind::NotFound)?;
    if let Some(parent) = rel.parent()
        && !parent.as_os_str().is_empty()
    {
        copy_up_unlocked(layers, cow, parent, false)?;
    }
    let tmp = cow.work.join(format!(
        "copy-{}",
        cow.next_tmp.fetch_add(1, Ordering::Relaxed)
    ));
    let mut temp_guard = TempGuard::new(tmp.clone());
    let kind = meta.file_type();
    if kind.is_dir() {
        std::fs::create_dir(&tmp)?;
    } else if kind.is_symlink() {
        imp::symlink(&std::fs::read_link(&low)?, &tmp)?;
    } else if kind.is_file() {
        if truncate {
            File::create(&tmp)?;
            std::fs::set_permissions(&tmp, meta.permissions())?;
        } else {
            std::fs::copy(&low, &tmp)?;
        }
        set_times(&tmp, &meta)?;
    } else {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("{}：只复制得了文件、目录和符号链接", low.display()),
        ));
    }
    // 父目录若从只读下层目录（如 0555）复制上来，先临时放开 u+wx 再改名进去并恢复（M24）。
    let _dir_guard = up.parent().map(WritableDirGuard::enter).transpose()?;
    std::fs::rename(&tmp, &up)?;
    temp_guard.disarm();
    // 目录跨父目录改名（`work/` -> `tree/`）会更新其 `..` 项，Linux 要求源目录可写，
    // 因此先改名到位，再恢复下层时间戳与只读权限位（M24）。
    if kind.is_dir() {
        set_times(&up, &meta)?;
        std::fs::set_permissions(&up, meta.permissions())?;
    }
    Ok(up)
}

/// `rel` 连同下面的全部复制到上层（改名之前）。调用方需已持有 `cow.op` 写锁。
pub(super) fn copy_up_tree_unlocked(layers: &Layers, cow: &Cow, rel: &Path) -> Result<()> {
    let up = copy_up_unlocked(layers, cow, rel, false)?;
    if std::fs::symlink_metadata(&up)?.is_dir() {
        for entry in layers.list_unlocked(cow, rel)? {
            copy_up_tree_unlocked(layers, cow, &rel.join(entry.file_name()))?;
        }
    }
    Ok(())
}

pub(super) fn ensure_parent_dir_unlocked(layers: &Layers, cow: &Cow, rel: &Path) -> Result<()> {
    if let Some(parent) = rel.parent()
        && !parent.as_os_str().is_empty()
    {
        let (_, pmeta, _) = layers.locate_unlocked(cow, parent)?;
        if !pmeta.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        copy_up_unlocked(layers, cow, parent, false)?;
    }
    Ok(())
}

/// 同步上层中 `rel` 的所有父目录链直至 `tree/` 根（供首次 `fsync(fd)` 持久化新建目录项，M20）。
pub(super) fn sync_upper_ancestors(upper_root: &Path, rel: &Path) {
    let mut cur = rel.parent();
    while let Some(dir) = cur {
        let p = if dir.as_os_str().is_empty() {
            upper_root.to_path_buf()
        } else {
            upper_root.join(dir)
        };
        let _ = aigit_plugin_kit::fsutil::sync_dir(&p);
        if dir.as_os_str().is_empty() {
            break;
        }
        cur = dir.parent();
    }
}

/// 复制上来的保留原来的修改时间：构建工具靠它判断要不要重编。
fn set_times(path: &Path, meta: &Metadata) -> Result<()> {
    let mut times = FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = meta.accessed() {
        times = times.set_accessed(t);
    }
    File::open(path)?.set_times(times)
}
