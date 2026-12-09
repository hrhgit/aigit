//! 照穿的文件系统：编号对路径，打开的文件和目录，按 inode 跟踪目录元数据与父目录落盘状态（C1 / C8）。

use crate::layers::Layers;
use crate::nodes::{Nodes, ROOT};
use crate::record::{Kind, Recorder};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Generation, INodeNo, OpenAccMode, OpenFlags, ReplyEntry,
    TimeOrNow,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::{File, Metadata, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// 内核缓存属性和名字多久。改动都经过这一层，缓存不会和原目录对不上；
/// 别人绕开挂载点直接改原目录时，最多晚这么久看到。
pub const TTL: Duration = Duration::from_secs(1);
/// 写时复制时缓存多久：下层只读，上层只经挂载点改，换下层时逐个路径通知内核丢掉
/// （`control.rs`），缓存不会对不上，可以留得久。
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
}

pub type OpenFiles = Arc<Mutex<HashMap<u64, OpenFile>>>;
/// 按 inode 记的已打开目录最新元数据与打开计数（C1：`chmod` 或换下层解绑前刷新，释放最后一个句柄时回收）。
pub type DirMeta = Arc<Mutex<HashMap<u64, (usize, Metadata)>>>;

/// 已打开目录句柄对应的 inode 与快照项。
#[derive(Clone)]
pub struct OpenDir {
    pub ino: u64,
    pub entries: Arc<Vec<DirEntry>>,
}

pub struct Fs {
    /// 回给内核的缓存时长：照穿是 `TTL`，写时复制是 `COW_TTL`。
    pub ttl: Duration,
    pub layers: Arc<Layers>,
    pub nodes: Arc<Nodes>,
    pub files: OpenFiles,
    pub dirs: Mutex<HashMap<u64, OpenDir>>,
    pub dir_meta: DirMeta,
    /// 按 inode 记尚未同步父目录链的上层新建/刚 `copy_up` 文件（C1：跨句柄共用，首次 `fsync` 落盘后清掉）。
    pub dirty_dir_sync: Mutex<HashSet<u64>>,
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

/// 系统给的错误照原样回；`layers/` 自己造的错误（只有种类、没有错误号）按种类换成错误号，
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
    pub fn new(layers: Arc<Layers>, rec: Arc<Recorder>) -> Self {
        Self {
            ttl: if layers.is_cow() { COW_TTL } else { TTL },
            layers,
            nodes: Arc::new(Nodes::default()),
            files: Arc::new(Mutex::default()),
            dirs: Mutex::default(),
            dir_meta: Arc::new(Mutex::default()),
            dirty_dir_sync: Mutex::default(),
            next_fh: AtomicU64::new(1),
            rec,
        }
    }

    /// 读的时候相对路径在哪一层、什么属性（见 `layers/`）。
    pub fn locate(&self, rel: &Path) -> Res<(PathBuf, Metadata)> {
        self.layers.locate(rel).map_err(errno)
    }

    pub fn rel(&self, ino: INodeNo) -> Res<PathBuf> {
        self.nodes.path(ino.0).ok_or(Errno::ENOENT)
    }

    pub fn child(&self, parent: INodeNo, name: &OsStr) -> Res<PathBuf> {
        Ok(self.rel(parent)?.join(name))
    }

    pub fn attr(ino: u64, meta: &Metadata) -> Res<FileAttr> {
        let mut attr = FileAttr::try_from(meta).map_err(|_| Errno::EIO)?;
        attr.ino = INodeNo(ino);
        Ok(attr)
    }

    /// 新出现或刚找到的路径：在 `cow.op` 读锁内完成定位与发编号，回给内核（C8）。
    pub fn entry(&self, rel: &Path, reply: ReplyEntry) {
        let res = self.layers.lookup_with(rel, errno, |_, meta| {
            let ino = self.nodes.lookup(rel);
            Self::attr(ino, meta)
        });
        match res {
            Ok(attr) => reply.entry(&self.ttl, &attr, Generation(0)),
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

    pub fn dir_meta_for_ino(&self, ino: u64) -> Option<Metadata> {
        let map = self.dir_meta.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&ino).map(|(_, meta)| meta.clone())
    }

    pub fn record_open_dir(&self, ino: u64, entries: Vec<DirEntry>, meta: Metadata) -> FileHandle {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        {
            let mut dm = self.dir_meta.lock().unwrap_or_else(|e| e.into_inner());
            dm.entry(ino)
                .and_modify(|(count, cur)| {
                    *count += 1;
                    *cur = meta.clone();
                })
                .or_insert((1, meta));
        }
        let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        dirs.insert(
            fh,
            OpenDir {
                ino,
                entries: Arc::new(entries),
            },
        );
        FileHandle(fh)
    }

    pub fn release_open_dir(&self, fh: FileHandle) {
        let removed = self
            .dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fh.0);
        if let Some(od) = removed {
            let mut dm = self.dir_meta.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((count, _)) = dm.get_mut(&od.ino) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    dm.remove(&od.ino);
                }
            }
        }
    }

    fn update_dir_meta_if_open(&self, ino: u64, meta: &Metadata) {
        if !meta.is_dir() {
            return;
        }
        let mut dm = self.dir_meta.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, cur)) = dm.get_mut(&ino) {
            *cur = meta.clone();
        }
    }

    pub fn mark_dir_sync(&self, ino: u64) {
        self.dirty_dir_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ino);
    }

    pub fn take_dir_sync(&self, ino: u64) -> bool {
        self.dirty_dir_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&ino)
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
        if on_upper && needs_dir_sync {
            self.mark_dir_sync(ino.0);
        }
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.insert(
            fh,
            OpenFile {
                ino: ino.0,
                file: Arc::new(file),
                on_upper,
                writable,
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

    /// 打开文件时让内核留着页缓存吗。写时复制时留，照穿时不留。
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

        let meta = match open {
            Some(f) => Self::apply_setattr_fd(&f, mode, uid, gid, size, atime, mtime)?,
            None => {
                let rel_path = rel.as_deref().ok_or(Errno::ENOENT)?;
                // 整段 `copy_up` + 属性修改 + 读元数据都在 `cow.op` 锁内完成，防止并发 `swap` 插队（C8）。
                let (meta, copied) = self.layers.setattr_with(
                    rel_path,
                    size == Some(0),
                    errno,
                    |real, copied| {
                        Self::apply_setattr_path(real, mode, uid, gid, size, atime, mtime)?;
                        let meta = std::fs::symlink_metadata(real).map_err(errno)?;
                        Ok((meta, copied))
                    },
                )?;
                if copied {
                    self.mark_dir_sync(ino.0);
                }
                meta
            }
        };
        if let Some(r) = &rel {
            self.rec.note(Kind::Written, r);
        }
        self.update_dir_meta_if_open(ino.0, &meta);
        Self::attr(ino.0, &meta)
    }

    fn apply_setattr_fd(
        f: &File,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
    ) -> Res<Metadata> {
        if let Some(mode) = mode {
            let perm = std::fs::Permissions::from_mode(mode & 0o7777);
            f.set_permissions(perm).map_err(errno)?;
        }
        if uid.is_some() || gid.is_some() {
            // SAFETY: fd 在 `f` 活着时有效；`u32::MAX`（即 -1）表示不改对应属主/属组。
            check_rc(unsafe {
                libc::fchown(
                    f.as_raw_fd(),
                    uid.unwrap_or(u32::MAX),
                    gid.unwrap_or(u32::MAX),
                )
            })?;
        }
        if let Some(size) = size {
            f.set_len(size).map_err(errno)?;
        }
        if atime.is_some() || mtime.is_some() {
            Self::set_times_fd(f.as_raw_fd(), atime, mtime)?;
        }
        f.metadata().map_err(errno)
    }

    fn apply_setattr_path(
        real: &Path,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
    ) -> Res<()> {
        if let Some(mode) = mode {
            let perm = std::fs::Permissions::from_mode(mode & 0o7777);
            std::fs::set_permissions(real, perm).map_err(errno)?;
        }
        if uid.is_some() || gid.is_some() {
            std::os::unix::fs::lchown(real, uid, gid).map_err(errno)?;
        }
        if let Some(size) = size {
            OpenOptions::new()
                .write(true)
                .open(real)
                .and_then(|f| f.set_len(size))
                .map_err(errno)?;
        }
        if atime.is_some() || mtime.is_some() {
            Self::set_times(real, atime, mtime)?;
        }
        Ok(())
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
