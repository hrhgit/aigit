//! OS-agnostic helpers re-exported by `platform`. Kept separate so `platform.rs`
//! stays focused on OS-specific interfaces and within the 600-line size limit.
use crate::error::{Result, err};
use crate::platform;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
pub(crate) fn hostname() -> Option<String> {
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
/// Return its PID. Keep the previous generation when the current log grows too large.
pub fn spawn_detached(exe: &Path, args: &[&str], cwd: &Path, log: &Path) -> io::Result<u32> {
    // Two starts may both see an oversized file. Lock only on rotation and
    // recheck the path so the second start cannot replace .1 with the new file.
    if std::fs::metadata(log).is_ok_and(|m| m.len() >= LOG_MAX)
        && let Ok(rotation) = platform::lock_at(&log.with_extension("rotate.lock"))
        && rotation.try_lock().is_ok()
        && std::fs::metadata(log).is_ok_and(|m| m.len() >= LOG_MAX)
    {
        let mut previous = log.as_os_str().to_owned();
        previous.push(".1");
        // A writer still holding the old file can finish there. If the rename
        // fails, keep appending to the current file.
        let _ = std::fs::rename(log, previous);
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
        .env_remove("AIGIT_HOOK")
        .env_remove(crate::git::NESTED)
        .env_remove("AIGIT_IN_PLUGIN_STATUS")
        .env_remove(crate::platform_locks::ENV);
    platform::detach_command(&mut cmd);
    let mut child = cmd.spawn()?;
    let pid = child.id();
    // Reap it when it ends: a long-lived caller (`aigit request --stream`) would
    // otherwise collect zombies; a short-lived one exits first and init reaps it.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// Kill a child started with `own_group`, together with what it started.
pub fn kill_tree(child: &mut Child) {
    platform::kill_group_id(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Find the hook program `name` in `dir`, if one is installed.
pub fn find_hook(dir: &Path, name: &str) -> Option<PathBuf> {
    platform::hook_candidates(name)
        .into_iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// Find the program `name` in `extra` directories first (in order, absolute
/// existing directories only), then on PATH (absolute directories only), under
/// any of the names a program of that name can have on this system. An empty or
/// relative entry means wherever the caller happens to be and is ignored.
pub fn find_program_with(extra: &[PathBuf], name: &str) -> Option<PathBuf> {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
        find_on_path(program)
    }?;
    let meta = std::fs::metadata(&found).ok()?;
    let written = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(format!("{}:{}:{written}", found.display(), meta.len()))
}

/// Where `program` (a bare name) is on this process's `PATH`; see `find_program`.
pub(crate) fn find_on_path(program: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exec = std::env::var_os("GIT_EXEC_PATH").map(PathBuf::from);
    find_program(program, &path, exec.as_deref())
}

/// First runnable `program` in an absolute directory of `path` (an empty or
/// relative entry means wherever the caller happens to be and is ignored, as
/// in `find_program_with`). Git puts its own helper directory
/// (`GIT_EXEC_PATH`) in front of `PATH` while it runs a hook or an alias,
/// once per nesting level; those entries are skipped so the same git is found
/// inside and outside a hook. They are used only when nothing else has it.
fn find_program(program: &Path, path: &std::ffi::OsStr, exec: Option<&Path>) -> Option<PathBuf> {
    let names = platform::program_candidates(program);
    let in_dir = |dir: &Path| {
        names
            .iter()
            .map(|n| dir.join(n))
            .find(|p| platform::runnable(p))
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .collect();
    let exec = exec
        .filter(|e| !e.as_os_str().is_empty())
        .map(|e| (e, std::fs::canonicalize(e).ok()));
    let is_exec = |dir: &Path| {
        exec.as_ref().is_some_and(|(e, canon)| {
            dir == *e || canon.is_some() && std::fs::canonicalize(dir).ok() == *canon
        })
    };
    dirs.iter()
        .filter(|d| !is_exec(d))
        .find_map(|d| in_dir(d))
        .or_else(|| dirs.iter().find_map(|d| in_dir(d)))
}

/// Current UNIX timestamp in seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A directory as git printed it. Paths travel as text here, so one that text
/// cannot carry (a line break in it, or bytes that are not UTF-8) is refused
/// rather than half understood.
pub fn usable_dir(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    if text.contains('\n') || (text.contains('\u{FFFD}') && !path.is_dir()) {
        let shown = text.escape_debug();
        let text = format!("aigit 现在不支持这样的路径（带换行，或者不是 UTF-8）：{shown}");
        return err("path", text);
    }
    Ok(path)
}

/// Test hook: exit abruptly at a named point when `AIGIT_FAILPOINT` names it.
pub fn failpoint(name: &str) {
    if std::env::var("AIGIT_FAILPOINT").is_ok_and(|v| v == name) {
        std::process::exit(86);
    }
}

/// Test hook: stop at a named point until the test says go, so that it can
/// put something of its own between two steps. `AIGIT_TEST_PAUSE` is
/// `<point>=<directory>`: the file `reached` appears there, and `go` is waited
/// for (and taken away, so the same point stops again next time).
pub fn test_pause(point: &str) {
    let Ok(spec) = std::env::var("AIGIT_TEST_PAUSE") else {
        return;
    };
    let Some((name, dir)) = spec.split_once('=') else {
        return;
    };
    if name != point {
        return;
    }
    let dir = Path::new(dir);
    let _ = std::fs::write(dir.join("reached"), "");
    let until = Instant::now() + Duration::from_secs(30);
    while std::fs::remove_file(dir.join("go")).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::find_program;
    use std::path::Path;

    fn fake_git(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        for name in super::platform::program_candidates(Path::new("git")) {
            super::platform::write_shell_script(&dir.join(name), "").unwrap();
        }
    }

    #[test]
    fn git_helper_dir_in_front_of_path_is_skipped() {
        let root = std::env::temp_dir().join(format!("aigit-find-program-{}", std::process::id()));
        let (exec, bin) = (root.join("exec"), root.join("bin"));
        fake_git(&exec);
        fake_git(&bin);
        let git = Path::new("git");
        let plain = std::env::join_paths([&bin]).unwrap();
        let hooked = std::env::join_paths([&exec, &exec, &bin]).unwrap();
        let outside = find_program(git, &plain, None).unwrap();
        assert_eq!(find_program(git, &hooked, Some(&exec)).unwrap(), outside);
        assert!(find_program(git, &hooked, None).unwrap().starts_with(&exec));
        // A plain file and a relative entry are not where a program is.
        let plain_file = root.join("plain");
        std::fs::create_dir_all(&plain_file).unwrap();
        std::fs::write(plain_file.join("git"), b"x").unwrap();
        let odd = std::env::join_paths([Path::new("rel"), &plain_file, &bin]).unwrap();
        if super::platform::DEFAULT_FILE_MODE {
            assert_eq!(find_program(git, &odd, None).unwrap(), outside);
        }
        let only_exec = std::env::join_paths([&exec]).unwrap();
        assert!(
            find_program(git, &only_exec, Some(&exec))
                .unwrap()
                .starts_with(&exec)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
