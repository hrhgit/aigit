//! aigit-web 里唯一能写操作系统专有做法的文件：在后台起服务、停不下来时杀掉它。

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// 日志超过这么大就清空重写（1 MiB）。
const LOG_MAX: u64 = 1 << 20;

/// 在后台起 `exe args…`：比叫它的程序活得久，不占它的标准输入输出。输出接在 `log` 后面。
/// 给出新进程的号。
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
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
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
    cmd.spawn().map(|child| child.id())
}

/// 杀掉一个进程（叫它停它不停的时候用）。
pub fn kill_pid(pid: u32) -> bool {
    let (program, args) = imp::kill_command(pid);
    Command::new(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(windows))]
mod imp {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    pub fn detach(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn kill_command(pid: u32) -> (&'static str, Vec<String>) {
        ("kill", vec!["-s".into(), "KILL".into(), pid.to_string()])
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const HANDLE_FLAG_INHERIT: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    /// 不让后台进程继承我们的标准输入输出：不然等我们输出的人要一直等到它退出。
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let ours = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in ours {
            // SAFETY: 只把句柄的值交给系统，不留着它；无效的句柄调用失败，无害。
            unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }

    pub fn kill_command(pid: u32) -> (&'static str, Vec<String>) {
        (
            "taskkill",
            vec!["/F".into(), "/PID".into(), pid.to_string()],
        )
    }
}
