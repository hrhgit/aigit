//! 本机服务：和服务器保持一条连接，一有事就同步一次；断了按退避重连。
//!
//! 照 git 的 `fsmonitor--daemon`：配了 `aigit-upstream.remote` 之后，本机第一次
//! 需要同步时（被告诉事件、被问落地）由插件拉起，之后一直跑着；也可以
//! `aigit upstream start|stop`。每个仓库一个，进程号直接写在已锁的 `upstream/daemon.lock` 里。

use crate::clock::{Backoff, Clock};
use crate::config::Config;
use crate::link::Link;
use crate::machine::{Machine, SERVER_SEQ};
use crate::pipe::PipeLink;
use crate::{Result, platform};
use aigit_plugin_kit::git::Git;
use serde_json::Value;
use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// 测试用：设了就不自动拉起本机服务（`start` 照样能起）。
pub const NO_DAEMON_ENV: &str = "AIGIT_UPSTREAM_NO_DAEMON";

/// 供 Windows（强制文件锁阻塞跨进程读锁文件）回退读取的进程号元信息键。
const DAEMON_PID_META: &str = "daemon_pid";

fn dir(git: &Git) -> PathBuf {
    git.data_dir.join("upstream")
}

fn lock_path(git: &Git) -> PathBuf {
    dir(git).join("daemon.lock")
}

fn open_lock(git: &Git, create: bool) -> Result<Option<File>> {
    let path = lock_path(git);
    if !create && !path.exists() {
        return Ok(None);
    }
    if create {
        std::fs::create_dir_all(dir(git))?;
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)?;
    Ok(Some(file))
}

fn write_lock_pid(file: &mut File, pid: u32) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    writeln!(file, "{pid}")?;
    file.flush()?;
    Ok(())
}

/// 从已锁住的 `daemon.lock` 读 PID；仅在读操作本身报系统错误（如 Windows 强制锁）时回退 `state.db`。
fn read_locked_pid(file: &mut File, git: &Git) -> u32 {
    let mut text = String::new();
    match file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.read_to_string(&mut text))
    {
        Ok(_) => text.trim().parse().unwrap_or(0),
        Err(_) => {
            if !dir(git).join("state.db").is_file() {
                return 0;
            }
            crate::local::State::open(&git.data_dir)
                .ok()
                .and_then(|s| s.meta(DAEMON_PID_META).ok().flatten())
                .and_then(|p| p.trim().parse().ok())
                .unwrap_or(0)
        }
    }
}

/// 持有 `daemon.lock` 的守卫：退出时清空文件里的 PID，避免留下陈旧进程号。
struct DaemonLock(File);

impl Drop for DaemonLock {
    fn drop(&mut self) {
        let _ = self.0.set_len(0);
    }
}

/// 本机服务在跑的话，它的进程号（0 表示刚拿锁、正在写入进程号）。
pub fn running(git: &Git) -> Result<Option<u32>> {
    let Some(mut file) = open_lock(git, false)? else {
        return Ok(None);
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.set_len(0);
            Ok(None)
        }
        Err(TryLockError::WouldBlock) => Ok(Some(read_locked_pid(&mut file, git))),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// 起本机服务（已经在跑就什么也不做）。返回它的进程号。
pub fn start(git: &Git) -> Result<u32> {
    if let Some(pid) = wait_running_pid(git, Duration::from_millis(500))? {
        return Ok(pid);
    }
    Config::load(git)?.remote()?;
    let common = git.common_dir.to_string_lossy().into_owned();
    let exe = aigit_plugin_kit::aigit::exe();
    let spawned = platform::spawn_detached(
        &std::env::current_exe()?,
        &["-C", &common, "_daemon"],
        &git.common_dir,
        &dir(git).join("daemon.log"),
        &[("AIGIT_EXE", exe.as_os_str())],
    )?;
    // 等它拿到锁并把自己的 PID 写进 daemon.lock，`start` 之后马上 `status`/`stop` 就看得到。
    for _ in 0..100 {
        if let Some(pid) = running(git)?
            && pid != 0
        {
            return Ok(pid);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(spawned)
}

/// 若服务已持锁但刚在写 PID（返回 `Some(0)`），短暂等待拿到非零 PID。
fn wait_running_pid(git: &Git, limit: Duration) -> Result<Option<u32>> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match running(git)? {
            None => return Ok(None),
            Some(pid) if pid != 0 => return Ok(Some(pid)),
            Some(0) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Some(0) => return Ok(Some(0)),
            Some(_) => unreachable!(),
        }
    }
}

/// 需要同步时看一眼本机服务在不在，不在就拉起。没配上游时什么也不做。
pub fn ensure(git: &Git) -> Result<()> {
    let off = std::env::var_os(NO_DAEMON_ENV).is_some_and(|v| !v.is_empty() && v != "0");
    if off || Config::load(git)?.remote.is_none() {
        return Ok(());
    }
    start(git).map(|_| ())
}

/// 停掉本机服务。停了是 `true`，本来就没在跑是 `false`。
pub fn stop(git: &Git) -> Result<bool> {
    if running(git)?.is_none() {
        return Ok(false);
    }
    let mut last_killed = 0u32;
    for _ in 0..250 {
        match running(git)? {
            None => return Ok(true),
            Some(pid) if pid != 0 && pid != last_killed => {
                platform::kill_pid(pid);
                last_killed = pid;
            }
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    crate::err("busy", format!("本机服务（进程 {last_killed}）没有停下来"))
}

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

/// 看着本机中心的事件，有需要往上送的新事才叫醒主循环。
fn watch_local(git: &Git) -> Receiver<()> {
    let (tx, rx) = channel();
    let run = crate::run::Runner::new(&git.common_dir);
    let data_dir = git.data_dir.clone();
    std::thread::spawn(move || {
        let mut me = crate::local::State::open(&data_dir)
            .ok()
            .and_then(|s| crate::machine::resolve_machine_id(&s, &run).ok().flatten());
        // 从现在的最后一个事件之后开始看（O(1) 拿尾序号，不拉 10 万条历史事件）。
        let last = run.request(&serde_json::json!({"op": "main"}));
        let mut at = last["last_event"].as_i64().unwrap_or_else(|| {
            crate::local::State::open(&data_dir)
                .ok()
                .and_then(|s| s.seq(crate::machine::LOCAL_SEQ).ok())
                .unwrap_or(0)
        });
        loop {
            let s = at.to_string();
            let got = run.aigit(&["events", "--since", &s, "--wait", "30", "--json"]);
            match got["next"].as_i64() {
                Some(n) if n > at => {
                    at = n;
                    if me.is_none() {
                        me = crate::local::State::open(&data_dir).ok().and_then(|st| {
                            crate::machine::resolve_machine_id(&st, &run).ok().flatten()
                        });
                    }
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
                        && tx.send(()).is_err()
                    {
                        return;
                    }
                }
                Some(_) => {}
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
    /// 配置改了或需要重读，立刻按新配置重连。
    Reconnect,
    /// 连不上或断线，按断网记时并退避重连。
    Offline,
    /// 协议不匹配等错误，断开连接并退避重连，但不误算作断网。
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
    write_lock_pid(&mut file, pid)?;
    let _guard = DaemonLock(file);
    let _ = std::fs::remove_file(dir(git).join("daemon.pid"));

    let mut machine = Machine::from_git(git.clone())?;
    let _ = machine.state.set_meta(DAEMON_PID_META, &pid.to_string());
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
        if live.config.remote.is_none() {
            return Ok(()); // 上游拿掉了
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
    local: &Receiver<()>,
) -> std::result::Result<WakeBy, LoopEnd> {
    let mut waited = Duration::ZERO;
    let mut last_cfg = Duration::ZERO;
    loop {
        let mut saw_local = false;
        while local.try_recv().is_ok() {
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
    local: &Receiver<()>,
    clock: &dyn Clock,
    backoff: &mut Backoff,
) -> LoopEnd {
    loop {
        if !machine.git.data_dir.is_dir() {
            return LoopEnd::Offline;
        }
        match machine.pass(link) {
            Ok(_) => {
                backoff.reset();
                let _ = machine.state.set_meta("offline_since", "");
                // 丢掉本次 `down::scan` 已经读过的旧事件推送，保留更新的事件或信箱推送。
                let seq = machine.state.seq(SERVER_SEQ).unwrap_or(0);
                link.retain_pushes(|p| {
                    !(p["push"] == "events" && p["next"].as_i64().is_some_and(|n| n <= seq))
                });
            }
            Err(e) if e.code == "offline" => {
                eprintln!("aigit-upstream：{}", e.message);
                return LoopEnd::Offline;
            }
            Err(e) if e.code == "protocol" => {
                let _ = machine.state.alarm("protocol", &e.message, clock.unix());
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

/// 被告诉事件时（`on-event`）：看一眼本机服务在不在。
pub fn on_event(git: &Git) -> Result<()> {
    ensure(git)
}

/// 前台同步一次（`aigit upstream`）：连上、送、拿，退出。
pub fn once(git: &Git) -> Result<crate::machine::Report> {
    let config = Config::load(git)?;
    let mut machine = Machine::from_git(git.clone())?;
    let mut link = match PipeLink::connect(git, &config) {
        Ok(l) => l,
        Err(e) => {
            offline(&machine, &config, &crate::clock::SystemClock::default())?;
            return Err(e);
        }
    };
    let report = machine.pass(&mut link as &mut dyn Link);
    if report.is_ok() {
        machine.state.set_meta("offline_since", "")?;
    } else if report.as_ref().is_err_and(|e| e.code == "offline") {
        offline(&machine, &config, &crate::clock::SystemClock::default())?;
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_event_wakes_filters_down_import_follow_main_and_retry() {
        let me = Some("m-alpha");
        let up = Some("aaaa1111");
        // 本机改动、本机主干提交、本机排队/取消都应叫醒。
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

        // 远端导入、follow_main、本插件 retry、冲突/中间态不该自回声叫醒。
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
