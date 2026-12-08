//! The only file in aigit-test allowed to use OS-specific interfaces.
//!
//! Covers: sh discovery, detached background process spawning,
//! process-group management and process-tree termination on timeout,
//! process liveness checks, and git alternates path formatting. (Which
//! git to run is the shared `aigit_plugin_kit::platform`'s.)

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Grace period after `SIGTERM` before escalating to `SIGKILL` on Unix.
/// Longer than `aigit-readfs`'s 2s `STOP_GRACE` so FUSE unmounts cleanly.
const TERM_GRACE: Duration = Duration::from_millis(3500);

// `own_group`: put a child in a process group of its own, so that its whole
// tree can be killed (`kill_tree`). `kill_pid`: kill one process (tests and
// cleanup). `is_process_alive`: neither gone nor a zombie. `alternates_path`:
// an absolute path as `.git/objects/info/alternates` takes it.
pub use imp::{alternates_path, is_process_alive, kill_pid, own_group};

/// Truncate background worker log once it exceeds this size (1 MiB).
const LOG_MAX: u64 = 1 << 20;

/// Default job count: half of available CPU parallelism, at least 1.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// The shell test commands run in: `sh` (git's `sh.exe` on Windows).
pub fn shell() -> PathBuf {
    imp::shell()
}

/// Build a command that executes `script` via `sh -c` (or git's `sh.exe -c` on Windows).
pub fn shell_command(script: &str) -> Command {
    let mut cmd = Command::new(imp::shell());
    cmd.args(["-c", script]);
    cmd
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
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(out.try_clone()?)
        .stdout(out)
        .envs(envs.iter().copied());
    imp::detach(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Terminate a child started with `own_group`, along with all its descendants.
/// On Unix, sends `SIGTERM` to the process group and waits up to `TERM_GRACE`
/// (giving wrappers like `aigit-readfs` time to stop descendants and unmount)
/// before escalating to `SIGKILL`.
pub fn kill_tree(child: &mut Child) {
    imp::kill_tree(child, TERM_GRACE);
}

/// Terminate an orphaned test-command process group left behind when a prior
/// worker crashed or was killed abruptly, skipping pre-boot / invalid PGIDs.
pub fn terminate_stale_group(pgid: u32, started_at: i64) {
    if pgid == 0 || pgid == std::process::id() {
        return;
    }
    imp::terminate_stale_group(pgid, started_at, TERM_GRACE);
}

/// Whether `name` exists on `PATH` (in an absolute directory, matching `aigit`'s
/// external-plugin lookup).
pub fn has_program(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let names = imp::program_candidates(name);
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .any(|dir| names.iter().any(|n| dir.join(n).is_file()))
}

/// Run `program args…` with nothing in or out; whether it succeeded.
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
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    pub fn shell() -> PathBuf {
        "sh".into()
    }

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn own_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    fn terminate_group(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("kill", &["-s", "TERM", "--", &format!("-{pid}")]);
    }

    fn kill_group(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("kill", &["-s", "KILL", "--", &format!("-{pid}")]);
    }

    fn is_group_alive(pid: u32) -> bool {
        pid > 0 && quietly("kill", &["-0", "--", &format!("-{pid}")])
    }

    fn boot_time_secs() -> Option<i64> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        stat.lines()
            .find_map(|l| l.strip_prefix("btime "))
            .and_then(|v| v.trim().parse::<i64>().ok())
    }

    pub fn kill_tree(child: &mut Child, grace: Duration) {
        let pgid = child.id();
        if pgid == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        terminate_group(pgid);
        let deadline = Instant::now() + grace;
        let mut exited = false;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
        if !exited {
            kill_group(pgid);
            let _ = child.kill();
            let _ = child.wait();
        } else if is_group_alive(pgid) {
            kill_group(pgid);
        }
    }

    pub fn terminate_stale_group(pgid: u32, started_at: i64, grace: Duration) {
        if started_at > 0
            && let Some(btime) = boot_time_secs()
            && started_at < btime
        {
            return;
        }
        if !is_group_alive(pgid) {
            return;
        }
        terminate_group(pgid);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && is_group_alive(pgid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if is_group_alive(pgid) {
            kill_group(pgid);
        }
    }

    pub fn kill_pid(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("kill", &["-s", "KILL", &pid.to_string()]);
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
        quietly("kill", &["-0", &pid.to_string()])
    }

    pub fn program_candidates(name: &str) -> Vec<String> {
        vec![name.to_string()]
    }

    pub fn alternates_path(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
}

#[cfg(windows)]
mod imp {
    use super::quietly;
    use aigit_plugin_kit::platform::on_path;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::Duration;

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

    /// Find the `sh.exe` shipped with Git for Windows.
    pub fn shell() -> PathBuf {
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

    pub fn kill_tree(child: &mut Child, _grace: Duration) {
        kill_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }

    pub fn terminate_stale_group(pgid: u32, _started_at: i64, _grace: Duration) {
        if is_process_alive(pgid) {
            kill_group(pgid);
        }
    }

    fn kill_group(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("taskkill", &["/T", "/F", "/PID", &pid.to_string()]);
    }

    pub fn kill_pid(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("taskkill", &["/F", "/PID", &pid.to_string()]);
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

    pub fn program_candidates(name: &str) -> Vec<String> {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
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
