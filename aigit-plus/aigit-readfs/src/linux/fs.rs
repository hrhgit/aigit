//! 照穿的文件系统：编号对路径，打开的文件和目录，以及几个要直接调 libc 的操作。

use crate::layers::Layers;
use crate::nodes::{Nodes, ROOT};
use crate::record::{Kind, Recorder};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Generation, INodeNo, OpenAccMode, OpenFlags, ReplyEntry,
    TimeOrNow,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// 内核缓存属性和名字多久。改动都经过这一层，缓存不会和原目录对不上；
/// 别人绕开挂载点直接改原目录时，最多晚这么久看到。
pub const TTL: Duration = Duration::from_secs(1);
/// 写时复制时缓存多久：下层只读，上层只经挂载点改，换下层时逐个路径通知内核丢掉
/// （`control.rs`），缓存不会对不上，可以留得久。整个目录扫一遍（`git status`、aigit 记
/// 快照）就不用每次都经这一层到用户态转一圈。代价是 `stat` 这类只在内核问到时才记一笔。
pub const COW_TTL: Duration = Duration::from_secs(60);

pub struct DirEntry {
    pub ino: u64,
    pub kind: FileType,
    pub name: std::ffi::OsString,
}

#[derive(Clone)]
pub struct OpenFile {
    pub ino: u64,
    pub file: Arc<File>,
    /// 打开的文件句柄是否在上层（单层照穿时恒为 `true`；写时复制只读打开下层文件时为 `false`）。
    pub on_upper: bool,
    /// 是否以可写方式打开（S7：有活跃上层写句柄时 `swap_lower` 绝不 `unlink`）。
    pub writable: bool,
    /// 新建或刚 `copy_up` 到上层后尚未对其父目录链做过 `fsync`（M20：首次 `fsync` 时落盘父目录链）。
    pub needs_dir_sync: Arc<AtomicBool>,
}

pub type OpenFiles = Arc<Mutex<HashMap<u64, OpenFile>>>;

/// 已打开目录的快照项和目录元数据（S6：换下层解绑旧目录 inode 后 `fstat(dfd)` 仍可用）。
#[derive(Clone)]
pub struct OpenDir {
    pub ino: u64,
    pub entries: Arc<Vec<DirEntry>>,
    pub meta: std::fs::Metadata,
}

pub struct Fs {
    /// 回给内核的缓存时长：照穿是 `TTL`，写时复制是 `COW_TTL`。
    pub ttl: Duration,
    pub layers: Arc<Layers>,
    pub nodes: Arc<Nodes>,
    pub files: OpenFiles,
    pub dirs: Mutex<HashMap<u64, OpenDir>>,
    pub next_fh: AtomicU64,
    pub rec: Arc<Recorder>,
}

/// 收集当前所有处于活跃写状态的上层文件路径（在 `cow.op` 写锁内调用，防 S7 丢数据）。
pub fn active_upper_write_paths(files: &OpenFiles, nodes: &Nodes) -> HashSet<PathBuf> {
    let inos: Vec<u64> = {
        let map = files.lock().unwrap_or_else(|e| e.into_inner());
        map.values()
            .filter(|of| of.on_upper && of.writable)
            .map(|of| of.ino)
            .collect()
    };
    inos.into_iter().filter_map(|ino| nodes.path(ino)).collect()
}

pub type Res<T> = std::result::Result<T, Errno>;

pub fn cstr(p: &Path) -> Res<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Errno::EINVAL)
}

/// 系统给的错误照原样回；`layers.rs` 自己造的错误（只有种类、没有错误号）按种类换成错误号，
/// 不然内核只会看到 `EIO`。
pub fn errno(e: std::io::Error) -> Errno {
    use std::io::ErrorKind as K;
    if e.raw_os_error().is_some() {
        return Errno::from(e);
    }
    match e.kind() {
        K::NotFound => Errno::ENOENT,
        K::AlreadyExists => Errno::EEXIST,
        K::NotADirectory => Errno::ENOTDIR,
        K::IsADirectory => Errno::EISDIR,
        K::DirectoryNotEmpty => Errno::ENOTEMPTY,
        K::Unsupported => Errno::EOPNOTSUPP,
        K::PermissionDenied => Errno::EACCES,
        K::InvalidInput => Errno::EINVAL,
        _ => Errno::EIO,
    }
}

/// libc 调用的返回值：-1 时取 errno。
pub fn check_rc(rc: libc::c_int) -> Res<()> {
    if rc == -1 {
        Err(Errno::from(std::io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

impl Fs {
    pub fn new(layers: Layers, rec: Arc<Recorder>) -> Self {
        Self {
            ttl: if layers.is_cow() { COW_TTL } else { TTL },
            layers: Arc::new(layers),
            nodes: Arc::new(Nodes::default()),
            files: Arc::new(Mutex::default()),
            dirs: Mutex::default(),
            next_fh: AtomicU64::new(1),
            rec,
        }
    }

    /// 读的时候相对路径在哪一层、什么属性（见 `layers.rs`）。
    pub fn locate(&self, rel: &Path) -> Res<(PathBuf, std::fs::Metadata)> {
        self.layers.locate(rel).map_err(errno)
    }

    /// 要改的时候：先复制到上层，返回上层的路径。
    pub fn writable(&self, rel: &Path) -> Res<PathBuf> {
        self.layers.copy_up(rel).map_err(errno)
    }

    pub fn rel(&self, ino: INodeNo) -> Res<PathBuf> {
        self.nodes.path(ino.0).ok_or(Errno::ENOENT)
    }

    pub fn child(&self, parent: INodeNo, name: &OsStr) -> Res<PathBuf> {
        Ok(self.rel(parent)?.join(name))
    }

    pub fn attr(ino: u64, meta: &std::fs::Metadata) -> Res<FileAttr> {
        let mut attr = FileAttr::try_from(meta).map_err(|_| Errno::EIO)?;
        attr.ino = INodeNo(ino);
        Ok(attr)
    }

    /// 新出现或刚找到的路径：发编号，回给内核。
    pub fn entry(&self, rel: &Path, reply: ReplyEntry) {
        match self.locate(rel) {
            Ok((_, meta)) => {
                let ino = self.nodes.lookup(rel);
                match Self::attr(ino, &meta) {
                    Ok(attr) => reply.entry(&self.ttl, &attr, Generation(0)),
                    Err(e) => reply.error(e),
                }
            }
            Err(e) => reply.error(e),
        }
    }

    pub fn open_file(&self, fh: FileHandle) -> Res<OpenFile> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.get(&fh.0).cloned().ok_or(Errno::EBADF)
    }

    /// 按 inode 查找一个仍然打开的句柄：Linux 内核对 `fchmod`/`futimens`/`fchown`
    /// 发来的 `FUSE_SETATTR` 不带 `fh`，文件被 `unlink` 后只能经由同一 inode 的打开句柄操作。
    pub fn open_for_ino(&self, ino: u64, require_upper: bool) -> Option<OpenFile> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files
            .values()
            .find(|of| of.ino == ino && (!require_upper || of.on_upper))
            .cloned()
    }

    pub fn dir_meta_for_ino(&self, ino: u64) -> Option<std::fs::Metadata> {
        let dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        dirs.values().find(|d| d.ino == ino).map(|d| d.meta.clone())
    }

    pub fn file(&self, fh: FileHandle) -> Res<Arc<File>> {
        Ok(self.open_file(fh)?.file)
    }

    pub fn keep_file(
        &self,
        ino: INodeNo,
        file: File,
        on_upper: bool,
        writable: bool,
        needs_dir_sync: bool,
    ) -> FileHandle {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.insert(
            fh,
            OpenFile {
                ino: ino.0,
                file: Arc::new(file),
                on_upper,
                writable,
                needs_dir_sync: Arc::new(AtomicBool::new(needs_dir_sync)),
            },
        );
        FileHandle(fh)
    }

    /// 打开（或新建）时按读写方式记一笔。
    pub fn note_open(&self, rel: &Path, flags: i32) {
        let acc = OpenFlags(flags).acc_mode();
        if acc != OpenAccMode::O_WRONLY {
            self.rec.note(Kind::Read, rel);
        }
        if Self::writes(flags) {
            self.rec.note(Kind::Written, rel);
        }
    }

    /// 打开文件时让内核留着页缓存吗。写时复制时留：下层只读，上层只经挂载点改，缓存不会
    /// 和文件对不上；不留的话每次打开都丢缓存，每起一次程序就要把整个可执行文件经这一层
    /// 再读一遍（本仓库的测试要起几百次）。照穿时不留：原目录可能被绕开挂载点改。
    pub fn keep_cache(&self) -> fuser::FopenFlags {
        if self.layers.is_cow() {
            fuser::FopenFlags::FOPEN_KEEP_CACHE
        } else {
            fuser::FopenFlags::empty()
        }
    }

    /// 这样打开会不会改文件：要写，或者要截断。
    pub fn writes(flags: i32) -> bool {
        OpenFlags(flags).acc_mode() != OpenAccMode::O_RDONLY || flags & libc::O_TRUNC != 0
    }

    /// 新建的东西按调用方的 umask 定权限：我们自己进程的 umask 不该掺进来。
    pub fn fix_mode(&self, real: &Path, mode: u32, umask: u32) -> Res<()> {
        let want = mode & !umask & 0o7777;
        let perm = std::fs::Permissions::from_mode(want);
        std::fs::set_permissions(real, perm).map_err(errno)
    }

    pub fn open_with(&self, real: &Path, flags: i32, create: Option<u32>) -> Res<File> {
        let acc = OpenFlags(flags).acc_mode();
        let mut opts = OpenOptions::new();
        opts.read(acc != OpenAccMode::O_WRONLY)
            .write(acc != OpenAccMode::O_RDONLY)
            .custom_flags(flags & !(libc::O_ACCMODE | libc::O_CREAT | libc::O_EXCL));
        if let Some(mode) = create {
            opts.mode(mode);
            if flags & libc::O_EXCL != 0 {
                opts.create_new(true);
            } else {
                opts.create(true);
            }
        }
        opts.open(real).map_err(errno)
    }

    fn time_specs(atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>) -> [libc::timespec; 2] {
        fn spec(t: Option<TimeOrNow>) -> libc::timespec {
            let (sec, nsec) = match t {
                None => (0, libc::UTIME_OMIT),
                Some(TimeOrNow::Now) => (0, libc::UTIME_NOW),
                Some(TimeOrNow::SpecificTime(t)) => match t.duration_since(UNIX_EPOCH) {
                    Ok(d) => (d.as_secs() as i64, i64::from(d.subsec_nanos())),
                    Err(e) => {
                        let d = e.duration();
                        let back = -(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0);
                        (
                            back,
                            (1_000_000_000 - i64::from(d.subsec_nanos())) % 1_000_000_000,
                        )
                    }
                },
            };
            libc::timespec {
                tv_sec: sec as libc::time_t,
                tv_nsec: nsec as _,
            }
        }
        [spec(atime), spec(mtime)]
    }

    pub fn set_times(real: &Path, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>) -> Res<()> {
        let times = Self::time_specs(atime, mtime);
        let c = cstr(real)?;
        // SAFETY: `c` 是以 0 结尾的路径，`times` 是两个 timespec。
        check_rc(unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })
    }

    pub fn set_times_fd(
        fd: libc::c_int,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
    ) -> Res<()> {
        let times = Self::time_specs(atime, mtime);
        // SAFETY: `fd` 在调用方持有 `File` 期间有效，`times` 是两个 timespec。
        check_rc(unsafe { libc::futimens(fd, times.as_ptr()) })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn do_setattr(
        &self,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        fh: Option<FileHandle>,
    ) -> Res<FileAttr> {
        // 写时复制时，仅当打开的句柄已在上层才直接操作 fd（支持已 unlink 的匿名打开文件）；
        // Linux 内核对 fchmod/futimens/fchown 不传 fh，已 unlink 时回退到同一 inode 的上层打开句柄。
        // 打开的是只读下层文件时仍按路径复制到上层再改，绝不修改下层。
        let rel = self.rel(ino).ok();
        let require_upper = self.layers.is_cow();
        let open = fh
            .and_then(|fh| self.open_file(fh).ok())
            .filter(|of| !require_upper || of.on_upper)
            .or_else(|| {
                rel.is_none()
                    .then(|| self.open_for_ino(ino.0, require_upper))
                    .flatten()
            })
            .map(|of| of.file);
        let real = || {
            rel.as_deref()
                .ok_or(Errno::ENOENT)
                .and_then(|r| self.writable(r))
        };
        if let Some(mode) = mode {
            let perm = std::fs::Permissions::from_mode(mode & 0o7777);
            match &open {
                Some(f) => f.set_permissions(perm),
                None => std::fs::set_permissions(real()?, perm),
            }
            .map_err(errno)?;
        }
        if uid.is_some() || gid.is_some() {
            match &open {
                Some(f) => {
                    // SAFETY: fd 在 `f` 活着时有效；`u32::MAX`（即 -1）表示不改对应属主/属组。
                    check_rc(unsafe {
                        libc::fchown(
                            f.as_raw_fd(),
                            uid.unwrap_or(u32::MAX),
                            gid.unwrap_or(u32::MAX),
                        )
                    })?;
                }
                None => std::os::unix::fs::lchown(real()?, uid, gid).map_err(errno)?,
            }
        }
        if let Some(size) = size {
            match &open {
                Some(f) => f.set_len(size),
                None => {
                    let target = if size == 0 {
                        rel.as_deref()
                            .ok_or(Errno::ENOENT)
                            .and_then(|r| self.layers.copy_up_truncated(r).map_err(errno))?
                    } else {
                        real()?
                    };
                    OpenOptions::new()
                        .write(true)
                        .open(target)
                        .and_then(|f| f.set_len(size))
                }
            }
            .map_err(errno)?;
        }
        if atime.is_some() || mtime.is_some() {
            match &open {
                Some(f) => Self::set_times_fd(f.as_raw_fd(), atime, mtime)?,
                None => Self::set_times(&real()?, atime, mtime)?,
            }
        }
        if let Ok(rel) = self.rel(ino) {
            self.rec.note(Kind::Written, &rel);
        }
        let meta = match &open {
            Some(f) => f.metadata().map_err(errno)?,
            None => self.locate(&self.rel(ino)?)?.1,
        };
        Self::attr(ino.0, &meta)
    }

    pub fn list(&self, dir_ino: u64, rel: &Path) -> Res<Vec<DirEntry>> {
        let parent_ino = match rel.parent() {
            Some(parent) if !rel.as_os_str().is_empty() => self.nodes.ino_for(parent),
            _ => ROOT,
        };
        let mut out = vec![
            DirEntry {
                ino: dir_ino,
                kind: FileType::Directory,
                name: ".".into(),
            },
            DirEntry {
                ino: parent_ino,
                kind: FileType::Directory,
                name: "..".into(),
            },
        ];
        for entry in self.layers.list(rel).map_err(errno)? {
            let kind = entry
                .file_type()
                .ok()
                .and_then(FileType::from_std)
                .unwrap_or(FileType::RegularFile);
            let name = entry.file_name();
            let ino = self.nodes.ino_for(&rel.join(&name));
            out.push(DirEntry { ino, kind, name });
        }
        Ok(out)
    }

    pub fn statfs_of(&self) -> Res<libc::statvfs> {
        let c = cstr(self.layers.upper_root())?;
        // SAFETY: 全零的 statvfs 是合法的值，`c` 以 0 结尾，`st` 可写。
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        check_rc(unsafe { libc::statvfs(c.as_ptr(), &mut st) })?;
        Ok(st)
    }
}
