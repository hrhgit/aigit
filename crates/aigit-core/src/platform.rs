//! The only file allowed to use operating-system specific interfaces.
//!
//! Everything else in the kernel and the command line goes through these
//! functions, so supporting another system means touching this file only.
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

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

#[cfg(unix)]
mod imp {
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
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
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
            let mut cmd = Command::new("sh");
            cmd.arg(path);
            cmd
        } else {
            Command::new(path)
        }
    }
}
