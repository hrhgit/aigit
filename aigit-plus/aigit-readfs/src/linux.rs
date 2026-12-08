//! Linux：用 FUSE 把目录照穿着挂出来。aigit-readfs 里所有只有 Linux 才有的代码都在这里。
//!
//! 挂载、卸载走 `fusermount3`（不要 root）。编号和路径的对应在 `nodes.rs`，记录在
//! `record.rs`；这里只把每个请求照原样转给原目录里的同一个路径，顺手记一笔。

use crate::nodes::{Nodes, ROOT};
use crate::record::{Kind, Recorder};
use crate::{Error, Result};
use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags,
    Generation, INodeNo, InitFlags, KernelConfig, LockOwner, MountOption, OpenAccMode, OpenFlags,
    RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry,
    ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow, WriteFlags,
};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, DirEntryExt, FileExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 内核缓存属性和名字多久。改动都经过这一层，缓存不会和原目录对不上；
/// 别人绕开挂载点直接改原目录时，最多晚这么久看到。
const TTL: Duration = Duration::from_secs(1);

fn unsupported(why: String) -> Error {
    Error::new("unsupported", why)
}

/// 挂载、卸载用的程序：和 fuser 一样先认 `FUSERMOUNT_PATH`，再找 `fusermount3`、`fusermount`。
fn fusermount() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FUSERMOUNT_PATH") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    ["fusermount3", "fusermount"].iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    })
}

pub fn check() -> Result<()> {
    if let Err(e) = OpenOptions::new().read(true).write(true).open("/dev/fuse") {
        return Err(unsupported(format!(
            "打不开 /dev/fuse（{e}）：这台机器没有 FUSE，或者没有权限用它"
        )));
    }
    if fusermount().is_none() {
        return Err(unsupported(
            "找不到 fusermount3 或 fusermount（装 fuse3 包），不用 root 挂不上".into(),
        ));
    }
    Ok(())
}

/// 每个用户一份放挂载点的目录，只有自己能进。
pub fn base_dir() -> Result<PathBuf> {
    // SAFETY: geteuid 不会失败，也不碰内存。
    let uid = unsafe { libc::geteuid() };
    let base = std::env::temp_dir().join(format!("aigit-readfs-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&base) {
        Ok(()) => Ok(base),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(base),
        Err(e) => Err(crate::slots::io_error(&base, e)),
    }
}

/// `/proc/self/mountinfo` 里有没有挂在 `mountpoint` 上的。
pub fn is_mounted(mountpoint: &Path) -> Result<bool> {
    let info = std::fs::read("/proc/self/mountinfo")
        .map_err(|e| crate::slots::io_error(Path::new("/proc/self/mountinfo"), e))?;
    let want = mountpoint.as_os_str().as_bytes();
    Ok(info
        .split(|&b| b == b'\n')
        .filter_map(|line| line.split(|&b| b == b' ').nth(4))
        .any(|field| unescape(field) == want))
}

/// mountinfo 把空格等写成 `\040` 这样的八进制。
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let oct = field.get(i + 1..i + 4).filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (field[i], oct) {
            (b'\\', Some(d)) => {
                out.push(d.iter().fold(0u8, |acc, c| acc.wrapping_mul(8) + (c - b'0')));
                i += 4;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// 懒卸载：马上从路径上拿掉，还在用的进程用完再断开。
pub fn force_unmount(mountpoint: &Path) -> Result<()> {
    let prog = fusermount().ok_or_else(|| unsupported("找不到 fusermount3".into()))?;
    let out = Command::new(&prog)
        .args(["-u", "-z", "--"])
        .arg(mountpoint)
        .output()
        .map_err(|e| crate::slots::io_error(&prog, e))?;
    if out.status.success() || !is_mounted(mountpoint)? {
        return Ok(());
    }
    Err(Error::new(
        "unmount",
        format!(
            "卸不掉 {}：{}",
            mountpoint.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    ))
}

/// 命令的退出码；被信号杀掉时照 shell 的习惯是 128 加信号号，并给出信号号。
pub fn exit_code(status: &std::process::ExitStatus) -> (i32, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => (code, None),
        (None, Some(sig)) => (128 + sig, Some(sig)),
        (None, None) => (1, None),
    }
}

pub struct Session(BackgroundSession);

pub fn mount(source: &Path, mountpoint: &Path, recorder: Arc<Recorder>) -> Result<Session> {
    let fs = Fs {
        root: source.to_path_buf(),
        nodes: Nodes::default(),
        files: Mutex::default(),
        dirs: Mutex::default(),
        next_fh: AtomicU64::new(1),
        rec: recorder,
    };
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("aigit-readfs".into()),
        MountOption::Subtype("aigit-readfs".into()),
        MountOption::DefaultPermissions,
    ];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    config.n_threads = Some(threads);
    config.clone_fd = true;
    fuser::spawn_mount(fs, mountpoint, &config)
        .map(Session)
        .map_err(|e| Error::new("mount", format!("挂不上 {}：{e}", mountpoint.display())))
}

impl Session {
    /// 卸载；有进程还在用、只能懒卸载时返回 `true`。
    pub fn unmount(self, mountpoint: &Path) -> Result<bool> {
        match self.0.umount_and_join() {
            Ok(()) => Ok(false),
            Err(_) if !is_mounted(mountpoint)? => Ok(true),
            Err(_) => force_unmount(mountpoint).map(|()| true),
        }
    }
}

struct DirEntry {
    ino: u64,
    kind: FileType,
    name: std::ffi::OsString,
}

struct Fs {
    root: PathBuf,
    nodes: Nodes,
    files: Mutex<HashMap<u64, Arc<File>>>,
    dirs: Mutex<HashMap<u64, Arc<Vec<DirEntry>>>>,
    next_fh: AtomicU64,
    rec: Arc<Recorder>,
}

type Res<T> = std::result::Result<T, Errno>;

fn cstr(p: &Path) -> Res<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Errno::EINVAL)
}

/// libc 调用的返回值：-1 时取 errno。
fn check_rc(rc: libc::c_int) -> Res<()> {
    if rc == -1 {
        Err(Errno::from(std::io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

impl Fs {
    /// 相对路径在原目录里的真实位置。以后写时复制就是在这里决定落到哪一层。
    fn real(&self, rel: &Path) -> PathBuf {
        self.root.join(rel)
    }

    fn rel(&self, ino: INodeNo) -> Res<PathBuf> {
        self.nodes.path(ino.0).ok_or(Errno::ENOENT)
    }

    fn child(&self, parent: INodeNo, name: &OsStr) -> Res<PathBuf> {
        Ok(self.rel(parent)?.join(name))
    }

    fn attr(ino: u64, meta: &std::fs::Metadata) -> Res<FileAttr> {
        let mut attr = FileAttr::try_from(meta).map_err(|_| Errno::EIO)?;
        attr.ino = INodeNo(ino);
        Ok(attr)
    }

    /// 新出现或刚找到的路径：发编号，回给内核。
    fn entry(&self, rel: &Path, reply: ReplyEntry) {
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

    fn file(&self, fh: FileHandle) -> Res<Arc<File>> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.get(&fh.0).cloned().ok_or(Errno::EBADF)
    }

    fn keep_file(&self, file: File) -> FileHandle {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.insert(fh, Arc::new(file));
        FileHandle(fh)
    }

    /// 打开（或新建）时按读写方式记一笔。
    fn note_open(&self, rel: &Path, flags: i32) {
        let acc = OpenFlags(flags).acc_mode();
        if acc != OpenAccMode::O_WRONLY {
            self.rec.note(Kind::Read, rel);
        }
        if acc != OpenAccMode::O_RDONLY || flags & libc::O_TRUNC != 0 {
            self.rec.note(Kind::Written, rel);
        }
    }

    /// 新建的东西按调用方的 umask 定权限：我们自己进程的 umask 不该掺进来。
    fn fix_mode(&self, real: &Path, mode: u32, umask: u32) -> Res<()> {
        let want = mode & !umask & 0o7777;
        let perm = std::fs::Permissions::from_mode(want);
        std::fs::set_permissions(real, perm).map_err(Errno::from)
    }

    fn open_with(&self, real: &Path, flags: i32, create: Option<u32>) -> Res<File> {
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

    fn set_times(real: &Path, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>) -> Res<()> {
        fn spec(t: Option<TimeOrNow>) -> libc::timespec {
            let (sec, nsec) = match t {
                None => (0, libc::UTIME_OMIT),
                Some(TimeOrNow::Now) => (0, libc::UTIME_NOW),
                Some(TimeOrNow::SpecificTime(t)) => match t.duration_since(UNIX_EPOCH) {
                    Ok(d) => (d.as_secs() as i64, i64::from(d.subsec_nanos())),
                    Err(e) => {
                        let d = e.duration();
                        let back = -(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0);
                        (back, (1_000_000_000 - i64::from(d.subsec_nanos())) % 1_000_000_000)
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
            libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn do_setattr(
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

    fn list(&self, rel: &Path) -> Res<Vec<DirEntry>> {
        let real = self.real(rel);
        let mut out = vec![
            DirEntry { ino: ROOT, kind: FileType::Directory, name: ".".into() },
            DirEntry { ino: ROOT, kind: FileType::Directory, name: "..".into() },
        ];
        for entry in std::fs::read_dir(real).map_err(Errno::from)? {
            let entry = entry.map_err(Errno::from)?;
            let kind = entry
                .file_type()
                .ok()
                .and_then(FileType::from_std)
                .unwrap_or(FileType::RegularFile);
            out.push(DirEntry { ino: entry.ino(), kind, name: entry.file_name() });
        }
        Ok(out)
    }

    fn statfs_of(&self) -> Res<libc::statvfs> {
        let c = cstr(&self.root)?;
        // SAFETY: 全零的 statvfs 是合法的值，`c` 以 0 结尾，`st` 可写。
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        check_rc(unsafe { libc::statvfs(c.as_ptr(), &mut st) })?;
        Ok(st)
    }
}

/// 把 `Res` 回给内核：成功时调 `ok`，失败回错误码。
macro_rules! answer {
    ($reply:expr, $res:expr, |$v:pat_param| $ok:expr) => {
        match $res {
            Ok($v) => $ok,
            Err(e) => $reply.error(e),
        }
    };
}

impl Filesystem for Fs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        let want = InitFlags::FUSE_ASYNC_READ
            | InitFlags::FUSE_BIG_WRITES
            | InitFlags::FUSE_PARALLEL_DIROPS
            | InitFlags::FUSE_MAX_PAGES
            | InitFlags::FUSE_ATOMIC_O_TRUNC;
        // 内核不支持的就不开，照样能用，只是慢些。
        let _ = config.add_capabilities(want);
        let _ = config.set_max_write(1 << 20);
        let _ = config.set_max_readahead(1 << 20);
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let rel = match self.child(parent, name) {
            Ok(rel) => rel,
            Err(e) => return reply.error(e),
        };
        match std::fs::symlink_metadata(self.real(&rel)) {
            Ok(meta) => {
                if !meta.is_dir() {
                    self.rec.note(Kind::Stat, &rel);
                }
                let ino = self.nodes.lookup(&rel);
                answer!(reply, Self::attr(ino, &meta), |a| reply.entry(&TTL, &a, Generation(0)));
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    self.rec.note(Kind::Missing, &rel);
                }
                reply.error(e.into());
            }
        }
    }

    fn forget(&self, _req: &Request, ino: INodeNo, nlookup: u64) {
        self.nodes.forget(ino.0, nlookup);
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        let meta = match fh.and_then(|fh| self.file(fh).ok()) {
            Some(f) => f.metadata().map_err(Errno::from),
            None => self
                .rel(ino)
                .and_then(|rel| std::fs::symlink_metadata(self.real(&rel)).map_err(Errno::from)),
        };
        answer!(reply, meta.and_then(|m| Self::attr(ino.0, &m)), |a| reply.attr(&TTL, &a));
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let res = self.do_setattr(ino, mode, uid, gid, size, atime, mtime, fh);
        answer!(reply, res, |a| reply.attr(&TTL, &a));
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        let res = self.rel(ino).and_then(|rel| {
            self.rec.note(Kind::Read, &rel);
            std::fs::read_link(self.real(&rel)).map_err(Errno::from)
        });
        answer!(reply, res, |t| reply.data(t.as_os_str().as_bytes()));
    }

    fn mknod(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, name).and_then(|rel| {
            let real = self.real(&rel);
            let c = cstr(&real)?;
            // SAFETY: `c` 是以 0 结尾的路径。
            check_rc(unsafe { libc::mknod(c.as_ptr(), mode & !umask, libc::dev_t::from(rdev)) })?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, name).and_then(|rel| {
            let real = self.real(&rel);
            std::fs::DirBuilder::new().mode(mode).create(&real).map_err(Errno::from)?;
            self.fix_mode(&real, mode, umask)?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let res = self.child(parent, name).and_then(|rel| {
            std::fs::remove_file(self.real(&rel)).map_err(Errno::from)?;
            self.nodes.remove(&rel);
            self.rec.note(Kind::Written, &rel);
            Ok(())
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let res = self.child(parent, name).and_then(|rel| {
            std::fs::remove_dir(self.real(&rel)).map_err(Errno::from)?;
            self.nodes.remove(&rel);
            self.rec.note(Kind::Written, &rel);
            Ok(())
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn symlink(
        &self,
        _req: &Request,
        parent: INodeNo,
        link_name: &OsStr,
        target: &Path,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, link_name).and_then(|rel| {
            std::os::unix::fs::symlink(target, self.real(&rel)).map_err(Errno::from)?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<fuser::Owner>,
        reply: ReplyEmpty,
    ) {
        let res = (|| {
            let from = self.child(parent, name)?;
            let to = self.child(newparent, newname)?;
            let (a, b) = (cstr(&self.real(&from))?, cstr(&self.real(&to))?);
            // SAFETY: 两个都是以 0 结尾的路径；renameat2 不认得的标志自己报 EINVAL。
            check_rc(unsafe {
                libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), flags.bits())
            })?;
            if flags.contains(RenameFlags::RENAME_EXCHANGE) {
                self.nodes.exchange(&from, &to);
            } else {
                self.nodes.rename(&from, &to);
            }
            self.rec.note(Kind::Written, &from);
            self.rec.note(Kind::Written, &to);
            Ok(())
        })();
        answer!(reply, res, |()| reply.ok());
    }

    fn link(
        &self,
        _req: &Request,
        ino: INodeNo,
        newparent: INodeNo,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        let res = (|| {
            let from = self.rel(ino)?;
            let to = self.child(newparent, newname)?;
            std::fs::hard_link(self.real(&from), self.real(&to)).map_err(Errno::from)?;
            self.rec.note(Kind::Written, &to);
            Ok(to)
        })();
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        let res = self.rel(ino).and_then(|rel| {
            let file = self.open_with(&self.real(&rel), flags.0, None)?;
            self.note_open(&rel, flags.0);
            Ok(self.keep_file(file))
        });
        answer!(reply, res, |fh| reply.opened(fh, FopenFlags::empty()));
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let res = self.file(fh).and_then(|f| {
            let mut buf = vec![0u8; size as usize];
            let mut got = 0;
            while got < buf.len() {
                match f.read_at(&mut buf[got..], offset + got as u64) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(Errno::from(e)),
                }
            }
            buf.truncate(got);
            Ok(buf)
        });
        answer!(reply, res, |buf| reply.data(&buf));
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let res = self
            .file(fh)
            .and_then(|f| f.write_all_at(data, offset).map_err(Errno::from));
        answer!(reply, res, |()| reply.written(data.len() as u32));
    }

    fn flush(&self, _req: &Request, _ino: INodeNo, _fh: FileHandle, _lo: LockOwner, reply: ReplyEmpty) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).remove(&fh.0);
        reply.ok();
    }

    fn fsync(&self, _req: &Request, _ino: INodeNo, fh: FileHandle, datasync: bool, reply: ReplyEmpty) {
        let res = self.file(fh).and_then(|f| {
            if datasync { f.sync_data() } else { f.sync_all() }.map_err(Errno::from)
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let res = self.rel(ino).and_then(|rel| {
            let entries = self.list(&rel)?;
            self.rec.note(Kind::Listed, &rel);
            let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
            let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
            dirs.insert(fh, Arc::new(entries));
            Ok(FileHandle(fh))
        });
        answer!(reply, res, |fh| reply.opened(fh, FopenFlags::empty()));
    }

    fn readdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let entries = self.dirs.lock().unwrap_or_else(|e| e.into_inner()).get(&fh.0).cloned();
        let Some(entries) = entries else {
            return reply.error(Errno::EBADF);
        };
        for (i, e) in entries.iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(e.ino), i as u64 + 1, e.kind, &e.name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(&self, _req: &Request, _ino: INodeNo, fh: FileHandle, _f: OpenFlags, reply: ReplyEmpty) {
        self.dirs.lock().unwrap_or_else(|e| e.into_inner()).remove(&fh.0);
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        answer!(reply, self.statfs_of(), |s| reply.statfs(
            s.f_blocks,
            s.f_bfree,
            s.f_bavail,
            s.f_files,
            s.f_ffree,
            s.f_bsize as u32,
            s.f_namemax as u32,
            s.f_frsize as u32,
        ));
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        _kill_suid_gid: bool,
        _owner: fuser::Owner,
        reply: ReplyCreate,
    ) {
        let res = (|| {
            let rel = self.child(parent, name)?;
            let real = self.real(&rel);
            let existed = std::fs::symlink_metadata(&real).is_ok();
            let file = self.open_with(&real, flags, Some(mode))?;
            if !existed {
                self.fix_mode(&real, mode, umask)?;
            }
            self.note_open(&rel, flags);
            self.rec.note(Kind::Written, &rel);
            let attr = Self::attr(self.nodes.lookup(&rel), &file.metadata().map_err(Errno::from)?)?;
            Ok((attr, self.keep_file(file)))
        })();
        answer!(reply, res, |(attr, fh)| reply.created(
            &TTL,
            &attr,
            Generation(0),
            fh,
            FopenFlags::empty()
        ));
    }

    fn fallocate(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        length: u64,
        mode: i32,
        reply: ReplyEmpty,
    ) {
        let res = self.file(fh).and_then(|f| {
            // SAFETY: fd 在 `f` 活着时一直有效。
            check_rc(unsafe {
                libc::fallocate(f.as_raw_fd(), mode, offset as libc::off_t, length as libc::off_t)
            })
        });
        answer!(reply, res, |()| reply.ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_escapes() {
        assert_eq!(unescape(br"/tmp/a\040b"), b"/tmp/a b");
        assert_eq!(unescape(br"/tmp/x\\y"), br"/tmp/x\\y");
        assert_eq!(unescape(b"/plain"), b"/plain");
    }
}
