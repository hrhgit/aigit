//! The only file in aigit-test allowed to use OS-specific interfaces.
//!
//! Covers: interrupts, recovery of a killed worker's process group, and git
//! alternates path formatting. Shell discovery, detached spawning, process
//! liveness checks, and single-PID killing are delegated to
//! `aigit_plugin_kit::platform`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Command;

pub(crate) fn file_mode(permissions: &std::fs::Permissions) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.mode()
    }
    #[cfg(windows)]
    {
        u32::from(permissions.readonly())
    }
}

/// Everything the file system changes when a file's content may have changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Stamp {
    pub device: u64,
    pub file: u64,
    pub len: u64,
    /// Nanoseconds since 1970.
    pub modified: i128,
    /// Unlike the modification time, programs cannot set this one.
    pub changed: i128,
}

/// What one look at a path tells without reading the file it leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    pub stamp: Stamp,
    pub mode: u32,
    pub is_file: bool,
    pub is_link: bool,
}

/// `None` if there is nothing at `path`.
pub(crate) fn look(path: &Path) -> io::Result<Option<Look>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let is_link = meta.is_symlink();
    let meta = if is_link {
        std::fs::metadata(path)?
    } else {
        meta
    };
    Ok(Some(Look {
        stamp: imp::stamp(path, &meta)?,
        mode: file_mode(&meta.permissions()),
        is_file: meta.is_file(),
        is_link,
    }))
}

pub use aigit_plugin_kit::platform::{is_process_alive, kill_pid, shell_program as shell};
pub use imp::{Interrupts, alternates_path, children_cpu, replace, terminate_stale_group};

/// 找唯一的 .d 文件，同时统计目录里各文件的长度。
pub(crate) fn build_outputs(dir: &Path) -> Option<(std::path::PathBuf, u64)> {
    #[cfg(target_os = "macos")]
    if let Some(result) = bulk_outputs(dir) {
        return Some(result);
    }
    let mut dep = None;
    let mut bytes = 0;
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let meta = entry.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        bytes += meta.len();
        if entry.path().extension() == Some(OsStr::new("d")) && dep.replace(entry.path()).is_some()
        {
            return None;
        }
    }
    Some((dep?, bytes))
}

/// 一个 out 目录里可能有几千个增量编译产生的对象文件。一次读一批名字和长度。
#[cfg(target_os = "macos")]
fn bulk_outputs(dir: &Path) -> Option<(std::path::PathBuf, u64)> {
    use aigit_plugin_kit::platform::DiskReader;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    let (dep, bytes) = DiskReader::default().bulk_lengths(
        dir,
        |(dep, bytes): &mut (Option<PathBuf>, u64), name, len| {
            *bytes += len;
            if name.as_bytes().ends_with(b".d") && dep.replace(dir.join(name)).is_some() {
                return None;
            }
            Some(())
        },
    )?;
    Some((dep?, bytes))
}

/// Cumulative user and system CPU time consumed by reaped child processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuUsage {
    pub user_ms: u64,
    pub sys_ms: u64,
}

/// Difference `(after - before)` when both snapshots are available.
pub fn cpu_delta(before: Option<CpuUsage>, after: Option<CpuUsage>) -> (Option<u64>, Option<u64>) {
    match (before, after) {
        (Some(b), Some(a)) => (
            Some(a.user_ms.saturating_sub(b.user_ms)),
            Some(a.sys_ms.saturating_sub(b.sys_ms)),
        ),
        _ => (None, None),
    }
}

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

    pub(super) fn stamp(_path: &Path, meta: &std::fs::Metadata) -> io::Result<Stamp> {
        use std::os::unix::fs::MetadataExt;
        let nanos = |secs: i64, nanos: i64| i128::from(secs) * 1_000_000_000 + i128::from(nanos);
        Ok(Stamp {
            device: meta.dev(),
            file: meta.ino(),
            len: meta.len(),
            modified: nanos(meta.mtime(), meta.mtime_nsec()),
            changed: nanos(meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// Become `cmd`. Returns only if that failed.
    pub fn replace(mut cmd: Command) -> io::Result<i32> {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec())
    }

    pub fn terminate_stale_group(id: u32, started_at: i64) -> io::Result<()> {
        aigit_plugin_kit::platform::finish_orphan_group(id, started_at, crate::launch::STOP_GRACE)
    }

    pub fn alternates_path(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    pub fn children_cpu() -> Option<CpuUsage> {
        // SAFETY: `getrusage` initializes the provided `rusage` struct for reaped children.
        unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) != 0 {
                return None;
            }
            let to_ms = |tv: libc::timeval| -> u64 {
                (tv.tv_sec.max(0) as u64)
                    .saturating_mul(1000)
                    .saturating_add((tv.tv_usec.max(0) as u64) / 1000)
            };
            Some(CpuUsage {
                user_ms: to_ms(usage.ru_utime),
                sys_ms: to_ms(usage.ru_stime),
            })
        }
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

    // Without a status-change time a write that puts the old modification time
    // back goes unseen. The path stands in for the file number.
    pub(super) fn stamp(path: &Path, meta: &std::fs::Metadata) -> io::Result<Stamp> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let nanos = |time: std::time::SystemTime| {
            time.duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as i128)
        };
        let mut name = DefaultHasher::new();
        path.hash(&mut name);
        Ok(Stamp {
            device: 0,
            file: name.finish(),
            len: meta.len(),
            modified: nanos(meta.modified()?),
            changed: nanos(meta.created()?),
        })
    }

    /// Windows cannot replace a process, so stay until `cmd` ends.
    pub fn replace(mut cmd: Command) -> io::Result<i32> {
        Ok(cmd.status()?.code().unwrap_or(1))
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

    pub fn children_cpu() -> Option<CpuUsage> {
        None
    }
}
