//! 路径落到哪一层。和系统无关。
//!
//! 照穿（`aigit-readfs run`）只有一层：原目录，路径直接拼上去。写时复制（`aigit-readfs cow`）
//! 有两层：下层只读、几个目录共用；上层是这个目录自己的。规则只有三条：
//!
//! - 读：先找上层，再找下层；下层被白名单（见 `whiteouts.rs`）盖住的看不见。
//! - 写、改属性：先把文件（连同它上面的目录）复制到上层，再在上层改。
//! - 删：上层有就删上层的；下层有就记进白名单。
//!
//! 改名先把要搬的整个复制到上层，再在上层改名，原来的位置记进白名单。目标原来在下层的，
//! 目标也记进白名单，这样搬过去的目录里不会混进下层同名目录的东西。

use crate::whiteouts::Whiteouts;
use std::fs::{DirEntry, FileTimes, Metadata};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// 层目录里放什么：上层的文件、复制时的临时文件、白名单。
pub const TREE: &str = "tree";
pub const WORK: &str = "work";
pub const WHITEOUTS: &str = "whiteouts";

pub struct Layers {
    upper: PathBuf,
    cow: Option<Cow>,
}

struct Cow {
    lower: PathBuf,
    /// 复制先写到这里，写完再改名进上层，中途断了上层不会留下半个文件。
    work: PathBuf,
    whiteouts: Whiteouts,
    /// 同一个文件同时被两个请求复制，后一个会把前一个已经写进去的盖掉：复制排成一队。
    copying: Mutex<()>,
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
        let upper = layer.join(TREE);
        let work = layer.join(WORK);
        std::fs::create_dir_all(&upper)?;
        // 上次中途断掉留下的临时文件没用了。
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        Ok(Self {
            upper,
            cow: Some(Cow {
                lower: lower.to_path_buf(),
                work,
                whiteouts: Whiteouts::load(&layer.join(WHITEOUTS))?,
                copying: Mutex::new(()),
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

    fn upper(&self, rel: &Path) -> PathBuf {
        self.upper.join(rel)
    }

    /// 下层在 `rel` 的路径，没被白名单盖住、确实有东西时才给。
    fn lower(&self, rel: &Path) -> Option<(PathBuf, Metadata)> {
        let cow = self.cow.as_ref()?;
        if cow.whiteouts.covers(rel) {
            return None;
        }
        let p = cow.lower.join(rel);
        let meta = std::fs::symlink_metadata(&p).ok()?;
        Some((p, meta))
    }

    /// 读的时候 `rel` 在哪里：先上层，再下层。
    pub fn locate(&self, rel: &Path) -> Result<(PathBuf, Metadata)> {
        let up = self.upper(rel);
        match std::fs::symlink_metadata(&up) {
            Ok(meta) => Ok((up, meta)),
            Err(e) if self.cow.is_none() => Err(e),
            Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Err(e),
            Err(e) => self.lower(rel).ok_or(e),
        }
    }

    /// 合起来看，`rel` 在不在。
    fn exists(&self, rel: &Path) -> bool {
        self.locate(rel).is_ok()
    }

    /// 要改 `rel`：保证它在上层，返回上层的路径。不存在时报不存在。
    pub fn copy_up(&self, rel: &Path) -> Result<PathBuf> {
        let Some(cow) = &self.cow else {
            return Ok(self.upper(rel));
        };
        let up = self.upper(rel);
        if std::fs::symlink_metadata(&up).is_ok() {
            return Ok(up);
        }
        let _guard = cow.copying.lock().unwrap_or_else(|e| e.into_inner());
        self.copy_up_locked(cow, rel)
    }

    fn copy_up_locked(&self, cow: &Cow, rel: &Path) -> Result<PathBuf> {
        let up = self.upper(rel);
        if std::fs::symlink_metadata(&up).is_ok() {
            return Ok(up);
        }
        let (low, meta) = self.lower(rel).ok_or(ErrorKind::NotFound)?;
        if let Some(parent) = rel.parent() {
            self.copy_up_locked(cow, parent)?;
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

    /// `rel` 连同下面的全部复制到上层（改名之前）。
    fn copy_up_tree(&self, rel: &Path) -> Result<()> {
        let up = self.copy_up(rel)?;
        if std::fs::symlink_metadata(&up)?.is_dir() {
            for entry in self.list(rel)? {
                self.copy_up_tree(&rel.join(entry.file_name()))?;
            }
        }
        Ok(())
    }

    /// 要在 `rel` 新建：合起来看已经有了就报已存在；上面的目录复制到上层；返回上层的路径。
    pub fn create_at(&self, rel: &Path) -> Result<PathBuf> {
        if self.cow.is_none() {
            return Ok(self.upper(rel));
        }
        if self.exists(rel) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        if let Some(parent) = rel.parent() {
            self.copy_up(parent)?;
        }
        Ok(self.upper(rel))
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
        let (_, meta) = self.locate(rel)?;
        if dir && !meta.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        if !dir && meta.is_dir() {
            return Err(ErrorKind::IsADirectory.into());
        }
        if dir && !self.list(rel)?.is_empty() {
            return Err(ErrorKind::DirectoryNotEmpty.into());
        }
        match rm(&up) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if self.lower(rel).is_some() {
            cow.whiteouts.add(rel)?;
        }
        Ok(())
    }

    /// 改名之前：两头都备好在上层，返回上层的两个路径。
    ///
    /// 要搬的整个复制上来；目标已经有的也复制上来（目录合起来看不空就报不空），这样在上层
    /// 改名时，目标是文件还是目录、是不是已存在这些情况，系统照常报错。
    pub fn rename_paths(&self, from: &Path, to: &Path) -> Result<(PathBuf, PathBuf)> {
        if self.cow.is_some() {
            self.copy_up_tree(from)?;
            if let Ok((_, meta)) = self.locate(to) {
                if meta.is_dir() && !self.list(to)?.is_empty() {
                    return Err(ErrorKind::DirectoryNotEmpty.into());
                }
                self.copy_up(to)?;
            } else if let Some(parent) = to.parent() {
                self.copy_up(parent)?;
            }
        }
        Ok((self.upper(from), self.upper(to)))
    }

    /// 对调之前：两头整个复制上来。
    pub fn exchange_paths(&self, a: &Path, b: &Path) -> Result<(PathBuf, PathBuf)> {
        if self.cow.is_some() {
            self.copy_up_tree(a)?;
            self.copy_up_tree(b)?;
        }
        Ok((self.upper(a), self.upper(b)))
    }

    /// 在上层改完名以后：下层还有的位置记进白名单（对调时两头都在上层，各自盖住下层）。
    pub fn renamed(&self, from: &Path, to: &Path, exchange: bool) -> Result<()> {
        let Some(cow) = &self.cow else {
            return Ok(());
        };
        for rel in [from, to] {
            if self.lower(rel).is_some() && (exchange || rel == to || !self.in_upper(rel)) {
                cow.whiteouts.add(rel)?;
            }
        }
        Ok(())
    }

    fn in_upper(&self, rel: &Path) -> bool {
        std::fs::symlink_metadata(self.upper(rel)).is_ok()
    }

    /// 建硬链接之前：源复制上来，目标不能已存在。
    pub fn link_paths(&self, from: &Path, to: &Path) -> Result<(PathBuf, PathBuf)> {
        let to_up = self.create_at(to)?;
        Ok((self.copy_up(from)?, to_up))
    }

    /// 目录里有什么：上层的，加上下层里上层没有、也没被白名单盖住的。
    pub fn list(&self, rel: &Path) -> Result<Vec<DirEntry>> {
        let Some(cow) = &self.cow else {
            return std::fs::read_dir(self.upper(rel))?.collect();
        };
        let mut out: Vec<DirEntry> = match std::fs::read_dir(self.upper(rel)) {
            Ok(entries) => entries.collect::<Result<_>>()?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let upper_count = out.len();
        if let Some((low, meta)) = self.lower(rel)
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
