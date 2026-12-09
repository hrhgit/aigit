//! 共用代码里唯一能写操作系统专有做法的文件：找 git 与 PATH 可执行文件、后台起进程、
//! 进程存活与终止、本机 Unix 域套接字、私密文件权限与 Windows 路径规范化。

use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

/// 后台进程日志超过这么大就清空重写（1 MiB）。
const LOG_MAX: u64 = 1 << 20;

/// 要跑的 git 程序。
pub fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(imp::git_program)
}

/// 解析某个程序的真实磁盘路径（带路径分隔符直接核对文件，否则查 `PATH`）。
pub fn resolve_program(program: &Path) -> Option<PathBuf> {
    if program.components().count() > 1 {
        program.is_file().then(|| program.to_path_buf())
    } else {
        program.to_str().and_then(on_path)
    }
}

/// 要跑的 POSIX shell（Unix 上为 `sh`，Windows 上优先找 PATH 或 Git for Windows 自带的 `sh.exe`）。
pub fn shell_program() -> PathBuf {
    imp::shell_program()
}

/// 在 `PATH` 上找名为 `name` 的可执行文件（Unix 检查可执行位，Windows 按 `PATHEXT` 查找）。
pub fn on_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    imp::on_path_in(name, &path_var)
}

/// 在给定 `path_var` 目录列表里找可执行文件（便于测试传入独立 `PATH` 而不改全局环境）。
pub fn on_path_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    imp::on_path_in(name, path_var)
}

/// 当前用户的家目录（优先读 `HOME`，方便测试指向临时目录；Windows 回退 `HOMEDRIVE`+`HOMEPATH` / `USERPROFILE`）。
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(imp::fallback_home)
}

/// 系统级 git 配置文件路径（Unix 为 `/etc/gitconfig`；Windows 返回 `None`）。
pub fn system_git_config() -> Option<PathBuf> {
    imp::system_git_config()
}

/// 把 `canonicalize()` 得到的路径转为与 `git rev-parse --path-format=absolute` 一致的形式：
/// Windows 上去掉 `\\?\`（含 `\\?\UNC\`）并统一为正斜杠；非 Windows 原样返回。
pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
    imp::git_printed_path(path)
}

/// 去掉 Windows `\\?\` / `\\?\UNC\` 前缀并把反斜杠转为正斜杠（供跨平台代码与测试共用）。
pub fn normalize_windows_verbatim(text: &str) -> String {
    let stripped = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    stripped.replace('\\', "/")
}

/// 在后台起 `exe args…`：比叫它的程序活得久，不占调用者的标准输入输出（Windows 上会清掉
/// 自身标准句柄的 `HANDLE_FLAG_INHERIT`，免得管道被子进程拉着不关）。启动前自动清掉指路的
/// git 环境变量和 hook 上下文变量（`LOCATION_VARS` + `HOOK_ENV_VARS`），再应用调用方显式
/// 给出的 `envs`。输出接在 `log` 后面。返回新进程的 PID。
pub fn spawn_detached(
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    log: &Path,
    envs: &[(&str, &OsStr)],
) -> io::Result<u32> {
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
        File::create(log)?;
    }
    let out = File::options().create(true).append(true).open(log)?;
    let mut cmd = Command::new(exe);
    crate::aigit::clear_detached_env(&mut cmd);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(out.try_clone()?)
        .stdout(out)
        .envs(envs.iter().copied());
    imp::detach(&mut cmd);
    cmd.spawn().map(|child| child.id())
}

/// 创建一个仅当前用户可读写的私密文件（Unix 上权限 0600），已存在时清空重写。
/// Windows 上沿用父目录 NTFS ACL，不额外调用外部权限工具。
pub fn create_private_file(path: &Path) -> io::Result<File> {
    imp::create_private_file(path)
}

/// 打开着的 `file` 和路径 `path` 是否指向同一个普通文件（同设备、同 inode 且 `path` 不是符号链接）。
/// 用于可被并发删除的锁文件防 `unlink` 竞态（`flock` 锁分裂）。
pub fn same_inode(file: &File, path: &Path) -> io::Result<bool> {
    imp::same_inode(file, path)
}

/// 打开锁文件供只读探测 `try_lock` 使用（Windows 上 `LockFileEx` 需带写权限打开）。
pub(crate) fn open_for_lock_probe(path: &Path) -> io::Result<File> {
    imp::open_for_lock_probe(path)
}

/// 某次 IO 错误是否属于平台上的短暂文件共享/锁冲突（Windows `ERROR_SHARING_VIOLATION`
/// / `ERROR_LOCK_VIOLATION`）。
pub fn is_sharing_violation(err: &io::Error) -> bool {
    imp::is_sharing_violation(err)
}

/// 改名/删文件遇到短暂共享冲突时是否应该退避重试：仅在 Windows 上对共享冲突或
/// `PermissionDenied` 重试；Unix 上一律不重试（避免 `EACCES` 空睡 115ms）。
pub fn is_transient_fs_lock_error(err: &io::Error) -> bool {
    imp::is_transient_fs_lock_error(err)
}

/// 文件的系统 inode 号（Unix 返回 `ino`，Windows 返回 `0`），供缓存识别原子替换。
pub fn file_inode(meta: &Metadata) -> u64 {
    imp::file_inode(meta)
}

/// 给脚本或程序文件加上可执行权限（Unix 在原有权限位上 `| 0o111`，Windows 无操作）。
pub fn set_executable(path: &Path) -> io::Result<()> {
    imp::set_executable(path)
}

/// 强制杀掉一个进程（Unix 系统调用 `kill(SIGKILL)`，Windows `TerminateProcess`）。
/// `pid == 0` 直接返回 `false`，不误伤当前进程组。
pub fn kill_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::kill_pid(pid)
}

/// 请求终止一个进程（Unix 系统调用 `kill(SIGTERM)`，Windows `TerminateProcess`）。
/// `pid == 0` 直接返回 `false`。
pub fn terminate_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::terminate_pid(pid)
}

/// 进程是否还活着（既未退出，也不是僵尸进程；不启动外部 `kill` 子进程）。
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::is_process_alive(pid)
}

/// 探测本机 Unix 域套接字是否真有监听进程（非阻塞连接加超时，不起分离线程）。
/// 非 Unix 平台返回 `false`。
pub fn local_socket_connectable(path: &Path, timeout: Duration) -> bool {
    imp::local_socket_connectable(path, timeout)
}

/// 连接本机 Unix 域套接字（非阻塞连接加超时，不起分离线程），写入 `bytes` 后关闭写端。
/// 非 Unix 平台返回 `io::ErrorKind::Unsupported`。
pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
    imp::send_local_socket(path, bytes, timeout)
}

/// 测试辅助：跨平台的等待 `secs` 秒命令。
pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
    imp::sleep_command(secs)
}

/// 测试辅助：绑定在临时路径上的本机监听套接字，`Drop` 时自动清理文件。
pub struct TestLocalSocket {
    _inner: imp::TestLocalSocket,
}

/// 测试辅助：在 `path` 上绑定本机监听套接字；非 Unix 平台返回 `None`。
pub fn bind_test_local_socket(path: &Path) -> Option<TestLocalSocket> {
    imp::bind_test_local_socket(path).map(|_inner| TestLocalSocket { _inner })
}

#[cfg(unix)]
mod imp {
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
    use std::process::Command;
    use std::time::{Duration, Instant};

    pub fn git_program() -> PathBuf {
        "git".into()
    }

    pub fn shell_program() -> PathBuf {
        "sh".into()
    }

    pub fn on_path_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
        std::env::split_paths(path_var)
            .map(|dir| dir.join(name))
            .find(|p| is_executable_file(p))
    }

    fn is_executable_file(path: &Path) -> bool {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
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

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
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

        let socklen = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1)
            as libc::socklen_t;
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
        let listener = UnixListener::bind(path).ok()?;
        Some(TestLocalSocket {
            _listener: listener,
            path: path.to_path_buf(),
        })
    }
}

#[cfg(windows)]
mod imp {
    use super::on_path;
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn TerminateProcess(handle: *mut c_void, exit_code: u32) -> i32;
        fn GetExitCodeProcess(handle: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    fn pathext_list() -> Vec<String> {
        let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let exts: Vec<String> = raw
            .split(';')
            .map(str::trim)
            .filter(|s| s.starts_with('.') && s.len() > 1)
            .map(str::to_string)
            .collect();
        if exts.is_empty() {
            vec![".COM".into(), ".EXE".into(), ".BAT".into(), ".CMD".into()]
        } else {
            exts
        }
    }

    pub fn on_path_in(name: &str, path_var: &OsStr) -> Option<PathBuf> {
        let has_ext = Path::new(name).extension().is_some();
        let exts = pathext_list();
        for dir in std::env::split_paths(path_var) {
            if has_ext {
                let exact = dir.join(name);
                if exact.is_file() {
                    return Some(exact);
                }
            }
            for ext in &exts {
                let candidate = dir.join(format!("{name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if !has_ext {
                let plain = dir.join(name);
                if plain.is_file() {
                    return Some(plain);
                }
            }
        }
        None
    }

    /// Git for Windows 放在 PATH 上的 `cmd\git.exe` 只是个转手的启动器，
    /// 每次多起一个进程：找得到真的那个就直接用它。
    pub fn git_program() -> PathBuf {
        if let Some(launcher) = on_path("git.exe")
            && let Some(dir) = launcher.parent()
            && dir
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("cmd"))
            && let Some(root) = dir.parent()
        {
            for arch in ["mingw64", "clangarm64", "mingw32"] {
                let real = root.join(arch).join("bin").join("git.exe");
                if real.is_file() {
                    return real;
                }
            }
        }
        "git".into()
    }

    /// Git for Windows 带的 `sh.exe`。
    pub fn shell_program() -> PathBuf {
        if let Some(sh) = on_path("sh.exe") {
            return sh;
        }
        let git = on_path("git.exe");
        for root in git.iter().flat_map(|g| g.ancestors().skip(2).take(2)) {
            for dir in ["bin", "usr\\bin"] {
                let sh = root.join(dir).join("sh.exe");
                if sh.is_file() {
                    return sh;
                }
            }
        }
        "sh".into()
    }

    pub fn fallback_home() -> Option<PathBuf> {
        let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        if let (Some(drive), Some(path)) = (set("HOMEDRIVE"), set("HOMEPATH")) {
            let mut joined = drive;
            joined.push(path);
            let dir = PathBuf::from(joined);
            if dir.is_dir() {
                return Some(dir);
            }
        }
        set("USERPROFILE").map(PathBuf::from)
    }

    pub fn system_git_config() -> Option<PathBuf> {
        None
    }

    pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
        let text = path.to_str()?;
        Some(PathBuf::from(super::normalize_windows_verbatim(text)))
    }

    /// 不让后台进程继承我们的标准输入输出：不然等我们输出的人要一直等到它退出。
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let ours = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in ours {
            // SAFETY: 只把句柄的值交给系统，不留着它；无效的句柄调用失败，无害。
            unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }

    pub fn create_private_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
    }

    pub fn same_inode(_file: &File, path: &Path) -> io::Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(m) => Ok(!m.file_type().is_symlink()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn open_for_lock_probe(path: &Path) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).open(path)
    }

    pub fn is_sharing_violation(err: &io::Error) -> bool {
        matches!(err.raw_os_error(), Some(32 | 33))
    }

    pub fn is_transient_fs_lock_error(err: &io::Error) -> bool {
        is_sharing_violation(err) || err.kind() == io::ErrorKind::PermissionDenied
    }

    pub fn file_inode(_meta: &Metadata) -> u64 {
        0
    }

    pub fn set_executable(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    fn terminate_handle(pid: u32) -> bool {
        // SAFETY: OpenProcess/TerminateProcess/CloseHandle are standard Win32 calls.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = TerminateProcess(handle, 1) != 0;
            CloseHandle(handle);
            ok
        }
    }

    pub fn kill_pid(pid: u32) -> bool {
        terminate_handle(pid)
    }

    pub fn terminate_pid(pid: u32) -> bool {
        terminate_handle(pid)
    }

    pub fn is_process_alive(pid: u32) -> bool {
        // SAFETY: OpenProcess/GetExitCodeProcess/CloseHandle are standard Win32 calls.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE
        }
    }

    pub fn local_socket_connectable(_path: &Path, _timeout: Duration) -> bool {
        false
    }

    pub fn send_local_socket(_path: &Path, _bytes: &[u8], _timeout: Duration) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "这个平台还不支持 Unix 域套接字",
        ))
    }

    pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
        (
            OsString::from("cmd"),
            vec!["/C".into(), format!("ping -n {} 127.0.0.1 >nul", secs + 1)],
        )
    }

    pub struct TestLocalSocket;

    pub fn bind_test_local_socket(_path: &Path) -> Option<TestLocalSocket> {
        None
    }
}
