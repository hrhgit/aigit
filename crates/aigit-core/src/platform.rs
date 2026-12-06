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

/// Start `exe args…` so that it keeps running after the caller exits or is killed.
/// Its output is appended to `log`.
pub fn spawn_detached(exe: &Path, args: &[&str], cwd: &Path, log: &Path) -> io::Result<()> {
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

/// Find the hook program `name` in `dir`, if one is installed.
pub fn find_hook(dir: &Path, name: &str) -> Option<PathBuf> {
    imp::hook_candidates(name)
        .into_iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// The command that runs a hook program found by `find_hook`.
pub fn hook_command(path: &Path) -> Command {
    imp::hook_command(path)
}

/// Encode one path component the way git expects paths from its work tree.
pub fn path_bytes(path: &OsStr) -> io::Result<Vec<u8>> {
    imp::path_bytes(path)
}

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
    pub fn kill_group(pid: u32) {
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{pid}")])
            .output();
    }
    pub fn hook_candidates(name: &str) -> Vec<String> {
        vec![name.to_string()]
    }
    pub fn hook_command(path: &Path) -> Command {
        Command::new(path)
    }
    pub fn git_program() -> std::path::PathBuf {
        "git".into()
    }
    pub fn path_bytes(path: &std::ffi::OsStr) -> std::io::Result<Vec<u8>> {
        Ok(path.as_bytes().to_vec())
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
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
    fn shell() -> PathBuf {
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
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    /// The detached program gets a console of its own that has no window.
    /// With no console at all (`DETACHED_PROCESS`), Windows would open a new
    /// console for every git it starts, which costs far more than git itself.
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    pub fn own_group(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    pub fn kill_group(pid: u32) {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .output();
    }
    pub fn hook_candidates(name: &str) -> Vec<String> {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            format!("{name}.bat"),
            name.to_string(),
        ]
    }
    pub fn hook_command(path: &Path) -> Command {
        // A hook without an extension is a script: run it with the sh that ships with git.
        if path.extension().is_none() {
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
}
