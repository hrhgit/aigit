//! 本机服务的长连接主循环、本机事件监听与配置热检。

use super::{DaemonLock, dir};
use crate::Result;
use crate::clock::{Backoff, Clock};
use crate::config::Config;
use crate::link::Link;
use crate::machine::{Machine, SERVER_SEQ};
use crate::pipe::PipeLink;
use crate::reaction::{self, Reaction};
use aigit_plugin_kit::git::{ConfigWatch, Git};
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

enum LocalWake {
    Event,
    MachineChanged,
}

struct LocalWatcher {
    run: crate::run::Runner,
    me: Option<String>,
    at: i64,
    known_remote: HashSet<String>,
}

impl LocalWatcher {
    fn init(git: &Git) -> Self {
        let run = crate::run::Runner::new(&git.common_dir);
        let data_dir = &git.data_dir;
        let last = run.request(&serde_json::json!({"op": "main"}));
        let me = last["machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from);
        // 从现在的最后一个事件之后开始看（O(1) 拿尾序号，不拉 10 万条历史事件）。
        let at = last["last_event"].as_i64().unwrap_or_else(|| {
            crate::local::State::open(data_dir)
                .ok()
                .and_then(|s| s.seq(crate::machine::LOCAL_SEQ).ok())
                .unwrap_or(0)
        });
        Self {
            run,
            me,
            at,
            known_remote: HashSet::new(),
        }
    }

    /// 核对本机中心最新机器号与事件尾号：换号立刻通知重连，中心重建时重置游标。
    fn refresh_main(&mut self, unknown_by: &[String], next: i64) -> Option<LocalWake> {
        let info = self.run.request(&serde_json::json!({"op": "main"}));
        let tail = info["last_event"].as_i64();
        if let Some(live) = info["machine"].as_str().filter(|v| !v.is_empty()) {
            if self.me.as_deref() != Some(live) {
                let had_old = self.me.is_some();
                self.me = Some(live.to_string());
                self.known_remote.clear();
                self.at = match tail {
                    Some(t) if t < self.at => t,
                    _ => self.at.max(next),
                };
                if had_old {
                    return Some(LocalWake::MachineChanged);
                }
            } else {
                for b in unknown_by {
                    self.known_remote.insert(b.clone());
                }
            }
        }
        if let Some(t) = tail
            && t < self.at
        {
            self.at = 0;
        }
        None
    }

    /// 拉一轮事件（带 `--kind` 正向清单）；仅在超时、收到动主干事件或陌生机器号时才读 `op:"main"`。
    fn step(&mut self, tx: &Sender<LocalWake>) -> bool {
        let since = self.at.to_string();
        let mut args = vec!["events", "--since", &since, "--wait", "30", "--json"];
        crate::events::push_kind_args(&mut args, crate::events::LOCAL_WATCH_KINDS);
        let got = self.run.aigit(&args);
        let Some(next) = got["next"].as_i64() else {
            std::thread::sleep(Duration::from_secs(5));
            return true;
        };
        let events = got["events"].as_array().cloned().unwrap_or_default();
        let timed_out = got["ok"] == true && events.is_empty();
        let moved_main = events
            .iter()
            .any(|e| crate::events::is_main_moving(e["kind"].as_str().unwrap_or("")));
        let mut unknown_by = Vec::new();
        for e in &events {
            if let Some(by) = e["data"]["who"]["machine_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                && self.me.as_deref() != Some(by)
                && !self.known_remote.contains(by)
                && !unknown_by.iter().any(|seen: &String| seen == by)
            {
                unknown_by.push(by.to_string());
            }
        }
        if (timed_out || moved_main || !unknown_by.is_empty())
            && let Some(wake) = self.refresh_main(&unknown_by, next)
        {
            return tx.send(wake).is_ok();
        }
        if next > self.at {
            self.at = next;
            if !events.is_empty() {
                let has_main = events.iter().any(|e| e["kind"] == "main_advanced");
                let upstream_main = if has_main {
                    self.run.rev(crate::up::UPSTREAM_MAIN).ok().flatten()
                } else {
                    None
                };
                if events.iter().any(|e| {
                    crate::events::local_event_wakes(
                        e,
                        self.me.as_deref(),
                        upstream_main.as_deref(),
                    )
                }) {
                    return tx.send(LocalWake::Event).is_ok();
                }
            }
        }
        true
    }
}

/// 看着本机中心的事件，有需要往上送的新事才叫醒主循环。
fn watch_local(git: &Git) -> Receiver<LocalWake> {
    let (tx, rx) = channel();
    let git = git.clone();
    std::thread::spawn(move || {
        let mut watcher = LocalWatcher::init(&git);
        while watcher.step(&tx) {}
    });
    rx
}

enum LoopEnd {
    /// 配置或本机身份改了，立刻重连。
    Reconnect,
    /// 连不上或断线，按断网记时并退避重连。
    Offline,
    /// 协议不匹配或同号等错误，断开连接并退避重连，但不误算作断网。
    Backoff,
    /// 角色改了或不再是合法客户端，守护进程退出。
    Exit,
}

enum Reload {
    Keep,
    Reconnect,
    Exit,
}

/// 本机服务的主循环（`_daemon`）。拿不到锁（已经有一个在跑）就退出。
pub fn run(git: &Git, clock: &dyn Clock) -> Result<()> {
    let Some(guard) = DaemonLock::acquire(git)? else {
        return Ok(());
    };
    let pid = std::process::id();
    crate::compat::cleanup_legacy_daemon_pid(&dir(git));
    let mut machine = Machine::from_git(git.clone())?;
    machine.daemon_instance = Some(guard.instance().to_string());
    // 等 state.db 完成建表后再向 daemon.lock 写 PID，让 `start` 返回后紧跟的只读 `status` 立即可读。
    guard.publish_pid(&machine.state, pid)?;
    let local = watch_local(git);
    let mut cfg_watch = ConfigWatch::new(&git.common_dir);
    let mut backoff = Backoff::default();
    loop {
        if !git.data_dir.is_dir() {
            return Ok(()); // 仓库没了
        }
        let mut cfg = match cfg_watch.get_or_load(|| Config::load(git)) {
            Ok(cfg) => cfg.clone(),
            Err(e) => {
                let _ = machine.state.alarm("config", &e.message, clock.unix());
                eprintln!("aigit-upstream：读配置出错：{}", e.message);
                clock.sleep(backoff.wait());
                continue;
            }
        };
        if let Err(e) = crate::role::check(&cfg, crate::role::Need::Client) {
            eprintln!("aigit-upstream：本机服务退出：{}", e.message);
            return Ok(());
        }
        if let Err(e) = cfg.validate_timing() {
            let _ = machine.state.alarm("config", &e.message, clock.unix());
            eprintln!("aigit-upstream：读配置出错：{}", e.message);
            clock.sleep(backoff.wait());
            continue;
        }
        match PipeLink::connect(git, &cfg) {
            Ok(mut link) => {
                let _ = machine.state.clear_alarm("config");
                match connected(
                    &mut machine,
                    &mut link,
                    &mut cfg,
                    &mut cfg_watch,
                    &local,
                    clock,
                    &mut backoff,
                ) {
                    LoopEnd::Reconnect => continue,
                    LoopEnd::Exit => return Ok(()),
                    LoopEnd::Backoff => {
                        clock.sleep(backoff.wait());
                        continue;
                    }
                    LoopEnd::Offline => {
                        let _ = machine.check_installed_with(&cfg);
                        offline(&machine, &cfg, clock)?;
                        clock.sleep(backoff.wait());
                    }
                }
            }
            Err(e) => {
                match super::handle_connect_error(&machine, &cfg, clock, &e)? {
                    super::ConnectErrorKind::Config => {
                        eprintln!("aigit-upstream：配置无效：{}", e.message);
                    }
                    super::ConnectErrorKind::Offline => {
                        eprintln!("aigit-upstream：连不上服务器：{}", e.message);
                    }
                }
                clock.sleep(backoff.wait());
            }
        }
    }
}

/// 热检配置：文件戳未变不起 `git config`；角色变化或配错立刻退出；仅 `interval`/`alarmAfter` 变化原位生效；连接参数变化或读错则重连。
fn reload_config(
    machine: &Machine,
    cfg: &mut Config,
    cfg_watch: &mut ConfigWatch<Config>,
) -> Reload {
    let (now, changed) = match cfg_watch.get_or_load_changed(|| Config::load(&machine.git)) {
        Ok(res) => res,
        Err(_) => return Reload::Reconnect,
    };
    if !changed {
        return Reload::Keep;
    }
    if let Err(e) = crate::role::check(now, crate::role::Need::Client) {
        eprintln!(
            "aigit-upstream：角色或远端变化，本机服务退出：{}",
            e.message
        );
        return Reload::Exit;
    }
    if now.validate_timing().is_err() {
        return Reload::Reconnect;
    }
    let _ = machine.state.clear_alarm("config");
    if cfg.connection_changed(now) {
        return Reload::Reconnect;
    }
    *cfg = now.clone();
    Reload::Keep
}

enum WakeBy {
    Local,
    Push,
    Timer,
}

/// 等待下一次同步触发（本机事件、服务器推送、定时兜底，期间每秒检查一次配置文件戳热变更）。
fn wait_next(
    machine: &Machine,
    link: &mut PipeLink,
    cfg: &mut Config,
    cfg_watch: &mut ConfigWatch<Config>,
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
            match reload_config(machine, cfg, cfg_watch) {
                Reload::Keep => {}
                Reload::Reconnect => return Err(LoopEnd::Reconnect),
                Reload::Exit => return Err(LoopEnd::Exit),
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
    cfg: &mut Config,
    cfg_watch: &mut ConfigWatch<Config>,
    local: &Receiver<LocalWake>,
    clock: &dyn Clock,
    backoff: &mut Backoff,
) -> LoopEnd {
    loop {
        if !machine.git.data_dir.is_dir() {
            return LoopEnd::Offline;
        }
        match machine.pass_with_config(link, cfg) {
            Ok(report) => {
                backoff.reset();
                let _ = machine.state.set_meta("offline_since", "");
                // 丢掉本次 `down::scan` 已读过的旧事件推送，以及本轮 `down::mail` 已见过的旧信箱推送。
                let seq = machine.state.seq(SERVER_SEQ).unwrap_or(0);
                let seen_mail = machine.seen_mail_id;
                link.retain_pushes(|p| {
                    if p["push"] == "events" {
                        return p["next"].as_i64().is_none_or(|n| n > seq);
                    }
                    if p["push"] == "mail" {
                        return p["max_id"].as_i64().is_none_or(|id| id > seen_mail);
                    }
                    true
                });
                if report.reconnect {
                    return LoopEnd::Reconnect;
                }
            }
            Err(e) => match reaction::classify(&e.code) {
                Reaction::Offline => {
                    eprintln!("aigit-upstream：{}", e.message);
                    return LoopEnd::Offline;
                }
                Reaction::SameNameAlarm => {
                    let _ = reaction::record_pass_error(machine, cfg, clock, &e);
                    eprintln!("aigit-upstream：{}", e.message);
                    return LoopEnd::Backoff;
                }
                Reaction::Transient => {
                    eprintln!(
                        "aigit-upstream：同步遇到临时错误（{}）：{}",
                        e.code, e.message
                    );
                    clock.sleep(backoff.wait());
                    match reload_config(machine, cfg, cfg_watch) {
                        Reload::Keep => {}
                        Reload::Reconnect => return LoopEnd::Reconnect,
                        Reload::Exit => return LoopEnd::Exit,
                    }
                    continue;
                }
                Reaction::Divergence(_) | Reaction::SyncAlarm => {
                    let _ = reaction::record_pass_error(machine, cfg, clock, &e);
                    eprintln!("aigit-upstream：同步出错（{}）：{}", e.code, e.message);
                    clock.sleep(backoff.wait());
                    match reload_config(machine, cfg, cfg_watch) {
                        Reload::Keep => {}
                        Reload::Reconnect => return LoopEnd::Reconnect,
                        Reload::Exit => return LoopEnd::Exit,
                    }
                    continue;
                }
            },
        }
        let wake = match wait_next(machine, link, cfg, cfg_watch, local) {
            Ok(w) => w,
            Err(end) => return end,
        };
        let _ = link.pushes();
        // 本机事件攒 `interval` 秒一起送；服务器推下来的马上处理。
        if matches!(wake, WakeBy::Local)
            && let Ok(interval) = cfg.interval()
        {
            clock.sleep(interval);
        }
        match reload_config(machine, cfg, cfg_watch) {
            Reload::Keep => {}
            Reload::Reconnect => return LoopEnd::Reconnect,
            Reload::Exit => return LoopEnd::Exit,
        }
    }
}

/// 连不上：记下从什么时候起，超过 `aigit-upstream.alarmAfter` 记一条警报。
pub fn offline(machine: &Machine, config: &Config, clock: &dyn Clock) -> Result<()> {
    let alarm_after = config.alarm_after()?;
    let now = clock.unix();
    let since = machine.state.meta("offline_since")?;
    let since = match since.and_then(|s| s.parse::<i64>().ok()) {
        Some(s) => s,
        None => {
            machine.state.set_meta("offline_since", &now.to_string())?;
            now
        }
    };
    if crate::config::alarm_elapsed(now - since, alarm_after) {
        let text = format!("连不上服务器已经 {} 秒，本机服务一直在重连", now - since);
        machine.state.alarm("offline", &text, since)?;
    }
    Ok(())
}
