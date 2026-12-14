//! Linux 目录句柄相对安全文件系统原语实现（由 `platform/dirfs.rs` 按 `#[cfg(target_os = "linux")]` 载入）。

#[path = "dirfs_linux_file.rs"]
mod file_ops;

use super::{DirFd, DirStat, EntryType, PinnedNode};
use crate::platform::FileIdentity;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub(super) fn single_basename(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes == b"."
        || bytes == b".."
        || bytes.contains(&b'/')
        || bytes.contains(&0)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("必须是单个安全文件名组件：{:?}", name),
        ));
    }
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("文件名包含 NUL 字节：{:?}", name),
        )
    })
}

fn split_abs_components(path: &Path) -> io::Result<Vec<OsString>> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("必须是绝对路径：{}", path.display()),
        ));
    }
    let mut out = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(seg) => {
                single_basename(seg)?;
                out.push(seg.to_os_string());
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("绝对路径包含不允许的组件：{}", path.display()),
                ));
            }
        }
    }
    Ok(out)
}

fn stat_to_dir_stat(st: &libc::stat) -> DirStat {
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => EntryType::Dir,
        libc::S_IFREG => EntryType::File,
        libc::S_IFLNK => EntryType::Symlink,
        _ => EntryType::Other,
    };
    #[allow(clippy::unnecessary_cast)]
    DirStat {
        kind,
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        nlink: st.st_nlink as u64,
        len: u64::try_from(st.st_size).unwrap_or(0),
        disk_bytes: u64::try_from(st.st_blocks).unwrap_or(0).saturating_mul(512),
        mtime_secs: st.st_mtime as i64,
        mtime_nsec: st.st_mtime_nsec as i64,
        ctime_secs: st.st_ctime as i64,
        ctime_nsec: st.st_ctime_nsec as i64,
    }
}

pub(super) fn stat_raw_fd(fd: RawFd) -> io::Result<DirStat> {
    // SAFETY: `libc::stat` is plain C data; zero-initialization is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open file descriptor and `st` is valid writable storage.
    let rc = unsafe { libc::fstat(fd, &raw mut st) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat_to_dir_stat(&st))
}

fn open_root() -> io::Result<DirFd> {
    let root = c"/";
    // SAFETY: `root` is a valid NUL-terminated path literal.
    let raw = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw >= 0` is a newly opened descriptor owned exclusively here.
    Ok(DirFd {
        fd: unsafe { OwnedFd::from_raw_fd(raw) },
    })
}

pub(super) fn open_file_at(
    dirfd: RawFd,
    cname: &CStr,
    flags: libc::c_int,
    mode: u32,
) -> io::Result<File> {
    // SAFETY: `dirfd` is a valid open directory fd and `cname` is a valid C string.
    let raw = unsafe {
        if (flags & libc::O_CREAT) != 0 {
            libc::openat(dirfd, cname.as_ptr(), flags, mode as libc::c_uint)
        } else {
            libc::openat(dirfd, cname.as_ptr(), flags)
        }
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw >= 0` is a newly opened descriptor owned exclusively here.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}

struct DirStream(*mut libc::DIR);

impl Drop for DirStream {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was opened by `fdopendir` and has not been closed yet.
            unsafe {
                libc::closedir(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

impl DirFd {
    /// 从 `/` 起逐段以 `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 打开目录，返回末端句柄与全链身份。
    pub fn open_absolute(path: &Path) -> io::Result<(Self, Vec<FileIdentity>)> {
        let segs = split_abs_components(path)?;
        let mut cur = open_root()?;
        let mut ids = Vec::with_capacity(segs.len() + 1);
        ids.push(cur.stat()?.identity());
        for seg in segs {
            let next = cur.open_dir(&seg)?;
            ids.push(next.stat()?.identity());
            cur = next;
        }
        Ok((cur, ids))
    }

    /// 从 `/` 起逐段打开父目录并拆出最后一段单组件名（不要求目标自身已存在）。
    pub fn open_parent_and_name(path: &Path) -> io::Result<(Self, OsString, Vec<FileIdentity>)> {
        let mut segs = split_abs_components(path)?;
        let Some(last) = segs.pop() else {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("路径没有父目录和尾段名：{}", path.display()),
            ));
        };
        let mut cur = open_root()?;
        let mut ids = Vec::with_capacity(segs.len() + 1);
        ids.push(cur.stat()?.identity());
        for seg in segs {
            let next = cur.open_dir(&seg)?;
            ids.push(next.stat()?.identity());
            cur = next;
        }
        Ok((cur, last, ids))
    }

    /// 从 `/` 起逐段以 `O_DIRECTORY | O_NOFOLLOW` 打开或用 `mkdirat` 创建缺失层（绝不沿软链接穿过）。
    pub fn ensure_absolute(path: &Path) -> io::Result<(Self, Vec<FileIdentity>)> {
        let segs = split_abs_components(path)?;
        let mut cur = open_root()?;
        let mut ids = Vec::with_capacity(segs.len() + 1);
        ids.push(cur.stat()?.identity());
        for seg in segs {
            let next = cur.ensure_dir(&seg)?;
            ids.push(next.stat()?.identity());
            cur = next;
        }
        Ok((cur, ids))
    }

    /// 相对当前目录句柄无跟随地打开单个子目录。
    pub fn open_dir(&self, name: &OsStr) -> io::Result<Self> {
        let cname = single_basename(name)?;
        // SAFETY: `self.fd` is an open directory fd; `cname` is a single basename C string.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw >= 0` is newly opened and owned here.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
        })
    }

    /// 相对当前目录句柄打开或 `mkdirat` 创建单个子目录（不跟随软链接）。
    pub fn ensure_dir(&self, name: &OsStr) -> io::Result<Self> {
        self.ensure_dir_mode(name, 0o777, false)
    }

    /// 相对当前目录句柄以 `0o700` 打开或 `mkdirat` 创建单个私有子目录（不跟随软链接）。
    pub fn ensure_private_dir(&self, name: &OsStr) -> io::Result<Self> {
        self.ensure_dir_mode(name, 0o700, true)
    }

    /// 相对当前目录句柄以 `0o700` 新建单个独占私有子目录（已存在时以 `AlreadyExists` 失败，不复用）。
    pub fn create_private_dir(&self, name: &OsStr) -> io::Result<Self> {
        let cname = single_basename(name)?;
        // SAFETY: `self.fd` is an open directory fd; `cname` is a valid C string.
        let rc = unsafe { libc::mkdirat(self.fd.as_raw_fd(), cname.as_ptr(), 0o700) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let dir = self.open_dir(name)?;
        fchmod_private(dir.fd.as_raw_fd())?;
        Ok(dir)
    }

    fn ensure_dir_mode(&self, name: &OsStr, mode: libc::mode_t, harden: bool) -> io::Result<Self> {
        let dir = match self.open_dir(name) {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let cname = single_basename(name)?;
                // SAFETY: `self.fd` is an open directory fd; `cname` is a valid C string.
                let rc = unsafe { libc::mkdirat(self.fd.as_raw_fd(), cname.as_ptr(), mode) };
                if rc != 0 {
                    let me = io::Error::last_os_error();
                    if me.kind() != ErrorKind::AlreadyExists {
                        return Err(me);
                    }
                }
                self.open_dir(name)?
            }
            Err(e) => return Err(e),
        };
        if harden {
            fchmod_private(dir.fd.as_raw_fd())?;
        }
        Ok(dir)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        // SAFETY: `self.fd` is a valid open fd; `F_DUPFD_CLOEXEC` duplicates it atomically.
        let raw = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw >= 0` is a newly duplicated fd owned here.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
        })
    }

    pub fn stat(&self) -> io::Result<DirStat> {
        stat_raw_fd(self.fd.as_raw_fd())
    }

    /// 相对当前目录句柄以 `AT_SYMLINK_NOFOLLOW` 查询单个直接子项元数据。
    pub fn stat_entry(&self, name: &OsStr) -> io::Result<DirStat> {
        let cname = single_basename(name)?;
        // SAFETY: `libc::stat` is plain C data.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `self.fd` is a valid open directory fd and `cname` is a valid C string.
        let rc = unsafe {
            libc::fstatat(
                self.fd.as_raw_fd(),
                cname.as_ptr(),
                &raw mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(stat_to_dir_stat(&st))
    }

    /// 相对当前目录句柄读取单个符号链接子项的目标。
    pub fn read_link(&self, name: &OsStr) -> io::Result<PathBuf> {
        let cname = single_basename(name)?;
        let mut cap = 256usize;
        loop {
            let mut buf = vec![0u8; cap];
            // SAFETY: `self.fd` is valid, `cname` is NUL-terminated, `buf` has `cap` writable bytes.
            let n = unsafe {
                libc::readlinkat(
                    self.fd.as_raw_fd(),
                    cname.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(PathBuf::from(OsStr::from_bytes(&buf)));
            }
            cap = cap.saturating_mul(2);
            if cap > 65_536 {
                return Err(io::Error::new(ErrorKind::InvalidData, "符号链接目标过长"));
            }
        }
    }

    /// 相对当前目录句柄枚举全部直接子项名（跳过 `.` 与 `..`，绝不经路径重开目录）。
    pub fn read_entries(&self) -> io::Result<Vec<OsString>> {
        let dot = c".";
        // SAFETY: `"."` relative to `self.fd` opens a fresh stream on the same pinned inode.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                dot.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw >= 0` is newly opened; owned until transferred to `fdopendir`.
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        let raw_fd = owned.into_raw_fd();
        // SAFETY: `raw_fd` is an open directory fd whose ownership transfers to `fdopendir`.
        let dirp = unsafe { libc::fdopendir(raw_fd) };
        if dirp.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so `raw_fd` was not consumed and must be closed.
            unsafe {
                drop(OwnedFd::from_raw_fd(raw_fd));
            }
            return Err(err);
        }
        let stream = DirStream(dirp);
        let mut names = Vec::new();
        loop {
            // SAFETY: clearing `errno` before `readdir` distinguishes EOF from errors.
            unsafe {
                *libc::__errno_location() = 0;
            }
            // SAFETY: `stream.0` is an open `DIR*`.
            let ent = unsafe { libc::readdir(stream.0) };
            if ent.is_null() {
                // SAFETY: reading `errno` immediately after `readdir` returned NULL.
                let err_no = unsafe { *libc::__errno_location() };
                if err_no != 0 {
                    return Err(io::Error::from_raw_os_error(err_no));
                }
                break;
            }
            // SAFETY: `ent` is non-null and `d_name` is NUL-terminated.
            let bytes = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()).to_bytes() };
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(OsStr::from_bytes(bytes).to_os_string());
        }
        Ok(names)
    }

    /// 相对当前目录句柄以 `O_PATH | O_NOFOLLOW | O_CLOEXEC` 钉住单个条目，
    /// 保持内核 inode 引用以阻止改名前后发生 inode 号复用（支持文件、软链接、目录与特殊文件）。
    pub fn pin_entry(&self, name: &OsStr) -> io::Result<PinnedNode> {
        let cname = single_basename(name)?;
        // SAFETY: `self.fd` is an open directory fd; `cname` is a single basename C string.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw >= 0` is newly opened and exclusively owned here.
        Ok(PinnedNode {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
        })
    }

    /// 相对两个已钉住目录句柄执行 Linux `renameat2(..., RENAME_NOREPLACE)`：
    /// 目标无论为普通文件、符号链接、空目录还是非空目录均以 `AlreadyExists` 拒绝，绝不覆盖。
    pub fn rename_noreplace(
        &self,
        old_name: &OsStr,
        new_dir: &Self,
        new_name: &OsStr,
    ) -> io::Result<()> {
        let c_old = single_basename(old_name)?;
        let c_new = single_basename(new_name)?;
        // SAFETY: both fds are open directory descriptors and both names are single-component C strings.
        let rc = unsafe {
            libc::renameat2(
                self.fd.as_raw_fd(),
                c_old.as_ptr(),
                new_dir.fd.as_raw_fd(),
                c_new.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// 相对当前目录句柄删除单个非目录条目（普通文件或符号链接本身，绝不跟软链接）。
    pub fn unlink_file(&self, name: &OsStr) -> io::Result<()> {
        let cname = single_basename(name)?;
        // SAFETY: `self.fd` is an open directory fd and `cname` is a single basename C string.
        let rc = unsafe { libc::unlinkat(self.fd.as_raw_fd(), cname.as_ptr(), 0) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// 相对当前目录句柄删除单个空目录（`AT_REMOVEDIR`，绝不跟软链接且非空时原子失败）。
    pub fn unlink_dir(&self, name: &OsStr) -> io::Result<()> {
        let cname = single_basename(name)?;
        // SAFETY: `self.fd` is an open directory fd and `cname` is a single basename C string.
        let rc = unsafe { libc::unlinkat(self.fd.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl PinnedNode {
    pub fn stat(&self) -> io::Result<DirStat> {
        stat_raw_fd(self.fd.as_raw_fd())
    }
}

fn fchmod_private(fd: RawFd) -> io::Result<()> {
    // SAFETY: `libc::stat` is plain C data; zero-initialization is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open directory descriptor and `st` is writable.
    if unsafe { libc::fstat(fd, &raw mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let cur = st.st_mode & 0o7777;
    let tightened = cur & 0o700;
    if tightened != cur {
        // SAFETY: `fd` is a valid open directory descriptor owned by the caller.
        if unsafe { libc::fchmod(fd, tightened) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
