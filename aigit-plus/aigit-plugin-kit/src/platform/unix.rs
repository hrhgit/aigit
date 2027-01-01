//! Unix 平台专有实现（由 `platform/mod.rs` 按 `#[cfg(unix)]` 载入）。

use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub fn git_program() -> PathBuf {
    "git".into()
}

pub fn shell_program() -> PathBuf {
    "sh".into()
}

pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for `buf.len()` writable bytes during the call.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

pub fn find_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let p = dir.join(name);
    is_executable_file(&p).then_some(p)
}

pub fn on_path_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| find_in_dir(&dir, name))
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && can_execute(&meta))
}

pub(super) fn can_execute(meta: &Metadata) -> bool {
    (meta.permissions().mode() & 0o111) != 0
}

pub fn fallback_home() -> Option<PathBuf> {
    None
}

pub fn system_git_config() -> Option<PathBuf> {
    Some(PathBuf::from("/etc/gitconfig"))
}

pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
    Some(path.to_path_buf())
}

pub fn is_system_path_alias(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let var = Path::new("/var");
        path == var
            && std::fs::canonicalize(var).is_ok_and(|real| real == Path::new("/private/var"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

pub fn detach(cmd: &mut Command) {
    cmd.process_group(0);
}

/// 这里起的程序只拿到交给它的标准输入输出，没别的要做。
pub fn keep_std_handles() {}

pub struct ProcessGroup {
    pgid: libc::pid_t,
}

pub fn spawn_in_group(cmd: &mut Command) -> io::Result<(Child, ProcessGroup)> {
    cmd.process_group(0);
    let child = cmd.spawn()?;
    let pgid = valid_pid(child.id()).unwrap_or(0);
    Ok((child, ProcessGroup { pgid }))
}

impl ProcessGroup {
    pub fn finish(&self, child: &mut Child, grace: Duration) -> io::Result<()> {
        stop_group(self.pgid, Some(child), grace)?;
        child.wait().map(|_| ())
    }

    pub fn kill_tree(&mut self, child: &mut Child) -> io::Result<()> {
        if self.pgid > 1 {
            // SAFETY: `self.pgid > 1`, so `-pgid < -1` targets only the child's process group.
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        Ok(())
    }
}

/// 已经持有原工作进程的互斥锁，接管它留下的一组测试进程。
pub fn finish_orphan_group(id: u32, started_at: i64, grace: Duration) -> io::Result<()> {
    let Some(pgid) = valid_pid(id) else {
        return Ok(());
    };
    if started_at > 0
        && let Ok(stat) = std::fs::read_to_string("/proc/stat")
        && let Some(boot) = stat.lines().find_map(|line| line.strip_prefix("btime "))
        && boot
            .trim()
            .parse::<i64>()
            .is_ok_and(|time| started_at < time)
    {
        return Ok(());
    }
    stop_group(pgid, None, grace)
}

/// 只操作指定组。组长退出后，其余组员仍可按组号回收。
fn stop_group(pgid: libc::pid_t, mut child: Option<&mut Child>, grace: Duration) -> io::Result<()> {
    // SAFETY: getpgrp takes no arguments. Never target all processes or our own group.
    if pgid <= 1 || pgid == unsafe { libc::getpgrp() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "无效的子进程组",
        ));
    }
    let signal = |sig| {
        // SAFETY: -pgid < -1 targets only this process group.
        if unsafe { libc::kill(-pgid, sig) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        if error.raw_os_error() == Some(libc::EPERM)
            && super::group_macos::group_finished(pgid as u32)?
        {
            return Ok(false);
        }
        Err(error)
    };
    if !signal(libc::SIGTERM)? {
        return Ok(());
    }
    let start = Instant::now();
    loop {
        // A zombie leader still keeps its group alive until we reap it.
        if let Some(child) = child.as_deref_mut() {
            child.try_wait()?;
        }
        if !signal(0)? {
            return Ok(());
        }
        if start.elapsed() >= grace {
            return signal(libc::SIGKILL).map(|_| ());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn create_private_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

pub fn same_inode(file: &File, path: &Path) -> io::Result<bool> {
    let fm = file.metadata()?;
    let pm = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if pm.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(fm.dev() == pm.dev() && fm.ino() == pm.ino())
}

pub fn open_for_lock_probe(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).open(path)
}

pub fn is_sharing_violation(_err: &io::Error) -> bool {
    false
}

pub fn is_transient_fs_lock_error(_err: &io::Error) -> bool {
    false
}

pub fn file_inode(meta: &Metadata) -> u64 {
    meta.ino()
}

pub fn file_stamp(path: &Path) -> Option<super::FileStamp> {
    let m = std::fs::metadata(path).ok()?;
    let modified = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(super::FileStamp {
        id: super::FileIdentity::new(m.dev(), m.ino()),
        len: m.len(),
        modified,
    })
}

pub fn stderr_is_file(path: &Path) -> bool {
    let Some(target) = super::file_identity(path) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `STDERR_FILENO` is fd 2 and `st` points to valid writable storage.
    if unsafe { libc::fstat(libc::STDERR_FILENO, &mut st) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    let id = super::FileIdentity::new(st.st_dev as u64, st.st_ino as u64);
    id == target
}

pub fn set_executable(path: &Path) -> io::Result<()> {
    let mode = std::fs::metadata(path)?.permissions().mode();
    std::fs::set_permissions(path, Permissions::from_mode(mode | 0o111))
}

fn valid_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|&p| p > 0)
}

pub fn kill_pid(pid: u32) -> bool {
    valid_pid(pid).is_some_and(|p| {
        // SAFETY: `p > 0` targets only that single process, never 0 or -1.
        unsafe { libc::kill(p, libc::SIGKILL) == 0 }
    })
}

pub fn terminate_pid(pid: u32) -> bool {
    valid_pid(pid).is_some_and(|p| {
        // SAFETY: `p > 0` targets only that single process, never 0 or -1.
        unsafe { libc::kill(p, libc::SIGTERM) == 0 }
    })
}

pub fn is_process_alive(pid: u32) -> bool {
    let Some(p) = valid_pid(pid) else {
        return false;
    };
    // Linux 上读 `/proc/<pid>/stat` 顺便排除僵尸（Z）和已死（X）进程。
    let stat_path = format!("/proc/{pid}/stat");
    if let Ok(stat) = std::fs::read_to_string(&stat_path)
        && let Some((_, after_comm)) = stat.rsplit_once(')')
        && let Some(state) = after_comm.split_whitespace().next()
    {
        return state != "Z" && state != "X";
    }
    // SAFETY: `p > 0`, signal 0 performs existence/permission check only.
    let rc = unsafe { libc::kill(p, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 非阻塞连接 Unix 域套接字并在 `timeout` 内经 `poll` 等待就绪，无分离线程泄漏。
fn connect_local_socket(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `sockaddr_un` is plain C data; zero-initialization is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("本机套接字路径无效或过长：{}", path.display()),
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // SAFETY: `bytes.len() < addr.sun_path.len()`, leaving trailing NUL intact.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }

    // SAFETY: standard POSIX socket creation.
    let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw_fd >= 0` is newly created and exclusively owned here.
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let fd = owned.as_raw_fd();

    // Set FD_CLOEXEC and O_NONBLOCK.
    // SAFETY: `fd` is a valid open socket descriptor.
    let clo = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if clo >= 0 {
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, clo | libc::FD_CLOEXEC);
        }
    }
    let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if orig_flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }

    let socklen =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: `addr` is properly initialized for `socklen` bytes.
    let rc = unsafe { libc::connect(fd, (&raw const addr).cast::<libc::sockaddr>(), socklen) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(err);
        }
        wait_connect(fd, timeout)?;
    }

    // Restore blocking mode before handing the fd to `UnixStream`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UnixStream::from(owned))
}

fn wait_connect(fd: libc::c_int, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "连接超时"));
        }
        let ms = left.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` points to one valid `pollfd` struct.
        let pr = unsafe { libc::poll(&mut pfd, 1, ms) };
        if pr == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "连接超时"));
        }
        if pr < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        let mut so_err: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `so_err` is valid writable storage of size `len`.
        let gr = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut so_err).cast::<libc::c_void>(),
                &mut len,
            )
        };
        if gr < 0 {
            return Err(io::Error::last_os_error());
        }
        if so_err != 0 {
            return Err(io::Error::from_raw_os_error(so_err));
        }
        return Ok(());
    }
}

pub fn local_socket_connectable(path: &Path, timeout: Duration) -> bool {
    if !path.exists() {
        return false;
    }
    connect_local_socket(path, timeout).is_ok()
}

pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
    let mut stream = connect_local_socket(path, timeout)?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(bytes)?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
    (
        OsString::from("sh"),
        vec!["-c".into(), format!("sleep {secs}")],
    )
}

pub fn grandchild_sleep_command(pid_file: &Path, secs: u32) -> Option<(OsString, Vec<String>)> {
    let script = format!("sleep {secs} &\necho $! > '{}'\nwait\n", pid_file.display());
    Some((OsString::from("sh"), vec!["-c".into(), script]))
}

pub struct TestLocalSocket {
    _listener: UnixListener,
    path: PathBuf,
}

impl Drop for TestLocalSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn bind_test_local_socket(path: &Path) -> Option<TestLocalSocket> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)
        .unwrap_or_else(|e| panic!("bind test socket {}: {e}", path.display()));
    Some(TestLocalSocket {
        _listener: listener,
        path: path.to_path_buf(),
    })
}
