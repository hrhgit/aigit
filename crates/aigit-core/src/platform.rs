//! The only file allowed to use operating-system specific interfaces.
//!
//! Everything else in the kernel and the command line goes through these
//! functions, so supporting another system means touching this file only.
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

/// The git program to start.
pub fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(imp::git_program)
}

/// The login name of the current user, if the environment tells us.
pub fn username() -> Option<String> {
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
}

/// The user's home directory as git resolves `~` and default XDG config files.
pub fn home_dir() -> Option<PathBuf> {
    imp::home_dir()
}

/// Outcome of expanding a git pathname that may start with `~`.
pub enum TildePath {
    /// Does not start with `~`.
    Plain,
    /// Starts with `~` or `~/` (expanded with `home_dir()`, or `None` if unset).
    Home(Option<PathBuf>),
    /// Starts with `~user/...`, which needs git's own pathname expansion.
    OtherUser,
}

/// Expand a leading `~` or `~/` (and `~\` on Windows) against `home_dir()`.
pub fn expand_tilde(raw: &str) -> TildePath {
    if !raw.starts_with('~') {
        return TildePath::Plain;
    }
    if raw == "~" {
        return TildePath::Home(home_dir());
    }
    let after = &raw[1..];
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    if !after.starts_with(separators) {
        return TildePath::OtherUser;
    }
    // Git puts the rest after the home directory as it is, so `~//a` is
    // `$HOME//a`, which is `$HOME/a`. Joined with a leading separator, the
    // home directory would be dropped.
    let rest = after.trim_start_matches(separators);
    TildePath::Home(home_dir().map(|h| if rest.is_empty() { h } else { h.join(rest) }))
}

/// What tells this git program apart from another one: where it is, how
/// long it is and when it was written. A new git is a new file, so this
/// changes with it, and is read without starting it. `None`: not found.
pub fn program_identity(program: &Path) -> Option<String> {
    let found = if program.components().count() > 1 {
        Some(program.to_path_buf())
    } else {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).find_map(|dir| {
            let names = [program.to_path_buf(), program.with_extension("exe")];
            let take = if cfg!(windows) { 2 } else { 1 };
            names
                .into_iter()
                .take(take)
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

/// This machine's hostname, if the operating system gives a usable one.
pub fn hostname() -> Option<String> {
    imp::hostname()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
}

/// The log of a program in the background starts afresh once it is this long.
const LOG_MAX: u64 = 1 << 20;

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
        .stderr(err);
    imp::detach(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Put a child we may have to kill into its own process group.
pub fn own_group(cmd: &mut Command) {
    imp::own_group(cmd);
}

/// Kill a child started with `own_group`, together with what it started.
pub fn kill_tree(child: &mut Child) {
    imp::kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// File names git looks for when running a hook named `name`.
pub fn git_hook_names(name: &str) -> Vec<String> {
    imp::git_hook_names(name)
}

/// Find the hook program `name` in `dir`, if one is installed.
pub fn find_hook(dir: &Path, name: &str) -> Option<PathBuf> {
    imp::hook_candidates(name)
        .into_iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// Find the program `name` on PATH, under any of the names a program of
/// that name can have on this system. Only in directories given in full: an
/// empty or relative entry of PATH means wherever the caller happens to be.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let names = imp::hook_candidates(name);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(|name| dir.join(name)).collect::<Vec<_>>())
        .find(|p| p.is_file())
}

/// The command that runs a program found by `find_hook` or `find_program`.
pub fn hook_command(path: &Path) -> Command {
    imp::hook_command(path)
}

/// The command that runs a command line written in the configuration (as
/// git runs `core.editor` or `core.sshCommand`): through `sh -c`, the sh
/// that ships with git on Windows.
pub fn shell_command(line: &str) -> Command {
    let mut cmd = imp::sh();
    cmd.arg("-c").arg(line);
    cmd
}

/// Encode one path component the way git expects paths from its work tree.
pub fn path_bytes(path: &OsStr) -> io::Result<Vec<u8>> {
    imp::path_bytes(path)
}

/// A path as git prints it.
pub(crate) fn printed_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if !cfg!(windows) {
        return Some(text.to_string());
    }
    // What Windows calls `\\?\C:\a\b` is `C:/a/b` to git, and
    // `\\?\UNC\host\share` is `//host/share`.
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    Some(text.replace('\\', "/"))
}

/// A path written for git's `sh` (forward slashes on Windows, no line breaks).
pub fn shell_path(path: &Path) -> Option<String> {
    let text = printed_path(path)?;
    (!text.contains(['\n', '\r', '\0'])).then_some(text)
}

/// Write a POSIX shell script (`#!/bin/sh`) and mark it executable where the
/// system distinguishes executable files.
pub fn write_shell_script(path: &Path, body: &str) -> io::Result<()> {
    std::fs::write(path, shell_script(body))?;
    imp::make_executable(path)
}

/// A shell script as `write_shell_script` writes it.
pub fn shell_script(body: &str) -> String {
    format!("#!/bin/sh\n{body}")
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

/// Whether a file is found under a name written with other capitals than
/// the name it is kept under. Git goes by the name as it is kept. (macOS
/// is counted in, as its usual file system does this; nothing has been run
/// there.)
pub const NAMES_FOLD: bool = cfg!(any(windows, target_os = "macos"));

#[cfg(unix)]
mod imp {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
    }
    pub fn own_group(cmd: &mut Command) {
        cmd.process_group(0);
    }
    pub(super) fn group_target(pid: u32) -> Option<std::ffi::c_int> {
        std::ffi::c_int::try_from(pid).ok().filter(|&pgid| pgid > 1)
    }
    pub fn kill_group(pid: u32) {
        const SIGKILL: std::ffi::c_int = 9;
        if let Some(pgid) = group_target(pid) {
            // SAFETY: `pgid > 1`, so `-pgid < -1` targets only that process group
            // (never -1/all processes or 0/our own group).
            unsafe {
                kill(-pgid, SIGKILL);
            }
        }
    }
    pub fn git_hook_names(name: &str) -> Vec<String> {
        vec![name.to_string()]
    }
    pub fn hook_candidates(name: &str) -> Vec<String> {
        vec![name.to_string()]
    }
    pub fn hook_command(path: &Path) -> Command {
        Command::new(path)
    }
    pub fn sh() -> Command {
        Command::new("sh")
    }
    pub fn git_program() -> std::path::PathBuf {
        "git".into()
    }
    pub fn home_dir() -> Option<std::path::PathBuf> {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    }
    pub fn path_bytes(path: &std::ffi::OsStr) -> std::io::Result<Vec<u8>> {
        Ok(path.as_bytes().to_vec())
    }
    pub fn make_executable(path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        let exec = (mode & 0o444) >> 2;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | exec))
    }
    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
    }
    pub fn hostname() -> Option<String> {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for `buf.len()` writable bytes and outlives the call.
        let rc = unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc != 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;

    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    }

    /// Git for Windows puts a small launcher on PATH (`…\cmd\git.exe`) that
    /// starts the real program. Starting the real one ourselves halves the
    /// cost of every call.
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

    /// The `sh` that comes with git. It is usually not on PATH outside Git Bash.
    fn shell() -> &'static Path {
        static SHELL: OnceLock<PathBuf> = OnceLock::new();
        SHELL.get_or_init(|| {
            if let Some(sh) = on_path("sh.exe") {
                return sh;
            }
            let git = on_path("git.exe");
            // …\cmd\git.exe, …\bin\git.exe or …\mingw64\bin\git.exe: sh is one or two levels up.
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
        })
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    const HANDLE_FLAG_INHERIT: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
        fn GetComputerNameW(buf: *mut u16, size: *mut u32) -> i32;
    }

    /// The detached program gets a console of its own that has no window.
    /// With no console at all (`DETACHED_PROCESS`), Windows would open a new
    /// console for every git it starts, which costs far more than git itself.
    ///
    /// It must not hold what our caller reads our output from. Windows hands
    /// a program every handle of the one that starts it that may be handed
    /// on, whatever it is given to read from and write to; and ours may be,
    /// that is how we got them. A caller that reads our output through a
    /// pipe waits until everyone who holds the pipe is gone: it would wait
    /// for the program in the background. So from here on ours are not
    /// handed on. Programs started later that are to write where we write
    /// still do: the standard library makes them a copy of their own.
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let ours = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in ours {
            // SAFETY: the call takes plain values and keeps none of them. A
            // handle that is not there or not valid makes it fail; then
            // there was nothing to hand on.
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
            .output();
    }
    pub fn git_hook_names(name: &str) -> Vec<String> {
        vec![name.to_string(), format!("{name}.exe")]
    }
    pub fn hook_candidates(name: &str) -> Vec<String> {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
    }
    pub fn sh() -> Command {
        Command::new(shell())
    }
    pub fn hook_command(path: &Path) -> Command {
        // Only .exe/.cmd/.bat are run directly on Windows; anything else
        // (including dotted plugin scripts like `aigit-x_y.z`) is a script run
        // with the sh that ships with git.
        if !super::is_windows_executable(path) {
            let mut cmd = Command::new(shell());
            cmd.arg(path);
            cmd
        } else {
            Command::new(path)
        }
    }
    pub fn path_bytes(path: &std::ffi::OsStr) -> std::io::Result<Vec<u8>> {
        String::from_utf16(&path.encode_wide().collect::<Vec<_>>())
            .map(String::into_bytes)
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "路径不能转换成 UTF-8")
            })
    }
    pub fn make_executable(_path: &Path) -> std::io::Result<()> {
        Ok(())
    }
    pub fn hostname() -> Option<String> {
        let mut buf = [0u16; 256];
        let mut size = buf.len() as u32;
        // SAFETY: `buf` is valid for `size` UTF-16 code units and `size` is a valid pointer.
        if unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut size) } != 0 {
            return String::from_utf16(&buf[..size as usize]).ok();
        }
        std::env::var("COMPUTERNAME").ok()
    }
    /// As Git for Windows finds it (`compat/mingw.c`): `HOME`, else
    /// `HOMEDRIVE` + `HOMEPATH` if that directory exists, else `USERPROFILE`.
    pub fn home_dir() -> Option<PathBuf> {
        let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
        if let Some(home) = set("HOME") {
            return Some(PathBuf::from(home));
        }
        if let (Some(drive), Some(path)) = (set("HOMEDRIVE"), set("HOMEPATH")) {
            let mut joined = drive;
            joined.push(path);
            let dir = PathBuf::from(joined);
            if dir.is_dir() {
                return Some(dir);
            }
        }
        set("USERPROFILE").map(PathBuf::from)
    }
}

/// Whether `path` has a Windows directly-executable extension (`.exe`/`.cmd`/`.bat`),
/// matching `hook_candidates`. Files without one — including dotted plugin names
/// like `aigit-x_y.z` — are treated as shell scripts on Windows.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_windows_executable(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case("exe")
            || e.eq_ignore_ascii_case("cmd")
            || e.eq_ignore_ascii_case("bat")
    })
}

#[cfg(test)]
mod tests {
    use super::is_windows_executable;
    use std::path::Path;

    #[test]
    fn windows_executable_recognizes_dotted_scripts() {
        assert!(is_windows_executable(Path::new("aigit-foo.exe")));
        assert!(is_windows_executable(Path::new("aigit-foo.EXE")));
        assert!(is_windows_executable(Path::new("aigit-foo.cmd")));
        assert!(is_windows_executable(Path::new("aigit-foo.bat")));
        assert!(is_windows_executable(Path::new("aigit-x_y.z.exe")));
        assert!(!is_windows_executable(Path::new("pre-land")));
        assert!(!is_windows_executable(Path::new("aigit-x_y.z")));
        assert!(!is_windows_executable(Path::new("aigit-v1.2")));
    }

    #[cfg(unix)]
    #[test]
    fn make_executable_respects_existing_read_bits() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "aigit-platform-chmod-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        super::imp::make_executable(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        super::imp::make_executable(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn kill_tree_terminates_process_group_without_external_kill() {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        super::own_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        super::kill_tree(&mut child);
        // `kill_tree` already waited; verify child is gone.
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn lock_timeout_waits_for_release_and_times_out_when_held() {
        use std::fs::OpenOptions;
        use std::time::{Duration, Instant};

        let path = std::env::temp_dir().join(format!(
            "aigit-platform-lock-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let open = || {
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };
        let holder = open();
        holder.lock().unwrap();

        // Held past timeout -> returns None cleanly.
        let got = super::lock_timeout(open(), Duration::from_millis(40)).unwrap();
        assert!(got.is_none());

        // Released during wait -> wakes promptly and acquires.
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(holder);
        });
        let start = Instant::now();
        let got = super::lock_timeout(open(), Duration::from_secs(2)).unwrap();
        assert!(got.is_some());
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(got);
        t.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn kill_group_rejects_zero_one_and_overflow() {
        assert_eq!(super::imp::group_target(0), None);
        assert_eq!(super::imp::group_target(1), None);
        assert_eq!(super::imp::group_target(u32::MAX), None);
        assert_eq!(super::imp::group_target(2), Some(2));
    }
}
