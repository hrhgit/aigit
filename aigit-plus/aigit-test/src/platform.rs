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
pub use imp::{
    Interrupts, alternates_path, children_cpu, exit_code, lower_group, nice, prepare, spawn,
    terminate_stale_group,
};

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
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let file = std::fs::File::open(dir).ok()?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut buffer = vec![0u8; 64 * 1024];
    let mut dep = None;
    let mut bytes = 0;
    loop {
        // SAFETY: file 在调用期间保持打开，两个指针都指向有效的可写内存。
        let count = unsafe {
            libc::getattrlistbulk(
                file.as_raw_fd(),
                std::ptr::from_mut(&mut attrs).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        if count < 0 {
            return None;
        }
        if count == 0 {
            return Some((dep?, bytes));
        }
        let mut rest = buffer.as_slice();
        for _ in 0..count {
            // 记录依次为长度、五组属性位、名字引用、文件长度、名字。
            let len = u32::from_ne_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            let (record, tail) = rest.split_at_checked(len)?;
            rest = tail;
            let flags = u32::from_ne_bytes(record.get(16..20)?.try_into().ok()?);
            if flags != libc::ATTR_FILE_DATALENGTH {
                return None;
            }
            let offset = u32::from_ne_bytes(record.get(24..28)?.try_into().ok()?) as usize;
            let length = u32::from_ne_bytes(record.get(28..32)?.try_into().ok()?) as usize;
            bytes += u64::from_ne_bytes(record.get(32..40)?.try_into().ok()?);
            let name = record
                .get(24 + offset..)?
                .get(..length)?
                .strip_suffix(&[0])?;
            if name.ends_with(b".d") && dep.replace(dir.join(OsStr::from_bytes(name))).is_some() {
                return None;
            }
        }
    }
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

    /// This process's own priority: 0 is normal, 19 the lowest.
    pub fn nice() -> i32 {
        // SAFETY: getpriority only reads. An error reads as -1, above normal,
        // and callers only ever lower.
        unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
    }

    /// Lower every process of the group. Those started later inherit it.
    pub fn lower_group(group: u32, nice: i32) -> bool {
        // SAFETY: setpriority takes plain numbers.
        unsafe { libc::setpriority(libc::PRIO_PGRP, group as libc::id_t, nice) == 0 }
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

    pub fn children_cpu() -> Option<CpuUsage> {
        None
    }

    pub fn nice() -> i32 {
        0
    }

    pub fn lower_group(_group: u32, _nice: i32) -> bool {
        false
    }
}
