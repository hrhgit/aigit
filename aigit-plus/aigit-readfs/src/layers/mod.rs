//! 路径落到哪一层。和系统无关。
//!
//! 照穿（`aigit-readfs run`）只有一层：原目录，路径直接拼上去。写时复制（`aigit-readfs cow`）
//! 有两层：下层只读、几个目录共用；上层是这个目录自己的。规则只有三条：
//!
//! - 读：先找上层，再找下层；下层被白名单（见 `whiteouts.rs`）盖住的看不见。
//! - 写、改属性：先把文件（连同它上面的目录）复制到上层，再在上层改（`copy_up.rs`）。
//! - 删：先落盘白名单，再删上层，避免并发读穿透或断电复活下层文件。
//!
//! 换下层事务在 `swap.rs` / `swap_plan.rs`；`open`/`create`/`readlink`/`mkdir`/`mknod`/`symlink`
//! 均经本模块在 `cow.op` 锁内完成，避免与在线 `swap` 或并发清理竞态（M4/S7）。

mod copy_up;
mod swap;
mod swap_plan;

pub use swap::read_record;
pub(crate) use swap::{SwapHooks, read_path_file, write_record};
pub use swap_plan::Swapped;

use crate::whiteouts::Whiteouts;
use copy_up::{
    copy_up_tree_unlocked, copy_up_unlocked, ensure_parent_dir_unlocked, sync_upper_ancestors,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{DirEntry, Metadata};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::AtomicU64;

/// 层目录里放什么：上层的文件、复制时的临时文件、白名单、换下层提交点。
pub const TREE: &str = "tree";
pub const WORK: &str = "work";
pub const WHITEOUTS: &str = "whiteouts";
/// 现在用哪个下层（绝对路径，一行）。挂载成功和换下层时写。
pub const LOWER: &str = "lower";
/// 换下层两阶段事务的提交点文件（崩溃后重挂前滚自愈）。
pub(crate) const SWAP_PENDING: &str = "swap.pending";

pub struct Layers {
    pub(super) upper: PathBuf,
    pub(super) cow: Option<Cow>,
}

/// 当前下层的路径和它的共享锁（防并发 `cow prune` 误删）；挂上、换入、换走或卸载时刷新锁文件时间。
pub(super) struct LowerSlot {
    pub(super) path: PathBuf,
    pub(super) lock: Option<aigit_plugin_kit::fsutil::FileLock>,
}

impl Drop for LowerSlot {
    fn drop(&mut self) {
        if let Some(lock) = &self.lock {
            let _ = lock.touch();
        }
    }
}

pub(super) fn lower_lock_io_error(err: crate::Error) -> Error {
    let kind = if err.message.contains("Permission denied") || err.message.contains("权限") {
        ErrorKind::PermissionDenied
    } else if err.message.contains("不存在") || err.message.contains("已被清理") {
        ErrorKind::NotFound
    } else {
        ErrorKind::Other
    };
    Error::new(kind, err.message)
}

pub(crate) struct Cow {
    /// 换下层（`swap.rs`）时整个换掉；读它要先拿着 `op`，换它要拿着 `op` 的写锁。
    pub(super) lower: RwLock<LowerSlot>,
    /// 层目录里记着现在用哪个下层的文件（`LOWER`）。
    pub(super) record: PathBuf,
    /// 复制与换下层暂存目录，中途断了启动时恢复或清空。
    pub(super) work: PathBuf,
    pub(super) whiteouts: Whiteouts,
    /// 隔离读（`locate`/`list`/`open`/`readlink`）与结构变更（`copy_up`/`create`/`remove`/`rename`/`link`/`swap`）。
    pub(super) op: RwLock<()>,
    pub(super) next_tmp: AtomicU64,
}

impl Layers {
    /// 只有一层：照穿到 `root`。
    pub fn single(root: &Path) -> Self {
        Self {
            upper: root.to_path_buf(),
            cow: None,
        }
    }

    /// 同 [`Self::cow`]，但保留 `hold_lower` 原始错误码与下层路径上下文（L2）。
    pub fn cow_result(lower: &Path, layer: &Path) -> crate::Result<Self> {
        let upper = layer.join(TREE);
        let work = layer.join(WORK);
        std::fs::create_dir_all(&upper).map_err(|e| crate::slots::io_error(&upper, e))?;
        std::fs::create_dir_all(&work).map_err(|e| crate::slots::io_error(&work, e))?;
        let whiteouts = Whiteouts::load(&layer.join(WHITEOUTS))
            .map_err(|e| crate::slots::io_error(layer, e))?;
        swap::recover_on_load(layer, &upper, &work, &whiteouts)
            .map_err(|e| crate::slots::io_error(layer, e))?;

        let lower_lock = crate::lower::hold_lower(lower)?;
        if let Some(lock) = &lower_lock {
            let _ = lock.touch();
        }
        Ok(Self {
            upper,
            cow: Some(Cow {
                lower: RwLock::new(LowerSlot {
                    path: lower.to_path_buf(),
                    lock: lower_lock,
                }),
                record: layer.join(LOWER),
                work,
                whiteouts,
                op: RwLock::new(()),
                next_tmp: AtomicU64::new(0),
            }),
        })
    }

    /// 两层：下层 `lower`，上层和白名单在层目录 `layer` 里（没有就建）。
    /// 不在此处覆盖 `<layer>/lower`（M21：等 `imp::mount` 成功后再由 [`persist_lower`] 写入）；
    /// 启动时自动前滚或回滚上次换下层中途崩溃留下的事务（S9）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn cow(lower: &Path, layer: &Path) -> Result<Self> {
        let upper = layer.join(TREE);
        let work = layer.join(WORK);
        std::fs::create_dir_all(&upper)?;
        std::fs::create_dir_all(&work)?;
        let whiteouts = Whiteouts::load(&layer.join(WHITEOUTS))?;
        swap::recover_on_load(layer, &upper, &work, &whiteouts)?;

        let lower_lock = crate::lower::hold_lower(lower).map_err(lower_lock_io_error)?;
        if let Some(lock) = &lower_lock {
            let _ = lock.touch();
        }
        Ok(Self {
            upper,
            cow: Some(Cow {
                lower: RwLock::new(LowerSlot {
                    path: lower.to_path_buf(),
                    lock: lower_lock,
                }),
                record: layer.join(LOWER),
                work,
                whiteouts,
                op: RwLock::new(()),
                next_tmp: AtomicU64::new(0),
            }),
        })
    }

    /// 上层的根（只有一层时就是原目录）。
    pub fn upper_root(&self) -> &Path {
        &self.upper
    }

    pub fn is_cow(&self) -> bool {
        self.cow.is_some()
    }

    /// 刷新当前下层共享锁的修改时间，供挂载期间定期保活 `last_used`。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn touch_lower(&self) {
        if let Some(cow) = &self.cow
            && let Some(lock) = &cow.lower.read().unwrap_or_else(|e| e.into_inner()).lock
        {
            let _ = lock.touch();
        }
    }

    /// 同步上层中 `rel` 的父目录链（首次 `fsync(fd)` 时用，M20）。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn sync_upper_parents(&self, rel: &Path) {
        if self.cow.is_some() {
            sync_upper_ancestors(&self.upper, rel);
        }
    }

    pub(super) fn upper(&self, rel: &Path) -> PathBuf {
        self.upper.join(rel)
    }

    /// 下层在 `rel` 的路径，没被白名单盖住、确实有东西时才给。调用方需已持有 `cow.op` 锁。
    pub(super) fn lower_unlocked(&self, cow: &Cow, rel: &Path) -> Option<(PathBuf, Metadata)> {
        if cow.whiteouts.covers(rel) {
            return None;
        }
        let p = cow
            .lower
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .path
            .join(rel);
        let meta = std::fs::symlink_metadata(&p).ok()?;
        Some((p, meta))
    }

    /// 读的时候 `rel` 在哪里：先上层，再下层；第三项表示是否落在上层（单层恒为 `true`）。
    pub fn locate_with_layer(&self, rel: &Path) -> Result<(PathBuf, Metadata, bool)> {
        let Some(cow) = &self.cow else {
            let up = self.upper(rel);
            let meta = std::fs::symlink_metadata(&up)?;
            return Ok((up, meta, true));
        };
        let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
        self.locate_unlocked(cow, rel)
    }

    /// 读的时候 `rel` 在哪里：先上层，再下层。
    pub fn locate(&self, rel: &Path) -> Result<(PathBuf, Metadata)> {
        let (path, meta, _) = self.locate_with_layer(rel)?;
        Ok((path, meta))
    }

    pub(crate) fn locate_unlocked(
        &self,
        cow: &Cow,
        rel: &Path,
    ) -> Result<(PathBuf, Metadata, bool)> {
        let up = self.upper(rel);
        match std::fs::symlink_metadata(&up) {
            Ok(meta) => Ok((up, meta, true)),
            // 仅 NotFound 才落到下层；若上层祖先已是普通文件（NotADirectory），绝不能穿透到下层同名目录。
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            Err(e) => self
                .lower_unlocked(cow, rel)
                .map(|(p, m)| (p, m, false))
                .ok_or(e),
        }
    }

    /// 在 `cow.op` 读锁保护下读符号链接目标，防止与在线 `swap` / `prune --expire 0` 竞态（M4）。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn read_link(&self, rel: &Path) -> Result<PathBuf> {
        let Some(cow) = &self.cow else {
            return std::fs::read_link(self.upper(rel));
        };
        let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
        let (path, _, _) = self.locate_unlocked(cow, rel)?;
        std::fs::read_link(path)
    }

    /// 要改 `rel`：保证它在上层，返回上层的路径。不存在时报不存在。
    pub fn copy_up(&self, rel: &Path) -> Result<PathBuf> {
        self.copy_up_mode(rel, false)
    }

    /// `truncate(0)` 时若文件仅在下层，直接在上层建空文件不整文件拷贝（L6）。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn copy_up_truncated(&self, rel: &Path) -> Result<PathBuf> {
        self.copy_up_mode(rel, true)
    }

    fn copy_up_mode(&self, rel: &Path, truncate: bool) -> Result<PathBuf> {
        let Some(cow) = &self.cow else {
            return Ok(self.upper(rel));
        };
        {
            let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
            let up = self.upper(rel);
            if std::fs::symlink_metadata(&up).is_ok() {
                return Ok(up);
            }
        }
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        copy_up_unlocked(self, cow, rel, truncate)
    }

    /// 在 `cow.op` 保护下打开 `rel`（M4/S7/L6）：
    /// - 普通文件在锁内执行 `open_fn`（打开 OS 句柄并登记进 `Fs::files`），消除与 `swap`/`prune` 的窗口；
    /// - 管道/特殊文件先放锁再打开，避免 FIFO 阻塞导致死锁。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn open_with<T, E>(
        &self,
        rel: &Path,
        writes: bool,
        truncate: bool,
        map_io: impl Fn(Error) -> E,
        open_fn: impl FnOnce(&Path, bool, bool) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let Some(cow) = &self.cow else {
            return open_fn(&self.upper(rel), true, false);
        };
        if !writes {
            let guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
            let (real, meta, on_upper) = self.locate_unlocked(cow, rel).map_err(&map_io)?;
            if !meta.file_type().is_file() {
                drop(guard);
            }
            return open_fn(&real, on_upper, false);
        }
        {
            let guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
            let up = self.upper(rel);
            if let Ok(meta) = std::fs::symlink_metadata(&up) {
                if !meta.file_type().is_file() {
                    drop(guard);
                }
                return open_fn(&up, true, false);
            }
        }
        let guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let up = self.upper(rel);
        let copied = std::fs::symlink_metadata(&up).is_err();
        let real = copy_up_unlocked(self, cow, rel, truncate).map_err(&map_io)?;
        let is_reg = std::fs::symlink_metadata(&real).is_ok_and(|m| m.file_type().is_file());
        if !is_reg {
            drop(guard);
        }
        open_fn(&real, true, copied)
    }

    /// 在 `cow.op` 写锁保护下执行 `FUSE_CREATE`（M4/S7/L6）：校验 `O_EXCL`、按需复制并打开登记，
    /// 防止并发 `swap` 绕过 `O_EXCL` 或在建好后、登记前删掉上层副本。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn create_with<T, E>(
        &self,
        rel: &Path,
        excl: bool,
        writes: bool,
        truncate: bool,
        map_io: impl Fn(Error) -> E,
        open_fn: impl FnOnce(&Path, bool, bool, bool) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let Some(cow) = &self.cow else {
            let up = self.upper(rel);
            let existed = std::fs::symlink_metadata(&up).is_ok();
            return open_fn(&up, existed, true, !existed);
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        match self.locate_unlocked(cow, rel) {
            Ok((path, meta, on_upper)) => {
                if excl {
                    return Err(map_io(ErrorKind::AlreadyExists.into()));
                }
                if meta.is_dir() {
                    return Err(map_io(ErrorKind::IsADirectory.into()));
                }
                if !writes {
                    return open_fn(&path, true, on_upper, false);
                }
                let copied = !on_upper;
                let up = copy_up_unlocked(self, cow, rel, truncate).map_err(&map_io)?;
                open_fn(&up, true, true, copied)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                ensure_parent_dir_unlocked(self, cow, rel).map_err(&map_io)?;
                open_fn(&self.upper(rel), false, true, true)
            }
            Err(e) => Err(map_io(e)),
        }
    }

    /// 在 `cow.op` 写锁保护下执行 `mkdir`/`mknod`/`symlink`（M4）。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn create_entry<E>(
        &self,
        rel: &Path,
        map_io: impl Fn(Error) -> E,
        do_create: impl FnOnce(&Path) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let Some(cow) = &self.cow else {
            return do_create(&self.upper(rel));
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        if self.locate_unlocked(cow, rel).is_ok() {
            return Err(map_io(ErrorKind::AlreadyExists.into()));
        }
        ensure_parent_dir_unlocked(self, cow, rel).map_err(&map_io)?;
        do_create(&self.upper(rel))
    }

    /// 为单测保留的 `prepare_create`（纯状态校验版）。
    #[cfg(test)]
    pub fn prepare_create(
        &self,
        rel: &Path,
        excl: bool,
        writes: bool,
    ) -> Result<(PathBuf, bool, bool)> {
        self.create_with(
            rel,
            excl,
            writes,
            false,
            |e| e,
            |p, existed, on_upper, _| Ok((p.to_path_buf(), existed, on_upper)),
        )
    }

    /// 删文件（或符号链接等不是目录的）。
    pub fn remove_file(&self, rel: &Path) -> Result<()> {
        self.remove(rel, false)
    }

    /// 删空目录：合起来看不空就报不空。
    pub fn remove_dir(&self, rel: &Path) -> Result<()> {
        self.remove(rel, true)
    }

    fn remove(&self, rel: &Path, dir: bool) -> Result<()> {
        let up = self.upper(rel);
        let rm = |p: &Path| {
            if dir {
                std::fs::remove_dir(p)
            } else {
                std::fs::remove_file(p)
            }
        };
        let Some(cow) = &self.cow else {
            return rm(&up);
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let (_, meta, _) = self.locate_unlocked(cow, rel)?;
        if dir && !meta.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        if !dir && meta.is_dir() {
            return Err(ErrorKind::IsADirectory.into());
        }
        if dir && !self.list_unlocked(cow, rel)?.is_empty() {
            return Err(ErrorKind::DirectoryNotEmpty.into());
        }
        if self.lower_unlocked(cow, rel).is_some() {
            cow.whiteouts.add(rel)?;
        }
        match rm(&up) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 执行改名或对调（`RENAME_EXCHANGE`）。
    pub fn rename(
        &self,
        from: &Path,
        to: &Path,
        noreplace: bool,
        exchange: bool,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let Some(cow) = &self.cow else {
            do_rename(&self.upper(from), &self.upper(to))?;
            return Ok(from != to);
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        if exchange {
            self.exchange_cow(cow, from, to, do_rename)
        } else {
            self.rename_cow(cow, from, to, noreplace, do_rename)
        }
    }

    fn rename_cow(
        &self,
        cow: &Cow,
        from: &Path,
        to: &Path,
        noreplace: bool,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let (_, from_meta, _) = self.locate_unlocked(cow, from)?;
        if from == to {
            return Ok(false);
        }
        if to.starts_with(from) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            let (_, pmeta, _) = self.locate_unlocked(cow, parent)?;
            if !pmeta.is_dir() {
                return Err(ErrorKind::NotADirectory.into());
            }
        }
        let to_is_dir = match self.locate_unlocked(cow, to) {
            Ok((_, to_meta, _)) => {
                if noreplace {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                if from_meta.is_dir() && !to_meta.is_dir() {
                    return Err(ErrorKind::NotADirectory.into());
                }
                if !from_meta.is_dir() && to_meta.is_dir() {
                    return Err(ErrorKind::IsADirectory.into());
                }
                if from_meta.is_dir() && !self.list_unlocked(cow, to)?.is_empty() {
                    return Err(ErrorKind::DirectoryNotEmpty.into());
                }
                to_meta.is_dir()
            }
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };

        copy_up_tree_unlocked(self, cow, from)?;
        if to_is_dir {
            copy_up_unlocked(self, cow, to, false)?;
        } else {
            ensure_parent_dir_unlocked(self, cow, to)?;
        }

        let mut need = Vec::new();
        if self.lower_unlocked(cow, from).is_some() {
            need.push(from);
        }
        if to_is_dir && self.lower_unlocked(cow, to).is_some() {
            need.push(to);
        }
        cow.whiteouts.add_many(&need)?;

        do_rename(&self.upper(from), &self.upper(to))?;
        Ok(true)
    }

    fn exchange_cow(
        &self,
        cow: &Cow,
        a: &Path,
        b: &Path,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let _ = self.locate_unlocked(cow, a)?;
        let _ = self.locate_unlocked(cow, b)?;
        if a == b {
            return Ok(false);
        }
        if a.starts_with(b) || b.starts_with(a) {
            return Err(ErrorKind::InvalidInput.into());
        }
        copy_up_tree_unlocked(self, cow, a)?;
        copy_up_tree_unlocked(self, cow, b)?;

        let mut need = Vec::new();
        for rel in [a, b] {
            if self
                .lower_unlocked(cow, rel)
                .is_some_and(|(_, m)| m.is_dir())
            {
                need.push(rel);
            }
        }
        cow.whiteouts.add_many(&need)?;

        do_rename(&self.upper(a), &self.upper(b))?;
        Ok(true)
    }

    /// 建硬链接：校验源与目标后复制源并建链，避免失败污染上层。
    pub fn link(
        &self,
        from: &Path,
        to: &Path,
        do_link: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<()> {
        let Some(cow) = &self.cow else {
            return do_link(&self.upper(from), &self.upper(to));
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let (_, from_meta, _) = self.locate_unlocked(cow, from)?;
        if from_meta.is_dir() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if self.locate_unlocked(cow, to).is_ok() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        ensure_parent_dir_unlocked(self, cow, to)?;
        let from_up = copy_up_unlocked(self, cow, from, false)?;
        do_link(&from_up, &self.upper(to))
    }

    fn in_upper(&self, rel: &Path) -> bool {
        std::fs::symlink_metadata(self.upper(rel)).is_ok()
    }

    /// 目录里有什么：上层的，加上下层里上层没有、也没被白名单盖住的。
    pub fn list(&self, rel: &Path) -> Result<Vec<DirEntry>> {
        let Some(cow) = &self.cow else {
            return std::fs::read_dir(self.upper(rel))?.collect();
        };
        let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
        self.list_unlocked(cow, rel)
    }

    pub(super) fn list_unlocked(&self, cow: &Cow, rel: &Path) -> Result<Vec<DirEntry>> {
        let mut out: Vec<DirEntry> = match std::fs::read_dir(self.upper(rel)) {
            Ok(entries) => entries.collect::<Result<_>>()?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let upper_count = out.len();
        if let Some((low, meta)) = self.lower_unlocked(cow, rel)
            && meta.is_dir()
        {
            let upper_names: Option<HashSet<OsString>> =
                (upper_count > 16).then(|| out.iter().map(|e| e.file_name()).collect());
            for entry in std::fs::read_dir(low)? {
                let entry = entry?;
                let name = entry.file_name();
                let shadowed = match &upper_names {
                    Some(set) => set.contains(&name),
                    None => out[..upper_count].iter().any(|e| e.file_name() == name),
                };
                if !shadowed && !cow.whiteouts.covers(&rel.join(&name)) {
                    out.push(entry);
                }
            }
        } else if upper_count == 0 && !self.in_upper(rel) {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
