//! 所有正在交接的仓库共用一个截止时间，连同 status 和 _tick 的执行时间。
use super::{PkgStore, Usage, plugin_command};
use serde_json::Value;
use std::io::{self, Read, Seek};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const BUDGET: Duration = Duration::from_secs(5);
const GRACE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(150);

pub(super) struct Running {
    pub pid: Option<u64>,
    pub outdated: bool,
}

pub(super) fn check(store: &PkgStore, user: &Usage, deadline: Instant) -> Result<Running, String> {
    let bin = store.stable_bin(&format!("aigit-{}", user.id));
    let call = |args: &[&str]| bounded(plugin_command(store, &bin, &user.repo, args), deadline);
    let mut last = Err("未能核对常驻服务".to_string());
    let mut missing_since = None;
    let mut ticked = false;
    while Instant::now() < deadline {
        let response = call(&["status", "--json"]);
        if response
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::TimedOut)
        {
            break;
        }
        let status = response
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_default();
        if status["ok"] == false || !status["running"].is_boolean() {
            last = Err("常驻服务状态未知".into());
        } else if status["running"] == true {
            missing_since = None;
            if status["starting"] == true
                || status["daemon_verified"] == false
                || !status["daemon_outdated"].is_boolean()
            {
                last = Err("尚未核实常驻程序身份".into());
            } else {
                let running = Running {
                    pid: status["pid"].as_u64(),
                    outdated: status["daemon_outdated"] == true,
                };
                if !running.outdated {
                    return Ok(running);
                }
                last = Ok(running);
            }
        } else {
            last = Err("常驻服务未恢复运行".into());
            let since = missing_since.get_or_insert_with(Instant::now);
            if !ticked && since.elapsed() >= GRACE {
                ticked = true;
                let _ = call(&["_tick"]);
                continue;
            }
        }
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
    last
}

// 子进程输出写入临时文件，避免等管道 EOF 时越过交接总时限。
fn bounded(mut command: Command, deadline: Instant) -> io::Result<String> {
    let mut output = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(status.to_string()));
            }
            output.rewind()?;
            let mut text = String::new();
            output.read_to_string(&mut text)?;
            return Ok(text);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
