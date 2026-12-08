//! aigit-upstream 里唯一能写操作系统专有做法的文件：用 sh 跑一行命令
//! （`aigit-upstream.ssh` 照 `GIT_SSH_COMMAND`）、在后台起本机服务、停掉它。

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

pub use imp::{is_alive, kill_pid};

/// 用 sh 跑 `script`，后面的参数是 `$1`…（第 0 个参数是 `script` 本身，照 git）。
pub fn shell_command(script: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(imp::shell());
    cmd.args(["-c", &format!("{script} \"$@\""), script]);
    cmd.args(args);
    cmd
}

/// 在后台起 `exe args…`：不占着叫它的人的标准输入输出，输出接到 `log` 后面。
pub fn spawn_detached(
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    log: &Path,
    envs: &[(&str, &OsStr)],
) -> io::Result<u32> {
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(log).is_ok_and(|m| m.len() > 1 << 20) {
        File::create(log)?;
    }
    let out = File::options().create(true).append(true).open(log)?;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(out.try_clone()?)
        .stdout(out)
        .envs(envs.iter().copied());
    imp::detach(&mut cmd);
    cmd.spawn().map(|c| c.id())
}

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
    use std::path::PathBuf;
    use std::process::Command;

    pub fn shell() -> PathBuf {
        "sh".into()
    }

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn kill_pid(pid: u32) -> bool {
        quietly("kill", &["-s", "TERM", &pid.to_string()])
    }

    pub fn is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let stat = format!("/proc/{pid}/stat");
        if let Ok(stat) = std::fs::read_to_string(&stat)
            && let Some((_, after)) = stat.rsplit_once(')')
            && let Some(state) = after.split_whitespace().next()
        {
            return state != "Z" && state != "X";
        }
        quietly("kill", &["-0", &pid.to_string()])
    }
}

#[cfg(windows)]
mod imp {
    use super::quietly;
    use aigit_plugin_kit::platform::on_path;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    /// Git for Windows 带的 sh。
    pub fn shell() -> PathBuf {
        if let Some(sh) = on_path("sh.exe") {
            return sh;
        }
        let git = on_path("git.exe");
        for root in git.iter().flat_map(|g| g.ancestors().skip(2).take(2)) {
            for dir in ["bin", "usr\\bin"] {
                let sh = root.join(dir).join("sh.exe");
                if sh.is_file() {
                    return sh;
                }
            }
        }
        "sh".into()
    }

    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    pub fn kill_pid(pid: u32) -> bool {
        quietly("taskkill", &["/T", "/F", "/PID", &pid.to_string()])
    }

    pub fn is_alive(pid: u32) -> bool {
        let filter = format!("PID eq {pid}");
        let out = Command::new("tasklist")
            .args(["/FI", &filter, "/NH"])
            .output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
    }
}
