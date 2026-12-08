//! 照穿的文件系统：编号对路径，打开的文件和目录，以及几个要直接调 libc 的操作。

use crate::nodes::{Nodes, ROOT};
use crate::record::{Kind, Recorder};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Generation, INodeNo, OpenAccMode, OpenFlags, ReplyEntry,
    TimeOrNow,
};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirEntryExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// 内核缓存属性和名字多久。改动都经过这一层，缓存不会和原目录对不上；
/// 别人绕开挂载点直接改原目录时，最多晚这么久看到。
pub const TTL: Duration = Duration::from_secs(1);

pub struct DirEntry {
    pub ino: u64,
    pub kind: FileType,
    pub name: std::ffi::OsString,
}

pub struct Fs {
    pub root: PathBuf,
    pub nodes: Nodes,
    pub files: Mutex<HashMap<u64, Arc<File>>>,
    pub dirs: Mutex<HashMap<u64, Arc<Vec<DirEntry>>>>,
    pub next_fh: AtomicU64,
    pub rec: Arc<Recorder>,
}

pub type Res<T> = std::result::Result<T, Errno>;

pub fn cstr(p: &Path) -> Res<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Errno::EINVAL)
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
    pub fn new(root: &Path, rec: Arc<Recorder>) -> Self {
        Self {
            root: root.to_path_buf(),
            nodes: Nodes::default(),
            files: Mutex::default(),
            dirs: Mutex::default(),
            next_fh: AtomicU64::new(1),
            rec,
        }
    }

    /// 相对路径在原目录里的真实位置。以后写时复制就是在这里决定落到哪一层。
    pub fn real(&self, rel: &Path) -> PathBuf {
        self.root.join(rel)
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
        match std::fs::symlink_metadata(self.real(rel)) {
            Ok(meta) => {
                let ino = self.nodes.lookup(rel);
                match Self::attr(ino, &meta) {
                    Ok(attr) => reply.entry(&TTL, &attr, Generation(0)),
                    Err(e) => reply.error(e),
                }
            }
            Err(e) => reply.error(e.into()),
        }
    }

    pub fn file(&self, fh: FileHandle) -> Res<Arc<File>> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.get(&fh.0).cloned().ok_or(Errno::EBADF)
    }

    pub fn keep_file(&self, file: File) -> FileHandle {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.insert(fh, Arc::new(file));
        FileHandle(fh)
    }

    /// 打开（或新建）时按读写方式记一笔。
    pub fn note_open(&self, rel: &Path, flags: i32) {
        let acc = OpenFlags(flags).acc_mode();
        if acc != OpenAccMode::O_WRONLY {
            self.rec.note(Kind::Read, rel);
        }
        if acc != OpenAccMode::O_RDONLY || flags & libc::O_TRUNC != 0 {
            self.rec.note(Kind::Written, rel);
        }
    }

    /// 新建的东西按调用方的 umask 定权限：我们自己进程的 umask 不该掺进来。
    pub fn fix_mode(&self, real: &Path, mode: u32, umask: u32) -> Res<()> {
        let want = mode & !umask & 0o7777;
        let perm = std::fs::Permissions::from_mode(want);
        std::fs::set_permissions(real, perm).map_err(Errno::from)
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
        opts.open(real).map_err(Errno::from)
    }

    pub fn set_times(real: &Path, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>) -> Res<()> {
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
        let times = [spec(atime), spec(mtime)];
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
        let open = fh.and_then(|fh| self.file(fh).ok());
        let real = || self.rel(ino).map(|r| self.real(&r));
        if let Some(mode) = mode {
            let perm = std::fs::Permissions::from_mode(mode & 0o7777);
            match &open {
                Some(f) => f.set_permissions(perm),
                None => std::fs::set_permissions(real()?, perm),
            }
            .map_err(Errno::from)?;
        }
        if uid.is_some() || gid.is_some() {
            std::os::unix::fs::lchown(real()?, uid, gid).map_err(Errno::from)?;
        }
        if let Some(size) = size {
            match &open {
                Some(f) => f.set_len(size),
                None => OpenOptions::new()
                    .write(true)
                    .open(real()?)
                    .and_then(|f| f.set_len(size)),
            }
            .map_err(Errno::from)?;
        }
        if atime.is_some() || mtime.is_some() {
            Self::set_times(&real()?, atime, mtime)?;
        }
        if let Ok(rel) = self.rel(ino) {
            self.rec.note(Kind::Written, &rel);
        }
        let meta = match &open {
            Some(f) => f.metadata(),
            None => std::fs::symlink_metadata(real()?),
        };
        Self::attr(ino.0, &meta.map_err(Errno::from)?)
    }

    pub fn list(&self, rel: &Path) -> Res<Vec<DirEntry>> {
        let real = self.real(rel);
        let mut out = vec![
            DirEntry {
                ino: ROOT,
                kind: FileType::Directory,
                name: ".".into(),
            },
            DirEntry {
                ino: ROOT,
                kind: FileType::Directory,
                name: "..".into(),
            },
        ];
        for entry in std::fs::read_dir(real).map_err(Errno::from)? {
            let entry = entry.map_err(Errno::from)?;
            let kind = entry
                .file_type()
                .ok()
                .and_then(FileType::from_std)
                .unwrap_or(FileType::RegularFile);
            out.push(DirEntry {
                ino: entry.ino(),
                kind,
                name: entry.file_name(),
            });
        }
        Ok(out)
    }

    pub fn statfs_of(&self) -> Res<libc::statvfs> {
        let c = cstr(&self.root)?;
        // SAFETY: 全零的 statvfs 是合法的值，`c` 以 0 结尾，`st` 可写。
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        check_rc(unsafe { libc::statvfs(c.as_ptr(), &mut st) })?;
        Ok(st)
    }
}
