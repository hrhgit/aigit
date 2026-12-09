//! 共用代码里唯一能写操作系统专有做法的文件：找 git、后台起进程、查活、停掉。

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// 后台进程日志超过这么大就清空重写（1 MiB）。
const LOG_MAX: u64 = 1 << 20;

/// 要跑的 git 程序。
pub fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(imp::git_program)
}

/// 要跑的 POSIX shell（Unix 上为 `sh`，Windows 上优先找 PATH 或 Git for Windows 自带的 `sh.exe`）。
pub fn shell_program() -> PathBuf {
    imp::shell_program()
}

/// PATH 上叫 `name` 的文件。
pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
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

/// 让子进程脱离调用者进程组独立存活（Windows 上使用 `CREATE_NO_WINDOW |
/// CREATE_NEW_PROCESS_GROUP` 并清掉标准句柄的 `HANDLE_FLAG_INHERIT`，避免后台
/// 子进程拉住宿主 hook 管道不放）。
pub fn detach(cmd: &mut Command) {
    imp::detach(cmd);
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

/// 某次 IO 错误是否属于平台上的短暂文件共享/锁冲突（Windows `ERROR_SHARING_VIOLATION`
/// / `ERROR_LOCK_VIOLATION`），便于原子改名在无锁读者并发时短暂重试。
pub fn is_sharing_violation(err: &io::Error) -> bool {
    imp::is_sharing_violation(err)
}

/// 给脚本或程序文件加上可执行权限（Unix 设 `0o755`，Windows 无操作）。
pub fn set_executable(path: &Path) -> io::Result<()> {
    imp::set_executable(path)
}

/// 强制杀掉一个进程（Unix 发 SIGKILL，Windows 跑 `taskkill /F /PID`）。
/// `pid == 0` 直接返回 `false`，不误伤当前进程组。
pub fn kill_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::kill_pid(pid)
}

/// 请求终止一个进程（Unix 发 SIGTERM，Windows 跑 `taskkill /T /F /PID`）。
/// `pid == 0` 直接返回 `false`。
pub fn terminate_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::terminate_pid(pid)
}

/// 进程是否还活着（既未退出，也不是僵尸进程）。
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::is_process_alive(pid)
}

fn quietly(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
mod imp {
    use super::quietly;
    use std::fs::{File, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn git_program() -> PathBuf {
        "git".into()
    }

    pub fn shell_program() -> PathBuf {
        "sh".into()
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
        use std::os::unix::fs::MetadataExt;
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

    pub fn is_sharing_violation(_err: &io::Error) -> bool {
        false
    }

    pub fn set_executable(path: &Path) -> io::Result<()> {
        std::fs::set_permissions(path, Permissions::from_mode(0o755))
    }

    pub fn kill_pid(pid: u32) -> bool {
        quietly("kill", &["-s", "KILL", &pid.to_string()])
    }

    pub fn terminate_pid(pid: u32) -> bool {
        quietly("kill", &["-s", "TERM", &pid.to_string()])
    }

    pub fn is_process_alive(pid: u32) -> bool {
        // Linux 上读 `/proc/<pid>/stat` 顺便排除僵尸（Z）和已死（X）进程。
        let stat_path = format!("/proc/{pid}/stat");
        if let Ok(stat) = std::fs::read_to_string(&stat_path)
            && let Some((_, after_comm)) = stat.rsplit_once(')')
            && let Some(state) = after_comm.split_whitespace().next()
        {
            return state != "Z" && state != "X";
        }
        quietly("kill", &["-0", &pid.to_string()])
    }
}

#[cfg(windows)]
mod imp {
    use super::{on_path, quietly};
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(handle: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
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

    pub fn is_sharing_violation(err: &io::Error) -> bool {
        matches!(err.raw_os_error(), Some(32 | 33))
    }

    pub fn set_executable(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn kill_pid(pid: u32) -> bool {
        quietly("taskkill", &["/F", "/PID", &pid.to_string()])
    }

    pub fn terminate_pid(pid: u32) -> bool {
        quietly("taskkill", &["/T", "/F", "/PID", &pid.to_string()])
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
}

#[cfg(test)]
mod tests {
    use super::{
        LOG_MAX, create_private_file, detach, git_program, is_process_alive, is_sharing_violation,
        kill_pid, shell_program, spawn_detached, terminate_pid,
    };
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};

    #[test]
    fn create_private_file_and_detach_work() {
        let tmp = std::env::temp_dir().join(format!(
            "aigit-kit-priv-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("secret.txt");
        let file = create_private_file(&file_path).unwrap();
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(!is_sharing_violation(&std::io::Error::from(
            std::io::ErrorKind::NotFound
        )));

        let mut cmd = std::process::Command::new(git_program());
        cmd.arg("--version");
        detach(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success());

        let sh_out = std::process::Command::new(shell_program())
            .args(["-c", "printf ok"])
            .output()
            .unwrap();
        assert!(sh_out.status.success());
        assert_eq!(sh_out.stdout, b"ok");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pid_zero_is_never_alive_or_killed() {
        assert!(!is_process_alive(0));
        assert!(!kill_pid(0));
        assert!(!terminate_pid(0));
        assert!(is_process_alive(std::process::id()));
    }

    #[test]
    fn spawn_detached_creates_log_truncates_oversized_and_lifecycle() {
        const SLEEP_CHILD: &str = "AIGIT_KIT_DETACHED_SLEEP";
        if let Ok(marker) = std::env::var(SLEEP_CHILD) {
            println!("marker={marker}");
            std::thread::sleep(Duration::from_secs(30));
            return;
        }

        let tmp = std::env::temp_dir().join(format!(
            "aigit-kit-platform-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let log = tmp.join("nested").join("daemon.log");

        // 1. Spawn a short-lived detached process (git --version), verify parent dir + output.
        let pid = spawn_detached(
            git_program(),
            &["--version"],
            &std::env::temp_dir(),
            &log,
            &[],
        )
        .expect("spawn_detached git --version");
        assert!(pid > 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("git version")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("git version")
        );

        // 2. Oversized log (> LOG_MAX) is truncated on next spawn_detached.
        std::fs::write(&log, vec![b'x'; (LOG_MAX as usize) + 1024]).unwrap();
        let exe = std::env::current_exe().unwrap();
        let child_pid = spawn_detached(
            &exe,
            &[
                "platform::tests::spawn_detached_creates_log_truncates_oversized_and_lifecycle",
                "--exact",
                "--nocapture",
            ],
            &tmp,
            &log,
            &[(SLEEP_CHILD, OsStr::new("hello-detached"))],
        )
        .expect("spawn_detached sleeper");
        assert!(child_pid > 0);
        assert!(is_process_alive(child_pid));

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("marker=hello-detached")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let log_body = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            log_body.contains("marker=hello-detached"),
            "detached child did not log marker: {log_body}"
        );
        assert!(
            (log_body.len() as u64) < LOG_MAX,
            "oversized log was not truncated: {} bytes",
            log_body.len()
        );

        // 3. Terminate the detached process and confirm it stops being alive.
        assert!(terminate_pid(child_pid) || kill_pid(child_pid));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && is_process_alive(child_pid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !is_process_alive(child_pid),
            "detached child {child_pid} still alive after terminate"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn spawn_detached_clears_inherited_hook_and_git_location_env() {
        const PARENT: &str = "AIGIT_KIT_DETACHED_PARENT";
        const WORKER: &str = "AIGIT_KIT_DETACHED_WORKER";
        if std::env::var_os(WORKER).is_some() {
            for k in [
                "AIGIT_HOOK",
                "AIGIT_NESTED",
                "AIGIT_DIR",
                "AIGIT_IN_PLUGIN_STATUS",
                "GIT_DIR",
                "GIT_PREFIX",
            ] {
                println!("{k}={}", std::env::var(k).unwrap_or_default());
            }
            return;
        }
        if let Some(log) = std::env::var_os(PARENT) {
            let log = std::path::PathBuf::from(log);
            let exe = std::env::current_exe().unwrap();
            spawn_detached(
                &exe,
                &[
                    "platform::tests::spawn_detached_clears_inherited_hook_and_git_location_env",
                    "--exact",
                    "--nocapture",
                ],
                &std::env::temp_dir(),
                &log,
                &[(WORKER, OsStr::new("1"))],
            )
            .expect("spawn_detached worker");
            return;
        }

        let tmp = std::env::temp_dir().join(format!(
            "aigit-kit-detached-env-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let log = tmp.join("worker.log");

        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "platform::tests::spawn_detached_clears_inherited_hook_and_git_location_env",
                "--exact",
                "--nocapture",
            ])
            .env(PARENT, &log)
            .env("AIGIT_HOOK", "pre-land")
            .env("AIGIT_NESTED", "1")
            .env("AIGIT_DIR", "/poison/aigit")
            .env("AIGIT_IN_PLUGIN_STATUS", "1")
            .env("GIT_DIR", "/poison/git")
            .env("GIT_PREFIX", "sub/")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("GIT_PREFIX=")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let body = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&tmp);
        for line in [
            "AIGIT_HOOK=",
            "AIGIT_NESTED=",
            "AIGIT_DIR=",
            "AIGIT_IN_PLUGIN_STATUS=",
            "GIT_DIR=",
            "GIT_PREFIX=",
        ] {
            assert!(
                body.lines().any(|l| l == line),
                "expected clean `{line}` in detached worker log:\n{body}"
            );
        }
    }
}
