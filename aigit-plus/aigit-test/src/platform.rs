//! The only file in aigit-test allowed to use OS-specific interfaces.
//!
//! Covers: command startup, interrupts and recovery of owned process groups,
//! and git alternates path formatting. Shell discovery, detached spawning,
//! process liveness checks, and single-PID killing are delegated to
//! `aigit_plugin_kit::platform`.

use aigit_plugin_kit::platform::ProcessGroupChild;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Grace period after `SIGTERM` before escalating to `SIGKILL` on Unix.
/// Longer than `aigit-readfs`'s 2s `STOP_GRACE` so FUSE unmounts cleanly.
pub(crate) const TERM_GRACE: Duration = Duration::from_millis(3500);

pub use aigit_plugin_kit::platform::{is_process_alive, kill_pid, shell_program as shell};
pub use imp::{Interrupts, alternates_path, exit_code, prepare, spawn, terminate_stale_group};

/// Default job count: half of available CPU parallelism, at least 1.
pub fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// Build a command that executes `script` via `sh -c` (or git's `sh.exe -c` on Windows).
pub fn shell_command(script: &str) -> Command {
    aigit_plugin_kit::platform::shell_command(script, &[])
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

#[cfg(unix)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicI32, Ordering};

    pub fn exit_code(status: std::process::ExitStatus) -> i32 {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
    }

    pub fn prepare(cmd: Command) -> io::Result<Command> {
        Ok(cmd)
    }

    pub fn spawn(cmd: &mut Command) -> io::Result<ProcessGroupChild> {
        ProcessGroupChild::spawn(cmd.stdin(std::process::Stdio::null()))
    }

    pub fn terminate_stale_group(id: u32, started_at: i64) -> io::Result<()> {
        aigit_plugin_kit::platform::finish_orphan_group(id, started_at, TERM_GRACE)
    }

    pub fn alternates_path(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    // The CLI runs one command at a time. Keep cancellation local to its lifetime.
    static SIGNAL: AtomicI32 = AtomicI32::new(0);

    extern "C" fn interrupted(signal: i32) {
        SIGNAL.store(signal, Ordering::Relaxed);
    }

    pub struct Interrupts(Vec<(i32, libc::sigaction)>);

    impl Interrupts {
        pub fn install() -> io::Result<Self> {
            SIGNAL.store(0, Ordering::Relaxed);
            let mut guard = Self(Vec::new());
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                // SAFETY: the handler only sets an atomic flag. Both actions are
                // initialized here and the old action is restored on drop.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = interrupted as *const () as libc::sighandler_t;
                    libc::sigemptyset(&mut action.sa_mask);
                    let mut old = std::mem::zeroed();
                    if libc::sigaction(signal, &action, &mut old) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    guard.0.push((signal, old));
                }
            }
            Ok(guard)
        }

        pub fn received(&self) -> Option<i32> {
            let sig = SIGNAL.load(Ordering::Relaxed);
            (sig != 0).then_some(sig)
        }
    }

    impl Drop for Interrupts {
        fn drop(&mut self) {
            for (signal, old) in &self.0 {
                // SAFETY: this restores the action returned by sigaction above.
                unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    pub fn exit_code(status: std::process::ExitStatus) -> i32 {
        status.code().unwrap_or(1)
    }

    // Start a waiting copy of this executable first. No user code runs until
    // the parent has put the launcher into its per-command kill-on-close job.
    pub fn prepare(cmd: Command) -> io::Result<Command> {
        let mut launcher = Command::new(std::env::current_exe()?);
        launcher
            .arg("_launch")
            .arg("--")
            .arg(cmd.get_program())
            .args(cmd.get_args());
        Ok(launcher)
    }

    pub fn spawn(cmd: &mut Command) -> io::Result<ProcessGroupChild> {
        ProcessGroupChild::start_gated(cmd)
    }

    // Closing the worker's last job handle also terminates its children.
    // A PID read from a previous worker may already belong to another program.
    pub fn terminate_stale_group(_id: u32, _started_at: i64) -> io::Result<()> {
        Ok(())
    }

    pub struct Interrupts;

    impl Interrupts {
        pub fn install() -> io::Result<Self> {
            Ok(Self)
        }

        pub fn received(&self) -> Option<i32> {
            None
        }
    }

    pub fn alternates_path(path: &Path) -> String {
        aigit_plugin_kit::platform::normalize_windows_verbatim(&path.to_string_lossy())
    }
}
