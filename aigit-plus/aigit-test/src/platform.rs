//! The only file in aigit-test allowed to use OS-specific interfaces.
//!
//! Covers: process-group management and process-tree termination on timeout,
//! and git alternates path formatting. Shell discovery, detached spawning,
//! process liveness checks, and single-PID killing are delegated to
//! `aigit_plugin_kit::platform`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Grace period after `SIGTERM` before escalating to `SIGKILL` on Unix.
/// Longer than `aigit-readfs`'s 2s `STOP_GRACE` so FUSE unmounts cleanly.
const TERM_GRACE: Duration = Duration::from_millis(3500);

pub use aigit_plugin_kit::platform::{is_process_alive, kill_pid, shell_program as shell};
pub use imp::{alternates_path, own_group};

/// Default job count: half of available CPU parallelism, at least 1.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// Build a command that executes `script` via `sh -c` (or git's `sh.exe -c` on Windows).
pub fn shell_command(script: &str) -> Command {
    let mut cmd = Command::new(shell());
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
    aigit_plugin_kit::platform::spawn_detached(exe, args, cwd, log, envs).map(|_| ())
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
    use std::path::Path;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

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
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::time::Duration;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    pub fn own_group(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    pub fn kill_tree(child: &mut Child, _grace: Duration) {
        kill_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }

    pub fn terminate_stale_group(pgid: u32, _started_at: i64, _grace: Duration) {
        if super::is_process_alive(pgid) {
            kill_group(pgid);
        }
    }

    fn kill_group(pid: u32) {
        if pid == 0 {
            return;
        }
        quietly("taskkill", &["/T", "/F", "/PID", &pid.to_string()]);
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
