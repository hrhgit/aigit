//! The only file in aigit-test allowed to use OS-specific interfaces.
//!
//! Covers: git/sh discovery, detached background process spawning,
//! process-group management and process-tree termination on timeout,
//! process liveness checks, and git alternates path formatting.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Truncate background worker log once it exceeds this size (1 MiB).
const LOG_MAX: u64 = 1 << 20;

/// Current Unix timestamp in seconds.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Default job count: half of available CPU parallelism, at least 1.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// The git executable to invoke.
pub fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(imp::git_program)
}

/// Build a command that executes `script` via `sh -c` (or git's `sh.exe -c` on Windows).
pub fn shell_command(script: &str) -> Command {
    imp::shell_command(script)
}

/// Start `exe args...` detached so it outlives the caller and holds none of
/// the caller's stdio handles/pipes. Output is appended to `log`.
pub fn spawn_detached(
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    log: &Path,
    envs: &[(&str, &OsStr)],
) -> io::Result<()> {
    if let Some(parent) = log.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = File::create(log);
    }
    let out = File::options().create(true).append(true).open(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    imp::detach(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Place a child into its own process group so its entire process tree can be killed.
pub fn own_group(cmd: &mut Command) {
    imp::own_group(cmd);
}

/// Terminate a child started with `own_group`, along with all its descendants.
pub fn kill_tree(child: &mut Child) {
    imp::kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Kill a standalone process by PID (used mainly in tests and cleanup).
pub fn kill_pid(pid: u32) {
    imp::kill_pid(pid);
}

/// Check whether a process with `pid` is still alive (not dead or zombie).
pub fn is_process_alive(pid: u32) -> bool {
    imp::is_process_alive(pid)
}

/// Format an absolute path for writing into `.git/objects/info/alternates`.
pub fn alternates_path(path: &Path) -> String {
    imp::alternates_path(path)
}

#[cfg(unix)]
mod imp {
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    pub fn git_program() -> PathBuf {
        "git".into()
    }

    pub fn shell_command(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn own_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn kill_group(pid: u32) {
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn kill_pid(pid: u32) {
        let _ = Command::new("kill")
            .args(["-s", "KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn is_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // On Linux, `/proc/<pid>/stat` lets us also exclude zombie ('Z') processes.
        let stat_path = format!("/proc/{pid}/stat");
        if let Ok(stat) = std::fs::read_to_string(&stat_path)
            && let Some(after_comm) = stat.rsplit_once(')')
            && let Some(state) = after_comm.1.split_whitespace().next()
        {
            return state != "Z" && state != "X";
        }
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn alternates_path(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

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

    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    }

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

    /// Find the `sh.exe` shipped with Git for Windows.
    fn git_shell() -> PathBuf {
        if let Some(sh) = on_path("sh.exe") {
            return sh;
        }
        let git = on_path("git.exe");
        let near = git.iter().flat_map(|g| g.ancestors().skip(2).take(2));
        for root in near {
            for dir in ["bin", "usr\\bin"] {
                let sh = root.join(dir).join("sh.exe");
                if sh.is_file() {
                    return sh;
                }
            }
        }
        "sh".into()
    }

    pub fn shell_command(script: &str) -> Command {
        let mut cmd = Command::new(git_shell());
        cmd.args(["-c", script]);
        cmd
    }

    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let ours = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in ours {
            // SAFETY: passes raw OS handles without retaining them; invalid handles fail harmlessly.
            unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }

    pub fn own_group(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    pub fn kill_group(pid: u32) {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn kill_pid(pid: u32) {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn is_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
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

    pub fn alternates_path(path: &Path) -> String {
        let text = path.to_string_lossy();
        let stripped = match text.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
        };
        stripped.replace('\\', "/")
    }
}
