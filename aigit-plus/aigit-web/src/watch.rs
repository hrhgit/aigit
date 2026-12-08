//! 后台事件监听：直接跑内核的 `aigit events --since N --wait 30 --json`，
//! 有新事件就叫醒 `Hub`，停服时立即终止在等的子进程，不登记 `aigit.onEvent`。

use crate::fetch::Source;
use crate::hub::Hub;
use crate::platform;
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// 每次 `aigit events --wait` 等多久（秒）。
const WAIT_SECS: &str = "30";
/// `aigit events` 出错后退避多久再试。
const ERROR_BACKOFF: Duration = Duration::from_secs(1);

pub struct Watcher {
    stop: AtomicBool,
    child_pid: Mutex<Option<u32>>,
    wake: Condvar,
}

impl Watcher {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            child_pid: Mutex::new(None),
            wake: Condvar::new(),
        })
    }

    /// 叫停监听线程，并立即杀掉正在等待的 `aigit events --wait` 子进程。
    pub fn stop(&self) {
        let mut guard = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
        self.stop.store(true, Ordering::SeqCst);
        if let Some(pid) = guard.take() {
            platform::kill_pid(pid);
        }
        self.wake.notify_all();
    }

    /// 一直监听本机中心的新事件，直到 `stop()` 被调用。
    pub fn run(&self, hub: &Arc<Hub>) {
        let mut at = hub.health().0;
        while !self.stop.load(Ordering::SeqCst) {
            let since = at.max(hub.health().0);
            match self.wait_once(hub.source(), since) {
                Some(v) if v["ok"] != false => {
                    if let Some(next) = v["next"].as_i64()
                        && next > at
                    {
                        at = next;
                        if next > hub.health().0 {
                            hub.poke();
                        }
                    }
                }
                _ => {
                    if self.stop.load(Ordering::SeqCst) || !hub.source().git.data_dir.is_dir() {
                        break;
                    }
                    let guard = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
                    if !self.stop.load(Ordering::SeqCst) {
                        let _ = self.wake.wait_timeout(guard, ERROR_BACKOFF);
                    }
                }
            }
        }
    }

    fn wait_once(&self, source: &Source, since: i64) -> Option<Value> {
        let since_text = since.to_string();
        let mut cmd = Command::new(aigit_plugin_kit::aigit::exe());
        cmd.args([
            "events",
            "--since",
            &since_text,
            "--wait",
            WAIT_SECS,
            "--json",
        ])
        .current_dir(&source.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        for var in aigit_plugin_kit::git::LOCATION_VARS {
            cmd.env_remove(var);
        }
        let mut child = spawn_while_active(&self.stop, &self.child_pid, || {
            let child = cmd.spawn()?;
            Ok((child.id(), child))
        })?;
        let mut buf = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_end(&mut buf);
        }
        {
            let mut guard = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        let _ = child.wait();
        serde_json::from_slice(&buf).ok()
    }
}

/// 在持有 `running` 锁的前提下检查 `stop`、启动子进程并登记 PID，消除 spawn 与 stop 竞态。
fn spawn_while_active<T>(
    stop: &AtomicBool,
    running: &Mutex<Option<u32>>,
    spawn: impl FnOnce() -> std::io::Result<(u32, T)>,
) -> Option<T> {
    let mut guard = running.lock().unwrap_or_else(|e| e.into_inner());
    if stop.load(Ordering::SeqCst) {
        return None;
    }
    let (pid, handle) = spawn().ok()?;
    *guard = Some(pid);
    Some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_while_active_skips_when_already_stopped() {
        let stop = AtomicBool::new(true);
        let running = Mutex::new(None);
        let mut called = false;
        let got: Option<()> = spawn_while_active(&stop, &running, || {
            called = true;
            Ok((123, ()))
        });
        assert!(got.is_none());
        assert!(!called, "已停止时不得再拉起子进程");
    }
}
