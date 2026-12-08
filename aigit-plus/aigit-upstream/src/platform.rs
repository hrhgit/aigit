//! aigit-upstream 里唯一能写操作系统专有做法的文件：用 sh 跑一行命令
//! （`aigit-upstream.ssh` 照 `GIT_SSH_COMMAND`）；后台起停进程直接复用 `aigit-plugin-kit`。

use std::process::Command;

pub use aigit_plugin_kit::platform::{
    is_process_alive as is_alive, spawn_detached, terminate_pid as kill_pid,
};

/// 本机主机名（构造客户端位置指纹用于发现跨机拷贝 `.git/aigit/` 的同号冲突）。
pub fn hostname() -> Option<String> {
    imp::hostname()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
}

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

    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
    }

    pub fn shell() -> PathBuf {
        "sh".into()
    }

    pub fn hostname() -> Option<String> {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for `buf.len()` writable bytes during the call.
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
    use aigit_plugin_kit::platform::on_path;
    use std::path::PathBuf;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetComputerNameW(buf: *mut u16, size: *mut u32) -> i32;
    }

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

    pub fn hostname() -> Option<String> {
        let mut buf = [0u16; 256];
        let mut size = buf.len() as u32;
        // SAFETY: `buf` is valid for `size` UTF-16 code units during the call.
        if unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut size) } != 0 {
            return String::from_utf16(&buf[..size as usize]).ok();
        }
        std::env::var("COMPUTERNAME").ok()
    }
}
