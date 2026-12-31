//! 共用代码里唯一能写操作系统专有做法的模块：找 git 与 PATH 可执行文件、后台起进程、
//! 进程组/进程树生命周期、进程存活与终止、本机 Unix 域套接字、私密文件权限与 Windows 路径规范化。

#[cfg(unix)]
#[path = "unix.rs"]
mod imp;

#[cfg(windows)]
#[path = "windows.rs"]
mod imp;

#[cfg(unix)]
pub use imp::finish_orphan_group;

mod dirfs;
mod exe;
mod procs;
mod run;
mod space;
mod wsl;

pub use dirfs::{
    DirFd, DirStat, EntryType, PinnedNode, is_symlink_or_not_dir_error, supports_pinned_dir_ops,
};
pub use exe::{
    ExeFingerprint, ExeStatus, ExeWatch, PLUGIN_LAUNCHER_ENV, invoked_exe, plugin_launcher,
};
pub use procs::{
    ProcessInfo, ProcessIssue, ProcessTable, complete_process_table, is_wsl, list_processes,
    probe_process_table, read_process_table, read_process_table_for_uid, supports_process_table,
};
pub use run::{TimedOutput, run_with_timeout};
pub use space::{FileDiskInfo, FsSpace, file_disk_info, fs_space};
pub use wsl::{WslShare, path_in_wsl, wsl_command, wsl_share};

use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{
    Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio,
};
use std::sync::OnceLock;
use std::time::Duration;

/// 每个程序启动时第一件事：自己的标准输入输出不交给自己起的程序（Windows 上才有事做，
/// 见 `windows.rs` 的同名函数）。插件经 [`crate::version::handle`] 调到。
pub fn keep_std_handles() {
    imp::keep_std_handles();
}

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

/// 用 POSIX shell 跑 `script`：`args` 为空时直接 `sh -c <script>`；有参数时按 git 的
/// `GIT_SSH_COMMAND` 做法拼成 `sh -c '<script> "$@"' <script> <args…>`（第 0 个参数是 `script`）。
pub fn shell_command(script: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(shell_program());
    if args.is_empty() {
        cmd.args(["-c", script]);
    } else {
        cmd.args(["-c", &format!("{script} \"$@\""), script]);
        cmd.args(args);
    }
    cmd
}

/// 本机主机名（去掉首尾空白，排除含换行或 NUL 的异常值）。
pub fn hostname() -> Option<String> {
    imp::hostname()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
}

/// Whether the platform requires and the file has executable permission bits.
pub(crate) fn can_execute(meta: &std::fs::Metadata) -> bool {
    imp::can_execute(meta)
}

/// 在单个绝对目录 `dir` 里找名为 `name` 的可执行文件（Unix 检查可执行位，Windows 按 `PATHEXT` 与无扩展名脚本查找）。
pub fn find_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || !dir.is_absolute() {
        return None;
    }
    imp::find_in_dir(dir, name)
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

/// Whether a symlink is an operating-system path alias that is safe to cross
/// while validating an application home directory.
pub fn is_system_path_alias(path: &Path) -> bool {
    imp::is_system_path_alias(path)
}

/// 去掉 Windows `\\?\` / `\\?\UNC\` 前缀并把反斜杠转为正斜杠（供跨平台代码与测试共用）。
pub fn normalize_windows_verbatim(text: &str) -> String {
    let stripped = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    stripped.replace('\\', "/")
}

/// 常驻程序交接。Unix 保留服务管理器跟踪的 PID。
pub fn replace_process(cmd: &mut Command) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec())
    }
    #[cfg(windows)]
    {
        imp::detach(cmd);
        cmd.spawn().map(|_| ())
    }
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
    crate::fsutil::trim_log_if_large(
        log,
        crate::fsutil::DEFAULT_LOG_MAX,
        crate::fsutil::DEFAULT_LOG_KEEP,
    );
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
    let mut child = cmd.spawn()?;
    let id = child.id();
    // 子进程结束时回收：常驻的调用方不回收会攒下僵尸；短命的先退出，由 init 回收。
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(id)
}

/// 独立成组的子进程：Unix 上自成进程组（`process_group(0)`），Windows 上放进 Job Object
/// （`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），调用 [`Self::kill_tree`] 可整棵进程树一起杀掉。
pub struct ProcessGroupChild {
    child: Child,
    group: imp::ProcessGroup,
}

impl ProcessGroupChild {
    /// 启动 `cmd` 并让它独立成组。
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        let (child, group) = imp::spawn_in_group(cmd)?;
        Ok(Self { child, group })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    /// 收回本次启动的整组进程，包括主命令已经退出时留下的后台进程。
    /// 调用方先保存主命令的退出结果，收尾不会改变它。
    pub fn finish(mut self, grace: Duration) -> io::Result<()> {
        self.group.finish(&mut self.child, grace)
    }

    /// Windows 启动器在收到一个字节之前不执行用户命令。先确认已加入作业，
    /// 避免命令在分组之前已派生出不受管理的子进程。
    #[cfg(windows)]
    pub fn start_gated(cmd: &mut Command) -> io::Result<Self> {
        use std::io::Write;
        let mut child = Self::spawn(cmd.stdin(Stdio::piped()))?;
        let start = child
            .group
            .require_job()
            .and_then(|()| child.take_stdin().expect("piped stdin").write_all(&[1]));
        if let Err(error) = start {
            let _ = child.kill_tree();
            return Err(error);
        }
        Ok(child)
    }

    /// 强行终止该进程及其整个进程组/作业对象里的子孙进程，并回收直接子进程句柄。
    pub fn kill_tree(&mut self) -> io::Result<()> {
        self.group.kill_tree(&mut self.child)
    }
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

/// 现有文件或目录在系统上的稳定身份（Unix 为设备号与 inode，Windows 为卷序列号与文件索引）；
/// 文件被原子替换时会变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileIdentity {
    a: u64,
    b: u64,
}

impl FileIdentity {
    pub(crate) fn new(a: u64, b: u64) -> Self {
        Self { a, b }
    }
}

/// 文件或目录的身份、字节长度与修改时间戳，用于零子进程感知配置文件变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileStamp {
    pub id: FileIdentity,
    pub len: u64,
    pub modified: u128,
}

/// 读取 `path` 的文件戳（不存在或不可访问时返回 `None`）。
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    imp::file_stamp(path)
}

/// 读取 `path` 的稳定文件身份（不存在或不可访问时返回 `None`）。
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    file_stamp(path).map(|s| s.id)
}

/// 当前进程的标准错误（stderr）是否正指向 `path` 同一个文件（用于避免日志重复写入）。
pub fn stderr_is_file(path: &Path) -> bool {
    imp::stderr_is_file(path)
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

/// 打开双向本地连接。调用者负责整个会话的生命周期。
#[cfg(unix)]
pub fn open_local_socket(path: &Path) -> io::Result<impl io::Read + io::Write> {
    std::os::unix::net::UnixStream::connect(path)
}

#[cfg(windows)]
pub fn open_local_socket(_path: &Path) -> io::Result<impl io::Read + io::Write> {
    Err::<std::net::TcpStream, _>(io::Error::from(io::ErrorKind::Unsupported))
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

/// 测试辅助：起一个会派生孙进程并把孙进程 PID 写进 `pid_file` 的命令（Unix 支持，Windows 返回 `None`）。
pub fn grandchild_sleep_command(pid_file: &Path, secs: u32) -> Option<(OsString, Vec<String>)> {
    imp::grandchild_sleep_command(pid_file, secs)
}

/// 测试辅助：绑定在临时路径上的本机监听套接字，`Drop` 时自动清理文件。
pub struct TestLocalSocket {
    _inner: imp::TestLocalSocket,
}

/// 测试辅助：在 `path` 上绑定本机监听套接字；非 Unix 平台返回 `None`。
pub fn bind_test_local_socket(path: &Path) -> Option<TestLocalSocket> {
    imp::bind_test_local_socket(path).map(|_inner| TestLocalSocket { _inner })
}

/// Current effective user ID on Unix-like systems.
#[cfg(unix)]
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Run a read-only helper after an explicit macOS administrator authorization prompt.
/// Other platforms return `Unsupported` until they have an equivalent public API.
pub fn run_with_admin(exe: &Path, args: &[&str]) -> io::Result<Output> {
    #[cfg(target_os = "macos")]
    {
        let shell_quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
        let exe = exe.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "executable path is not UTF-8")
        })?;
        let command = std::iter::once(exe)
            .chain(args.iter().copied())
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ");
        let applescript = format!(
            "do shell script \"{}\" with administrator privileges",
            command.replace('\\', "\\\\").replace('"', "\\\"")
        );
        Command::new("/usr/bin/osascript")
            .args(["-e", &applescript])
            .output()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (exe, args);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// 正常返回和 process::exit 都由 C 运行库执行退出回调。
pub(crate) fn at_exit(callback: extern "C" fn()) {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
    }
    // SAFETY: callback 是具有静态生存期的无参 C 函数。
    assert_eq!(unsafe { atexit(callback) }, 0);
}
