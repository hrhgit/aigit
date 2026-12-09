//! 本机服务的长连接主循环、本机事件监听与配置热检。

use super::{DAEMON_PID_META, DaemonLock, dir, open_lock, write_lock_pid};
use crate::Result;
use crate::clock::{Backoff, Clock};
use crate::config::Config;
use crate::link::Link;
use crate::machine::{Machine, SERVER_SEQ};
use crate::pipe::PipeLink;
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::fs::TryLockError;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// 本机中心的一条事件是否需要叫醒本机服务同步：过滤掉 `down::import` 写入的远端改动、
/// `down::follow_main` 同步来的主干前进、以及本插件自己触发的 `queue retry` 等自回声事件。
pub(crate) fn local_event_wakes(e: &Value, me: Option<&str>, upstream_main: Option<&str>) -> bool {
    let kind = e["kind"].as_str().unwrap_or("");
    let by = e["data"]["who"]["machine_id"].as_str();
    match kind {
        "version" | "closed" | "reverted" => match (me, by) {
            (Some(me), Some(by)) => me == by,
            _ => true,
        },
        "main_advanced" => match (upstream_main, e["data"]["to"].as_str()) {
            (Some(up), Some(to)) => up != to,
            _ => true,
        },
        "waiting" => e["data"]["by"].as_str() == Some(crate::NAME),
        "enqueued" => {
            let retry = e["data"]["retry"].as_bool().unwrap_or(false);
            let reask = e["data"]["reask"].as_bool().unwrap_or(false);
            !retry || reask
        }
        "canceled" => true,
        "opened" | "candidate" | "landed" | "rejected" | "noop" | "conflict_found"
        | "conflict_cleared" | "queue_alarm" | "landings_dropped" => false,
        _ => true,
    }
}

enum LocalWake {
    Event,
    MachineChanged,
}

/// 看着本机中心的事件，有需要往上送的新事才叫醒主循环；每轮先核对本机中心当前的机器号，
/// 变了就更新并立刻通知主循环重连长连接（M14）。
fn watch_local(git: &Git) -> Receiver<LocalWake> {
    let (tx, rx) = channel();
    let run = crate::run::Runner::new(&git.common_dir);
    let data_dir = git.data_dir.clone();
    std::thread::spawn(move || {
        let last = run.request(&serde_json::json!({"op": "main"}));
        let mut me = last["machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                crate::local::State::open(&data_dir)
                    .ok()
                    .and_then(|s| crate::machine::resolve_machine_id(&s, &run).ok().flatten())
            });
        // 从现在的最后一个事件之后开始看（O(1) 拿尾序号，不拉 10 万条历史事件）。
        let mut at = last["last_event"].as_i64().unwrap_or_else(|| {
            crate::local::State::open(&data_dir)
                .ok()
                .and_then(|s| s.seq(crate::machine::LOCAL_SEQ).ok())
                .unwrap_or(0)
        });
        loop {
            let s = at.to_string();
            let got = run.aigit(&["events", "--since", &s, "--wait", "30", "--json"]);
            // 每轮核对本机中心最新机器号与事件尾号：本机中心重建/换号后立刻重连，不僵死在旧号上。
            let info = run.request(&serde_json::json!({"op": "main"}));
            if let Some(live) = info["machine"].as_str().filter(|v| !v.is_empty())
                && me.as_deref() != Some(live)
            {
                let had_old = me.is_some();
                me = Some(live.to_string());
                if let Some(tail) = info["last_event"].as_i64()
                    && tail < at
                {
                    at = tail;
                }
                if had_old {
                    if tx.send(LocalWake::MachineChanged).is_err() {
                        return;
                    }
                    continue;
                }
            }
            match got["next"].as_i64() {
                Some(n) if n > at => {
                    at = n;
                    let events = got["events"].as_array().cloned().unwrap_or_default();
                    let has_main = events.iter().any(|e| e["kind"] == "main_advanced");
                    let upstream_main = if has_main {
                        run.rev(crate::up::UPSTREAM_MAIN).ok().flatten()
                    } else {
                        None
                    };
                    if events
                        .iter()
                        .any(|e| local_event_wakes(e, me.as_deref(), upstream_main.as_deref()))
                        && tx.send(LocalWake::Event).is_err()
                    {
                        return;
                    }
                }
                Some(_) => {
                    if let Some(tail) = info["last_event"].as_i64()
                        && tail < at
                    {
                        at = 0;
                    }
                }
                None => std::thread::sleep(Duration::from_secs(5)),
            }
        }
    });
    rx
}

/// 完整配置快照：覆盖 `aigit-upstream.*` 和 `remote.<name>.url`，改任何一项都能热检生效。
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveConfig {
    config: Config,
    remote_url: Option<String>,
}

impl LiveConfig {
    fn load(git: &Git) -> Result<Self> {
        let config = Config::load(git)?;
        let remote_url = match config.remote.as_deref() {
            Some(r) => git.config(&format!("remote.{r}.url"))?,
            None => None,
        };
        Ok(Self { config, remote_url })
    }

    fn needs_reconnect(&self, other: &Self) -> bool {
        self.config.remote != other.config.remote
            || self.remote_url != other.remote_url
            || self.config.ssh != other.config.ssh
    }
}

enum LoopEnd {
    /// 配置或本机身份改了，立刻重连。
    Reconnect,
    /// 连不上或断线，按断网记时并退避重连。
    Offline,
    /// 协议不匹配或同号等错误，断开连接并退避重连，但不误算作断网。
    Backoff,
}

/// 本机服务的主循环（`_daemon`）。拿不到锁（已经有一个在跑）就退出。
pub fn run(git: &Git, clock: &dyn Clock) -> Result<()> {
    let mut file = open_lock(git, true)?.expect("created");
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    let pid = std::process::id();
    let _ = std::fs::remove_file(dir(git).join("daemon.pid"));
    let mut machine = Machine::from_git(git.clone())?;
    let _ = machine.state.set_meta(DAEMON_PID_META, &pid.to_string());
    // 等 state.db 完成建表后再向 daemon.lock 写 PID，让 `start` 返回后紧跟的只读 `status` 立即可读。
    write_lock_pid(&mut file, pid)?;
    let _guard = DaemonLock(file);
    let local = watch_local(git);
    let mut backoff = Backoff::default();
    loop {
        if !git.data_dir.is_dir() {
            return Ok(()); // 仓库没了
        }
        let mut live = match LiveConfig::load(git) {
            Ok(live) => {
                let _ = machine.state.clear_alarm("config");
                live
            }
            Err(e) => {
                let _ = machine.state.alarm("config", &e.message, clock.unix());
                eprintln!("aigit-upstream：读配置出错：{}", e.message);
                clock.sleep(backoff.wait());
                continue;
            }
        };
        if live.config.remote.is_none()
            || crate::role::inspect(git)
                .ok()
                .is_some_and(|r| r.role == crate::role::Role::Server)
        {
            return Ok(()); // 上游拿掉了或切成了服务器角色
        }
        match PipeLink::connect(git, &live.config) {
            Ok(mut link) => match connected(
                &mut machine,
                &mut link,
                &mut live,
                &local,
                clock,
                &mut backoff,
            ) {
                LoopEnd::Reconnect => continue,
                LoopEnd::Backoff => {
                    clock.sleep(backoff.wait());
                    continue;
                }
                LoopEnd::Offline => {}
            },
            Err(e) if e.code == "config" || e.code == "no_remote" => {
                let _ = machine.state.alarm("config", &e.message, clock.unix());
                eprintln!("aigit-upstream：配置无效：{}", e.message);
                clock.sleep(backoff.wait());
                continue;
            }
            Err(e) => eprintln!("aigit-upstream：连不上服务器：{}", e.message),
        }
        let _ = machine.check_installed();
        offline(&machine, &live.config, clock)?;
        clock.sleep(backoff.wait());
    }
}

/// 热检配置：仅 `interval`/`alarmAfter` 变化时原位生效；`remote`/`url`/`ssh` 变化或读错则重连。
fn reload_config(machine: &Machine, live: &mut LiveConfig) -> bool {
    match LiveConfig::load(&machine.git) {
        Ok(now) => {
            let _ = machine.state.clear_alarm("config");
            if live.needs_reconnect(&now) {
                return true;
            }
            *live = now;
            false
        }
        Err(_) => true,
    }
}

enum WakeBy {
    Local,
    Push,
    Timer,
}

/// 等待下一次同步触发（本机事件、服务器推送、定时兜底，期间每秒检查一次配置热变更）。
fn wait_next(
    machine: &Machine,
    link: &mut PipeLink,
    live: &mut LiveConfig,
    local: &Receiver<LocalWake>,
) -> std::result::Result<WakeBy, LoopEnd> {
    let mut waited = Duration::ZERO;
    let mut last_cfg = Duration::ZERO;
    loop {
        let mut saw_local = false;
        while let Ok(w) = local.try_recv() {
            if matches!(w, LocalWake::MachineChanged) {
                return Err(LoopEnd::Reconnect);
            }
            saw_local = true;
        }
        if saw_local {
            return Ok(WakeBy::Local);
        }
        match link.wait_push(Duration::from_millis(100)) {
            Ok(true) => return Ok(WakeBy::Push),
            Ok(false) => {}
            Err(_) => return Err(LoopEnd::Offline),
        }
        waited += Duration::from_millis(100);
        if waited - last_cfg >= Duration::from_secs(1) {
            last_cfg = waited;
            if reload_config(machine, live) {
                return Err(LoopEnd::Reconnect);
            }
        }
        if waited >= Duration::from_secs(30) || !machine.git.data_dir.is_dir() {
            return Ok(WakeBy::Timer);
        }
    }
}

/// 连着的时候：同步一次，等事，再同步。
fn connected(
    machine: &mut Machine,
    link: &mut PipeLink,
    live: &mut LiveConfig,
    local: &Receiver<LocalWake>,
    clock: &dyn Clock,
    backoff: &mut Backoff,
) -> LoopEnd {
    loop {
        if !machine.git.data_dir.is_dir() {
            return LoopEnd::Offline;
        }
        match machine.pass(link) {
            Ok(report) => {
                backoff.reset();
                let _ = machine.state.set_meta("offline_since", "");
                // 丢掉本次 `down::scan` 已经读过的旧事件推送，保留更新的事件或信箱推送。
                let seq = machine.state.seq(SERVER_SEQ).unwrap_or(0);
                link.retain_pushes(|p| {
                    !(p["push"] == "events" && p["next"].as_i64().is_some_and(|n| n <= seq))
                });
                if report.reconnect {
                    return LoopEnd::Reconnect;
                }
            }
            Err(e) if e.code == "offline" => {
                eprintln!("aigit-upstream：{}", e.message);
                return LoopEnd::Offline;
            }
            Err(e)
                if matches!(
                    e.code.as_ref(),
                    "protocol" | "duplicate_machine" | "lands_here_disabled" | "role_conflict"
                ) =>
            {
                let _ = machine.state.alarm(&e.code, &e.message, clock.unix());
                eprintln!("aigit-upstream：{}", e.message);
                return LoopEnd::Backoff;
            }
            Err(e) => {
                let _ = machine.state.alarm("sync", &e.message, clock.unix());
                eprintln!("aigit-upstream：同步出错：{}", e.message);
                clock.sleep(backoff.wait());
                if reload_config(machine, live) {
                    return LoopEnd::Reconnect;
                }
                continue;
            }
        }
        let wake = match wait_next(machine, link, live, local) {
            Ok(w) => w,
            Err(end) => return end,
        };
        let _ = link.pushes();
        // 本机事件攒 `interval` 秒一起送；服务器推下来的马上处理。
        if matches!(wake, WakeBy::Local) {
            clock.sleep(live.config.interval);
        }
        if reload_config(machine, live) {
            return LoopEnd::Reconnect;
        }
    }
}

/// 连不上：记下从什么时候起，超过 `aigit-upstream.alarmAfter` 记一条警报。
pub fn offline(machine: &Machine, config: &Config, clock: &dyn Clock) -> Result<()> {
    let now = clock.unix();
    let since = machine.state.meta("offline_since")?;
    let since = match since.and_then(|s| s.parse::<i64>().ok()) {
        Some(s) => s,
        None => {
            machine.state.set_meta("offline_since", &now.to_string())?;
            now
        }
    };
    if now - since >= config.alarm_after.as_secs() as i64 {
        let text = format!("连不上服务器已经 {} 秒，本机服务一直在重连", now - since);
        machine.state.alarm("offline", &text, since)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_event_wakes_filters_down_import_follow_main_and_retry() {
        let me = Some("m-alpha");
        let up = Some("aaaa1111");
        assert!(local_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": "m-alpha"}}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "main_advanced", "data": {"to": "bbbb2222"}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "waiting", "data": {"by": "upstream"}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "canceled", "data": {}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "enqueued", "data": {"retry": true, "reask": true}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": "m-beta"}}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "closed", "data": {"who": {"machine_id": "m-beta"}}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "main_advanced", "data": {"to": "aaaa1111"}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "enqueued", "data": {"retry": true}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "conflict_found", "data": {}}),
            me,
            up
        ));
    }
}
