//! The only file allowed to use operating-system specific interfaces.
//!
//! Everything else in the kernel and the command line goes through these
//! functions, so supporting another system means touching this file only.
pub use crate::platform_locks::{
    ENV, LockContext, LockContextGuard, LockGuard, LockTransfer, check_not_held, export_env,
    lock_at, try_take,
};
pub use crate::platform_util::{
    FileIdentity, FileStamp, failpoint, file_identity, file_stamp, find_hook, find_program_with,
    kill_tree, lock_timeout, now, shell_command, shell_path, spawn_detached, test_pause,
    usable_dir,
};
pub(crate) use crate::platform_util::{hostname, program_identity, username};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The git program to start.
///
/// Found once, the same way inside and outside a hook (see
/// `platform_util::find_on_path`), and started by that path, so the git that
/// runs is the git whose identity keys the merge cache.
pub(crate) fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(|| imp::git_program(crate::platform_util::find_on_path(Path::new("git"))))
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

pub(crate) fn program_candidates(program: &Path) -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![program.with_extension("exe"), program.to_path_buf()]
    } else {
        vec![program.to_path_buf()]
    }
}

/// Whether `path` is a file this system would start as a program.
pub(crate) fn runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (cfg!(windows) || is_executable(&m)))
}

pub(crate) fn raw_file_stamp(path: &Path) -> Option<FileStamp> {
    imp::file_stamp(path)
}

/// Whether process `pid` currently exists and has not exited (treats zombies as gone).
pub fn process_alive(pid: u32) -> bool {
    pid != 0 && imp::process_alive(pid)
}

/// Group inherited by synchronously launched programs, when the OS supports
/// proving that the whole group has exited. A zero ID provides no proof.
pub fn current_process_group() -> u32 {
    #[cfg(unix)]
    {
        imp::current_process_group()
    }
    #[cfg(windows)]
    {
        0
    }
}

/// Process-group numbers are comparable only within the same running OS and
/// PID namespace, even when repository files are visible elsewhere.
pub fn process_group_scope() -> Option<&'static str> {
    static SCOPE: OnceLock<Option<String>> = OnceLock::new();
    SCOPE.get_or_init(process_group_scope_local).as_deref()
}

/// A cached journal check is valid only for this file on this OS boot.
/// A missing boot ID, unsupported system or inaccessible file forces a scan.
pub(crate) fn store_session(path: &Path) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut tag = DefaultHasher::new();
    #[cfg(not(windows))]
    process_group_scope()?.hash(&mut tag);
    #[cfg(windows)]
    windows_boot_id()?.hash(&mut tag);
    file_identity(path)?.hash(&mut tag);
    Some(tag.finish())
}

#[cfg(windows)]
fn windows_boot_id() -> Option<[u64; 2]> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            buffer: *mut std::ffi::c_void,
            size: u32,
            written: *mut u32,
        ) -> i32;
    }
    // SYSTEM_BOOT_ENVIRONMENT_INFORMATION starts with the boot GUID.
    const SYSTEM_BOOT_ENVIRONMENT_INFORMATION: u32 = 90;
    let mut info = [0u64; 4];
    let mut written = 0;
    // SAFETY: both output pointers are valid for the sizes passed to NT.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_BOOT_ENVIRONMENT_INFORMATION,
            info.as_mut_ptr().cast(),
            std::mem::size_of_val(&info) as u32,
            &mut written,
        )
    };
    let id = [info[0], info[1]];
    (status >= 0 && written >= 16 && id != [0; 2]).then_some(id)
}

#[cfg(target_os = "linux")]
fn process_group_scope_local() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let ns = std::fs::read_link("/proc/self/ns/pid").ok()?;
    let ns = ns.to_str()?.strip_prefix("pid:[")?.strip_suffix(']')?;
    let ns: u64 = ns.parse().ok()?;
    Some(format!("l{}-{ns}", boot.trim()))
}

#[cfg(target_os = "macos")]
fn process_group_scope_local() -> Option<String> {
    let mut buf = [0u8; 37];
    let mut len = buf.len();
    // SAFETY: the key is NUL-terminated, oldp points to len writable bytes,
    // and a null newp requests a read without changing the setting.
    let rc = unsafe {
        sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || len != buf.len() || buf[36] != 0 {
        return None;
    }
    let boot = std::str::from_utf8(&buf[..36]).ok()?;
    Some(format!("m{boot}"))
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *const std::ffi::c_void,
        newlen: usize,
    ) -> std::ffi::c_int;
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_group_scope_local() -> Option<String> {
    None
}

/// True only when the OS reports that no process belongs to this group.
pub fn process_group_gone(group: u32) -> bool {
    #[cfg(unix)]
    {
        imp::process_group_gone(group)
    }
    #[cfg(windows)]
    {
        let _ = group;
        false
    }
}

pub(crate) fn raw_hostname() -> Option<String> {
    imp::hostname()
}

pub(crate) fn sh_command() -> Command {
    imp::sh()
}

pub(crate) fn detach_command(cmd: &mut Command) {
    imp::detach(cmd);
}

/// Called first thing by every program: what we were given to read from
/// and write to stays ours and is not handed on to the programs we start.
/// Windows hands a started program every handle that may be handed on, not
/// only the ones it is told to use; ours may be, that is how we got them.
/// The standard library gives a program that is to write where we write a
/// copy of its own, so nothing is lost; but without this a program started
/// in the background, two or three programs down, still holds the pipe our
/// caller reads, and the caller waits until it exits (`aigit setup` piped
/// into a script waited for the multi-machine sync program). Nothing to do
/// elsewhere: there a started program gets only what it is given.
pub fn keep_std_handles() {
    imp::keep_std_handles();
}

pub(crate) fn kill_group_id(pid: u32) {
    imp::kill_group(pid);
}

pub(crate) fn hook_candidates(name: &str) -> Vec<String> {
    imp::hook_candidates(name)
}

/// Put a child we may have to kill into its own process group.
pub fn own_group(cmd: &mut Command) {
    imp::own_group(cmd);
}

/// File names git looks for when running a hook named `name`.
pub(crate) fn git_hook_names(name: &str) -> Vec<String> {
    imp::git_hook_names(name)
}

/// The command that runs a program found by `find_hook` or plugin lookup.
pub fn hook_command(path: &Path) -> Command {
    imp::hook_command(path)
}

/// Encode one path component the way git expects paths from its work tree.
pub fn path_bytes(path: &OsStr) -> io::Result<Vec<u8>> {
    imp::path_bytes(path)
}

/// Convert raw git path bytes back into an `OsString` (lossless on Unix, UTF-8 on Windows).
pub fn os_str_from_bytes(bytes: &[u8]) -> Option<std::ffi::OsString> {
    imp::os_str_from_bytes(bytes)
}

/// Whether `meta` has an executable permission bit set (Unix only; `false` on Windows).
pub fn is_executable(meta: &std::fs::Metadata) -> bool {
    imp::is_executable(meta)
}

/// Windows packages use ZIP archives and install entrypoints as copies.
pub const WINDOWS: bool = cfg!(windows);

/// Default value of git's `core.fileMode` on this operating system.
pub const DEFAULT_FILE_MODE: bool = !WINDOWS;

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

/// Mark a file executable on platforms with executable permission bits.
pub fn make_executable(path: &Path) -> io::Result<()> {
    imp::make_executable(path)
}

/// Publish a stable entrypoint pointing at `target`.
/// On Windows an executing image can require moving the old name aside first.
pub fn install_entrypoint(target: &Path, link: &Path) -> io::Result<()> {
    imp::install_entrypoint(target, link)
}

/// Clear images left behind by a Windows handoff at the next install.
pub fn clear_retired_entries(bin: &Path) {
    if !cfg!(windows) {
        return;
    }
    let dir = bin.join(".aigit-retired");
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()))
                && entry.file_type().is_ok_and(|t| t.is_file())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Remove a published stable entrypoint (file or symlink), ignoring NotFound.
pub fn remove_entrypoint(link: &Path) -> io::Result<()> {
    match std::fs::remove_file(link) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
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
    pub fn keep_std_handles() {}
    pub fn own_group(cmd: &mut Command) {
        cmd.process_group(0);
    }
    pub(super) fn group_target(pid: u32) -> Option<std::ffi::c_int> {
        std::ffi::c_int::try_from(pid).ok().filter(|&pgid| pgid > 1)
    }
    pub fn current_process_group() -> u32 {
        // SAFETY: getpgrp has no arguments and only reads the current process state.
        u32::try_from(unsafe { getpgrp() }).unwrap_or(0)
    }
    pub fn process_group_gone(group: u32) -> bool {
        let Some(group) = group_target(group) else {
            return false;
        };
        const ESRCH: i32 = 3;
        // SAFETY: group > 1; signal zero delivers no signal to any process.
        let rc = unsafe { kill(-group, 0) };
        rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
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
    pub(crate) fn git_hook_names(name: &str) -> Vec<String> {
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
    pub fn git_program(found: Option<std::path::PathBuf>) -> std::path::PathBuf {
        found.unwrap_or_else(|| "git".into())
    }
    pub fn home_dir() -> Option<std::path::PathBuf> {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    }
    pub fn path_bytes(path: &std::ffi::OsStr) -> std::io::Result<Vec<u8>> {
        Ok(path.as_bytes().to_vec())
    }
    pub(crate) fn os_str_from_bytes(bytes: &[u8]) -> Option<std::ffi::OsString> {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(bytes.to_vec()))
    }
    pub fn is_executable(meta: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    pub fn make_executable(path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        let exec = (mode & 0o444) >> 2;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | exec))
    }
    pub fn install_entrypoint(target: &Path, link: &Path) -> std::io::Result<()> {
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let name = link.file_name().and_then(|n| n.to_str()).unwrap_or("entry");
        let tmp = link.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(target, &tmp)?;
        if let Err(e) = std::fs::rename(&tmp, link) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
        fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        fn getpgrp() -> std::ffi::c_int;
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
    pub fn file_stamp(path: &Path) -> Option<super::FileStamp> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(path).ok()?;
        let modified = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Some(super::FileStamp {
            id: super::FileIdentity::new(m.dev(), m.ino()),
            len: m.len(),
            modified,
        })
    }
    pub fn process_alive(pid: u32) -> bool {
        let Ok(p) = std::ffi::c_int::try_from(pid) else {
            return false;
        };
        if p <= 0 {
            return false;
        }
        // SAFETY: `p > 0`, signal 0 checks process existence without delivering a signal.
        let rc = unsafe { kill(p, 0) };
        if rc == 0 {
            // On Linux, a zombie still answers `kill(pid, 0) == 0`; treat 'Z' as dead.
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                && let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r.trim_start())
                && rest.starts_with('Z')
            {
                return false;
            }
            return true;
        }
        std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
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
    pub fn git_program(found: Option<PathBuf>) -> PathBuf {
        if let Some(launcher) = found.clone()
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
            let git = crate::platform_util::find_on_path(Path::new("git"));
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
    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const INVALID_HANDLE_VALUE: *mut std::ffi::c_void = -1isize as *mut std::ffi::c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
        fn GetComputerNameW(buf: *mut u16, size: *mut u32) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sec: *mut std::ffi::c_void,
            disp: u32,
            flags: u32,
            tmpl: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn GetExitCodeProcess(handle: *mut std::ffi::c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }

    /// The detached program gets a console of its own that has no window.
    /// With no console at all (`DETACHED_PROCESS`), Windows would open a new
    /// console for every git it starts, which costs far more than git itself.
    ///
    /// It must not hold what our caller reads our output from: see
    /// `keep_std_handles`, which every program calls when it starts; done
    /// again here for a library caller that did not.
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        keep_std_handles();
    }
    pub fn keep_std_handles() {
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
    pub(crate) fn git_hook_names(name: &str) -> Vec<String> {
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
    pub(crate) fn os_str_from_bytes(bytes: &[u8]) -> Option<std::ffi::OsString> {
        std::str::from_utf8(bytes)
            .ok()
            .map(std::ffi::OsString::from)
    }
    pub fn is_executable(_meta: &std::fs::Metadata) -> bool {
        false
    }
    pub fn make_executable(_path: &Path) -> std::io::Result<()> {
        Ok(())
    }
    pub fn install_entrypoint(target: &Path, link: &Path) -> std::io::Result<()> {
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let name = link.file_name().and_then(|n| n.to_str()).unwrap_or("entry");
        let tmp = link.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::fs::copy(target, &tmp)?;
        if let Err(e) = replace_entrypoint(&tmp, link) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    // Windows can refuse to overwrite a running image while allowing it to be
    // renamed. The caller journals the original before either rename.
    fn replace_entrypoint(staged: &Path, link: &Path) -> std::io::Result<()> {
        use std::fs;
        match fs::rename(staged, link) {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && link.is_file() => {}
            Err(e) => return Err(e),
        }
        let dir = link.with_file_name(".aigit-retired");
        fs::create_dir_all(&dir)?;
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(std::io::Error::other("旧入口目录不是普通目录"));
        }
        let id = crate::names::new_id().map_err(|e| std::io::Error::other(e.message))?;
        let old = dir.join(id);
        fs::rename(link, &old)?;
        if let Err(e) = fs::rename(staged, link) {
            fs::rename(&old, link)?;
            return Err(e);
        }
        // A running image may only become removable after the handoff.
        let _ = fs::remove_file(old);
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
    pub fn file_stamp(path: &Path) -> Option<super::FileStamp> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` is NUL-terminated; access=0 queries metadata only.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_ALL,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return None;
        }
        let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
        // SAFETY: `handle` is valid and `info` points to writable memory.
        let ok = unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) };
        unsafe {
            CloseHandle(handle);
        }
        if ok == 0 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
        let len = (u64::from(info.file_size_high) << 32) | u64::from(info.file_size_low);
        let mtime =
            (u64::from(info.last_write_time.high) << 32) | u64::from(info.last_write_time.low);
        Some(super::FileStamp {
            id: super::FileIdentity::new(u64::from(info.volume_serial_number), idx),
            len,
            modified: u128::from(mtime),
        })
    }
    pub fn process_alive(pid: u32) -> bool {
        // SAFETY: standard Win32 handle query closed before returning.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied;
        }
        let mut code = 0u32;
        // SAFETY: `handle` is valid and `code` is writable.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && code == STILL_ACTIVE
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
    fn kill_group_rejects_zero_one_and_overflow() {
        assert_eq!(super::imp::group_target(0), None);
        assert_eq!(super::imp::group_target(1), None);
        assert_eq!(super::imp::group_target(u32::MAX), None);
        assert_eq!(super::imp::group_target(2), Some(2));
    }
}
