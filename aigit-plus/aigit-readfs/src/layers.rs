//! 路径落到哪一层。和系统无关。
//!
//! 照穿（`aigit-readfs run`）只有一层：原目录，路径直接拼上去。写时复制（`aigit-readfs cow`）
//! 有两层：下层只读、几个目录共用；上层是这个目录自己的。规则只有三条：
//!
//! - 读：先找上层，再找下层；下层被白名单（见 `whiteouts.rs`）盖住的看不见。
//! - 写、改属性：先把文件（连同它上面的目录）复制到上层，再在上层改。
//! - 删：先落盘白名单，再删上层，避免并发读穿透或断电复活下层文件。
//!
//! 改名先校验全部前置条件再把要搬的整个复制到上层；写并落盘白名单后再在上层执行改名，
//! 断电或并发读都不会把下层旧内容混进目标目录或让源复活。

mod swap;

pub use swap::{Swapped, read_record};
pub(crate) use swap::{read_path_file, write_record};

use crate::whiteouts::Whiteouts;
use std::fs::{DirEntry, FileTimes, Metadata};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// 层目录里放什么：上层的文件、复制时的临时文件、白名单。
pub const TREE: &str = "tree";
pub const WORK: &str = "work";
pub const WHITEOUTS: &str = "whiteouts";
/// 现在用哪个下层（绝对路径，一行）。挂上和换下层时写。
pub const LOWER: &str = "lower";

pub struct Layers {
    upper: PathBuf,
    cow: Option<Cow>,
}

/// 当前下层的路径和它的共享锁（防并发 `cow prune` 误删）；挂上、换入、换走或卸载时刷新锁文件时间再放锁。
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

struct Cow {
    /// 换下层（`swap.rs`）时整个换掉；读它要先拿着 `op`，换它要拿着 `op` 的写锁。
    lower: RwLock<LowerSlot>,
    /// 层目录里记着现在用哪个下层的文件（`LOWER`）。
    record: PathBuf,
    /// 复制先写到这里，写完再改名进上层，中途断了上层不会留下半个文件。
    work: PathBuf,
    whiteouts: Whiteouts,
    /// 隔离读（`locate`/`list`）与写时复制结构变更（`copy_up`/`create`/`remove`/`rename`/`link`），
    /// 避免多线程 FUSE 下并发读穿透复活下层文件，同时串行化复制避免后写覆盖先写。
    op: RwLock<()>,
    next_tmp: AtomicU64,
}

impl Layers {
    /// 只有一层：照穿到 `root`。
    pub fn single(root: &Path) -> Self {
        Self {
            upper: root.to_path_buf(),
            cow: None,
        }
    }

    /// 两层：下层 `lower`，上层和白名单在层目录 `layer` 里（没有就建）。
    pub fn cow(lower: &Path, layer: &Path) -> Result<Self> {
        let lower_lock = crate::lower::hold_lower(lower).map_err(lower_lock_io_error)?;
        if let Some(lock) = &lower_lock {
            let _ = lock.touch();
        }
        let upper = layer.join(TREE);
        let work = layer.join(WORK);
        std::fs::create_dir_all(&upper)?;
        // 上次中途断掉留下的临时文件没用了。
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        swap::write_record(&layer.join(LOWER), lower)?;
        Ok(Self {
            upper,
            cow: Some(Cow {
                lower: RwLock::new(LowerSlot {
                    path: lower.to_path_buf(),
                    lock: lower_lock,
                }),
                record: layer.join(LOWER),
                work,
                whiteouts: Whiteouts::load(&layer.join(WHITEOUTS))?,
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

    fn upper(&self, rel: &Path) -> PathBuf {
        self.upper.join(rel)
    }

    /// 下层在 `rel` 的路径，没被白名单盖住、确实有东西时才给。调用方需已持有 `cow.op` 锁。
    fn lower_unlocked(&self, cow: &Cow, rel: &Path) -> Option<(PathBuf, Metadata)> {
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

    fn locate_unlocked(&self, cow: &Cow, rel: &Path) -> Result<(PathBuf, Metadata, bool)> {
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

    /// 要改 `rel`：保证它在上层，返回上层的路径。不存在时报不存在。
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
        self.copy_up_unlocked(cow, rel)
    }

    fn copy_up_unlocked(&self, cow: &Cow, rel: &Path) -> Result<PathBuf> {
        let up = self.upper(rel);
        if std::fs::symlink_metadata(&up).is_ok() {
            return Ok(up);
        }
        let (low, meta) = self.lower_unlocked(cow, rel).ok_or(ErrorKind::NotFound)?;
        if let Some(parent) = rel.parent()
            && !parent.as_os_str().is_empty()
        {
            self.copy_up_unlocked(cow, parent)?;
        }
        let tmp = cow.work.join(format!(
            "copy-{}",
            cow.next_tmp.fetch_add(1, Ordering::Relaxed)
        ));
        let kind = meta.file_type();
        if kind.is_dir() {
            std::fs::create_dir(&tmp)?;
            std::fs::set_permissions(&tmp, meta.permissions())?;
            set_times(&tmp, &meta)?;
        } else if kind.is_symlink() {
            crate::imp::symlink(&std::fs::read_link(&low)?, &tmp)?;
        } else if kind.is_file() {
            std::fs::copy(&low, &tmp)?;
            set_times(&tmp, &meta)?;
        } else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("{}：只复制得了文件、目录和符号链接", low.display()),
            ));
        }
        std::fs::rename(&tmp, &up)?;
        Ok(up)
    }

    /// `rel` 连同下面的全部复制到上层（改名之前）。调用方需已持有 `cow.op` 写锁。
    fn copy_up_tree_unlocked(&self, cow: &Cow, rel: &Path) -> Result<()> {
        let up = self.copy_up_unlocked(cow, rel)?;
        if std::fs::symlink_metadata(&up)?.is_dir() {
            for entry in self.list_unlocked(cow, rel)? {
                self.copy_up_tree_unlocked(cow, &rel.join(entry.file_name()))?;
            }
        }
        Ok(())
    }

    /// 要在 `rel` 新建（`mkdir`/`mknod`/`symlink`）：合起来看已经有了就报已存在；
    /// 父目录复制到上层；返回上层的路径。
    pub fn create_at(&self, rel: &Path) -> Result<PathBuf> {
        let Some(cow) = &self.cow else {
            return Ok(self.upper(rel));
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        if self.locate_unlocked(cow, rel).is_ok() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        self.ensure_parent_dir_unlocked(cow, rel)?;
        Ok(self.upper(rel))
    }

    /// 为 `FUSE_CREATE` 准备路径，返回 `(真实路径, 是否已存在, 是否在上层)`。
    ///
    /// 先校验 `O_EXCL` 与目录冲突再决定是否 `copy_up`，避免失败的 `create` 污染上层 `tree/`；
    /// 已存在且不写（`O_CREAT | O_RDONLY`）也不多余复制。
    pub fn prepare_create(
        &self,
        rel: &Path,
        excl: bool,
        writes: bool,
    ) -> Result<(PathBuf, bool, bool)> {
        let Some(cow) = &self.cow else {
            let up = self.upper(rel);
            let existed = std::fs::symlink_metadata(&up).is_ok();
            return Ok((up, existed, true));
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        match self.locate_unlocked(cow, rel) {
            Ok((path, meta, on_upper)) => {
                if excl {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                if meta.is_dir() {
                    return Err(ErrorKind::IsADirectory.into());
                }
                if !writes {
                    return Ok((path, true, on_upper));
                }
                let up = self.copy_up_unlocked(cow, rel)?;
                Ok((up, true, true))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.ensure_parent_dir_unlocked(cow, rel)?;
                Ok((self.upper(rel), false, true))
            }
            Err(e) => Err(e),
        }
    }

    fn ensure_parent_dir_unlocked(&self, cow: &Cow, rel: &Path) -> Result<()> {
        if let Some(parent) = rel.parent()
            && !parent.as_os_str().is_empty()
        {
            let (_, pmeta, _) = self.locate_unlocked(cow, parent)?;
            if !pmeta.is_dir() {
                return Err(ErrorKind::NotADirectory.into());
            }
            self.copy_up_unlocked(cow, parent)?;
        }
        Ok(())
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
        // 先写并落盘白名单，再删上层：并发读有写锁隔离，断电也不会让下层文件复活。
        if self.lower_unlocked(cow, rel).is_some() {
            cow.whiteouts.add(rel)?;
        }
        match rm(&up) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 执行改名或对调（`RENAME_EXCHANGE`）。返回 `true` 表示确实发生了移动/对调，`false` 表示同路径无操作。
    ///
    /// 写时复制时持写锁：先校验全部前置条件再复制上来；先落盘所需白名单再调用 `do_rename`，
    /// 失败不污染上层 `tree/`，并发读与断电均不会复活源或混入旧下层目录内容。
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

        self.copy_up_tree_unlocked(cow, from)?;
        if to_is_dir {
            self.copy_up_unlocked(cow, to)?;
        } else {
            self.ensure_parent_dir_unlocked(cow, to)?;
        }

        // 先落盘白名单再改名：`from` 已经完整在上层，白名单不会遮住改名前的 `from`；
        // `to` 仅在下层是目录时才需要 opaque 白名单（普通文件覆写由上层直接盖住，省去多余白名单与 fsync）。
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
        self.copy_up_tree_unlocked(cow, a)?;
        self.copy_up_tree_unlocked(cow, b)?;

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
        self.ensure_parent_dir_unlocked(cow, to)?;
        let from_up = self.copy_up_unlocked(cow, from)?;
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

    fn list_unlocked(&self, cow: &Cow, rel: &Path) -> Result<Vec<DirEntry>> {
        let mut out: Vec<DirEntry> = match std::fs::read_dir(self.upper(rel)) {
            Ok(entries) => entries.collect::<Result<_>>()?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let upper_count = out.len();
        if let Some((low, meta)) = self.lower_unlocked(cow, rel)
            && meta.is_dir()
        {
            for entry in std::fs::read_dir(low)? {
                let entry = entry?;
                let name = entry.file_name();
                let shadowed = out[..upper_count].iter().any(|e| e.file_name() == name);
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

/// 复制上来的保留原来的修改时间：构建工具靠它判断要不要重编。
fn set_times(path: &Path, meta: &Metadata) -> Result<()> {
    let mut times = FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = meta.accessed() {
        times = times.set_accessed(t);
    }
    std::fs::File::open(path)?.set_times(times)
}

#[cfg(test)]
mod tests;
