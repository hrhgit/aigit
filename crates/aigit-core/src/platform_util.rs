//! OS-agnostic helpers re-exported by `platform`. Kept separate so `platform.rs`
//! stays focused on OS-specific interfaces and within the 600-line size limit.
use crate::platform;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// The log of a program in the background starts afresh once it is this long.
const LOG_MAX: u64 = 1 << 20;

/// The login name of the current user, if the environment tells us.
pub(crate) fn username() -> Option<String> {
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
}

/// This machine's hostname, if the operating system gives a usable one.
pub fn hostname() -> Option<String> {
    platform::raw_hostname()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
}

/// The command that runs a command line written in the configuration (as
/// git runs `core.editor` or `core.sshCommand`): through `sh -c`, the sh
/// that ships with git on Windows.
pub fn shell_command(line: &str) -> Command {
    let mut cmd = platform::sh_command();
    cmd.arg("-c").arg(line);
    cmd
}

/// A path written for git's `sh` (forward slashes on Windows, no line breaks).
pub fn shell_path(path: &Path) -> Option<String> {
    let text = platform::printed_path(path)?;
    (!text.contains(['\n', '\r', '\0'])).then_some(text)
}

/// Start `exe args…` so that it keeps running after the caller exits or is killed.
/// Its output is appended to `log`, which is emptied first when it has
/// grown long: a few lines are added by every start, for as long as the
/// repository is used.
pub fn spawn_detached(exe: &Path, args: &[&str], cwd: &Path, log: &Path) -> io::Result<()> {
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
        // Whoever still writes to it goes on at its end: it is opened to append.
        let _ = File::create(log);
    }
    let out = File::options().create(true).append(true).open(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .env_remove("AIGIT_DIR")
        .env_remove(crate::queue::IN_HOOK)
        .env_remove(crate::git::NESTED)
        .env_remove(crate::hook::IN_PLUGIN_STATUS)
        .env_remove(crate::locks::ENV);
    platform::detach_command(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Kill a child started with `own_group`, together with what it started.
pub fn kill_tree(child: &mut Child) {
    platform::kill_group_id(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Find the hook program `name` in `dir`, if one is installed.
pub(crate) fn find_hook(dir: &Path, name: &str) -> Option<PathBuf> {
    platform::hook_candidates(name)
        .into_iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// Find the program `name` in `extra` directories first (in order, absolute
/// existing directories only), then on PATH (absolute directories only), under
/// any of the names a program of that name can have on this system. An empty or
/// relative entry means wherever the caller happens to be and is ignored.
pub(crate) fn find_program_with(extra: &[PathBuf], name: &str) -> Option<PathBuf> {
    let names = platform::hook_candidates(name);
    let in_dir = |dir: &Path| names.iter().map(|n| dir.join(n)).find(|p| p.is_file());
    if let Some(found) = extra
        .iter()
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .find_map(|dir| in_dir(dir))
    {
        return Some(found);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| in_dir(&dir))
}

/// Acquire an exclusive lock on `file`, blocking up to `timeout` without
/// polling. Returns `Ok(Some(file))` when acquired, or `Ok(None)` if the lock
/// remained busy until `timeout` elapsed.
pub fn lock_timeout(file: File, timeout: Duration) -> io::Result<Option<File>> {
    match file.try_lock() {
        Ok(()) => return Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    if timeout.is_zero() {
        return Ok(None);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<File>>(0);
    std::thread::Builder::new()
        .name("aigit-lock-wait".into())
        .spawn(move || {
            let res = file.lock().map(|()| file);
            // If the caller timed out and dropped `rx`, `send` fails and drops
            // `file`, releasing the OS lock immediately.
            let _ = tx.send(res);
        })?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(file)) => Ok(Some(file)),
        Ok(Err(e)) => Err(e),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
    }
}

/// Stable OS identity of an existing file or directory (device/inode on Unix,
/// volume serial + file index on Windows). Changes when a file is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    a: u64,
    b: u64,
}

impl FileIdentity {
    pub(crate) fn new(a: u64, b: u64) -> Self {
        Self { a, b }
    }
}

/// Identity, byte length, and modification timestamp of an existing file or directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub id: FileIdentity,
    pub len: u64,
    pub modified: u128,
}

/// OS identity of `path` (`None` when absent or inaccessible).
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    platform::raw_file_stamp(path).map(|s| s.id)
}

/// Identity, length, and modification time of `path` (`None` when absent or inaccessible).
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    platform::raw_file_stamp(path)
}

/// What tells this git program apart from another one: where it is, how
/// long it is and when it was written. A new git is a new file, so this
/// changes with it, and is read without starting it. `None`: not found.
pub(crate) fn program_identity(program: &Path) -> Option<String> {
    let found = if program.components().count() > 1 {
        Some(program.to_path_buf())
    } else {
        let path = std::env::var_os("PATH")?;
        let names = platform::program_candidates(program);
        std::env::split_paths(&path).find_map(|dir| {
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|p| p.is_file())
        })
    }?;
    let meta = std::fs::metadata(&found).ok()?;
    let written = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(format!("{}:{}:{written}", found.display(), meta.len()))
}
