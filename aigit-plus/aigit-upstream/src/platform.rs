//! aigit-upstream 里唯一能写操作系统专有做法的文件：用 sh 跑一行命令
//! （`aigit-upstream.ssh` 照 `GIT_SSH_COMMAND`）；后台起停进程直接复用 `aigit-plugin-kit`。

use std::process::Command;

pub use aigit_plugin_kit::platform::{
    is_process_alive as is_alive, spawn_detached, terminate_pid as kill_pid,
};

/// 用 sh 跑 `script`，后面的参数是 `$1`…（第 0 个参数是 `script` 本身，照 git）。
pub fn shell_command(script: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(imp::shell());
    cmd.args(["-c", &format!("{script} \"$@\""), script]);
    cmd.args(args);
    cmd
}

#[cfg(unix)]
mod imp {
    use std::path::PathBuf;

    pub fn shell() -> PathBuf {
        "sh".into()
    }
}

#[cfg(windows)]
mod imp {
    use aigit_plugin_kit::platform::on_path;
    use std::path::PathBuf;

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
}
