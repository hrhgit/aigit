//! 路径落到哪一层。和系统无关。
//!
//! 照穿（`aigit-readfs run`）只有一层：原目录，路径直接拼上去。写时复制（`aigit-readfs cow`）
//! 有两层：下层只读、几个目录共用；上层是这个目录自己的。规则只有三条：
//!
//! - 读：先找上层，再找下层；下层被白名单（见 `whiteouts.rs`）盖住的看不见。
//! - 写、改属性：先把文件（连同它上面的目录）复制到上层，再在上层改（`copy_up.rs`）。
//! - 删：先落盘白名单，再删上层，避免并发读穿透或断电复活下层文件。
//!
//! 目录结构变更与列举在 `ops.rs`；换下层事务在 `swap.rs` / `swap_plan.rs`；
//! `lookup`/`setattr`/`open`/`create`/`readlink`/`mkdir`/`mknod`/`symlink` 均经本模块在
//! `cow.op` 锁内完成，避免与在线 `swap` 或并发清理竞态（M4/S7/C8）。

mod copy_up;
mod ops;
mod swap;
mod swap_plan;

pub use swap::read_record;
pub(crate) use swap::{SwapHooks, read_path_file, write_record};
pub use swap_plan::Swapped;

use crate::whiteouts::Whiteouts;
use copy_up::{copy_up_unlocked, ensure_parent_dir_unlocked, sync_upper_ancestors};
use std::fs::Metadata;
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

pub(crate) struct Cow {
    /// 换下层（`swap.rs`）时在 `op` 写锁内替换；自身带 `RwLock` 供锁外只读观察（如 `current_lower`/`touch_lower`）。
    pub(super) lower: RwLock<LowerSlot>,
    /// 层目录里记着现在用哪个下层的文件（`LOWER`）。
    pub(super) record: PathBuf,
    /// 复制与换下层暂存目录，中途断了启动时恢复或清空。
    pub(super) work: PathBuf,
    pub(super) whiteouts: Whiteouts,
    /// 隔离读（`locate`/`lookup`/`list`/`open`/`readlink`/`setattr`）与结构变更（`copy_up`/`create`/`remove`/`rename`/`link`/`swap`）。
    pub(super) op: RwLock<()>,
    pub(super) next_tmp: AtomicU64,
}

/// 打开已有项的统一放锁规则（供 `open_with` 与 `create_with` 共用，C8）：
/// 普通文件在锁内打开登记（防并发 `swap`）；FIFO/特殊文件先放锁再打开（防阻塞死锁）。
fn open_existing_guarded<G, T, E>(
    guard: G,
    path: &Path,
    is_regular: bool,
    open_fn: impl FnOnce(&Path) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    if !is_regular {
        drop(guard);
    }
    open_fn(path)
}

impl Layers {
    /// 只有一层：照穿到 `root`。
    pub fn single(root: &Path) -> Self {
        Self {
            upper: root.to_path_buf(),
            cow: None,
        }
    }

    /// 唯一的两层初始化入口（合并原 `cow` 与 `cow_result`，保留 `hold_lower` 原始错误，C10）：
    /// 不在此处覆盖 `<layer>/lower`（等 `imp::mount` 成功后再写入）；启动时自动恢复未完成换下层事务（S9）。
    pub fn cow(lower: &Path, layer: &Path) -> crate::Result<Self> {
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

    /// 上层的根（只有一层时就是原目录）。
    pub fn upper_root(&self) -> &Path {
        &self.upper
    }

    pub fn is_cow(&self) -> bool {
        self.cow.is_some()
    }

    /// 实时读取当前生效的下层目录（换下层后立即反映新值，C1）。
    pub fn current_lower(&self) -> Option<PathBuf> {
        self.cow.as_ref().map(|cow| {
            cow.lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .path
                .clone()
        })
    }

    /// 刷新当前下层共享锁的修改时间，供挂载期间定时保活 `last_used`。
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

    /// 在 `cow.op` 读锁内完成 `locate` 与 `nodes.lookup` 绑定，防止并发 `swap` 插在中间（C8）。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn lookup_with<T, E>(
        &self,
        rel: &Path,
        map_io: impl Fn(Error) -> E,
        on_found: impl FnOnce(&Path, &Metadata) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let Some(cow) = &self.cow else {
            let up = self.upper(rel);
            let meta = std::fs::symlink_metadata(&up).map_err(&map_io)?;
            return on_found(&up, &meta);
        };
        let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
        let (path, meta, _) = self.locate_unlocked(cow, rel).map_err(&map_io)?;
        on_found(&path, &meta)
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn copy_up(&self, rel: &Path) -> Result<PathBuf> {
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
        copy_up_unlocked(self, cow, rel, false)
    }

    /// 在 `cow.op` 锁保护下完成按需 `copy_up` 与整段属性修改（C8）：
    /// 换下层拿写锁无法插在 `copy_up` 与 `chmod`/`chown`/`truncate`/`utimens` 之间扔掉上层副本。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn setattr_with<T, E>(
        &self,
        rel: &Path,
        truncate_zero: bool,
        map_io: impl Fn(Error) -> E,
        mutate: impl FnOnce(&Path, bool) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let Some(cow) = &self.cow else {
            return mutate(&self.upper(rel), false);
        };
        {
            let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
            let up = self.upper(rel);
            if std::fs::symlink_metadata(&up).is_ok() {
                return mutate(&up, false);
            }
        }
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let up = self.upper(rel);
        let copied = std::fs::symlink_metadata(&up).is_err();
        let real = copy_up_unlocked(self, cow, rel, truncate_zero).map_err(&map_io)?;
        mutate(&real, copied)
    }

    /// 在 `cow.op` 保护下打开 `rel`（M4/S7/L6/C8）。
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
            return open_existing_guarded(guard, &real, meta.file_type().is_file(), |p| {
                open_fn(p, on_upper, false)
            });
        }
        {
            let guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
            let up = self.upper(rel);
            if let Ok(meta) = std::fs::symlink_metadata(&up) {
                return open_existing_guarded(guard, &up, meta.file_type().is_file(), |p| {
                    open_fn(p, true, false)
                });
            }
        }
        let guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let up = self.upper(rel);
        let copied = std::fs::symlink_metadata(&up).is_err();
        let real = copy_up_unlocked(self, cow, rel, truncate).map_err(&map_io)?;
        let is_reg = std::fs::symlink_metadata(&real).is_ok_and(|m| m.file_type().is_file());
        open_existing_guarded(guard, &real, is_reg, |p| open_fn(p, true, copied))
    }

    /// 在 `cow.op` 写锁保护下执行 `FUSE_CREATE`（M4/S7/L6/C8）：
    /// 打开已有项时与 `open_with` 走同一条放锁路径（已有 FIFO 阻塞前放锁）。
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
        let guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        match self.locate_unlocked(cow, rel) {
            Ok((path, meta, on_upper)) => {
                if excl {
                    return Err(map_io(ErrorKind::AlreadyExists.into()));
                }
                if meta.is_dir() {
                    return Err(map_io(ErrorKind::IsADirectory.into()));
                }
                if !writes {
                    return open_existing_guarded(guard, &path, meta.file_type().is_file(), |p| {
                        open_fn(p, true, on_upper, false)
                    });
                }
                let copied = !on_upper;
                let up = copy_up_unlocked(self, cow, rel, truncate).map_err(&map_io)?;
                let is_reg = std::fs::symlink_metadata(&up).is_ok_and(|m| m.file_type().is_file());
                open_existing_guarded(guard, &up, is_reg, |p| open_fn(p, true, true, copied))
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
}

#[cfg(test)]
mod tests;
