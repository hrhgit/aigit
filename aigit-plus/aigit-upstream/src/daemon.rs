//! 本机服务：和服务器保持一条连接，一有事就同步一次；断了按退避重连。
//!
//! 照 git 的 `fsmonitor--daemon`：配了 `aigit-upstream.remote` 之后，本机第一次
//! 需要同步时（被告诉事件、被问落地）由插件拉起，之后一直跑着；也可以
//! `aigit upstream start|stop`。每个仓库一个，靠文件锁 `upstream/daemon.lock`。

use crate::clock::{Backoff, Clock};
use crate::config::Config;
use crate::link::Link;
use crate::machine::Machine;
use crate::pipe::PipeLink;
use crate::{Result, platform};
use aigit_plugin_kit::git::Git;
use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// 测试用：设了就不自动拉起本机服务（`start` 照样能起）。
pub const NO_DAEMON_ENV: &str = "AIGIT_UPSTREAM_NO_DAEMON";

fn dir(git: &Git) -> PathBuf {
    git.data_dir.join("upstream")
}

fn lock_file(git: &Git) -> Result<File> {
    std::fs::create_dir_all(dir(git))?;
    let path = dir(git).join("daemon.lock");
    Ok(File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?)
}

/// 本机服务在跑的话，它的进程号。
pub fn running(git: &Git) -> Result<Option<u32>> {
    let file = lock_file(git)?;
    match file.try_lock() {
        Ok(()) => Ok(None),
        Err(TryLockError::WouldBlock) => {
            let pid = std::fs::read_to_string(dir(git).join("daemon.pid")).unwrap_or_default();
            Ok(Some(pid.trim().parse().unwrap_or(0)))
        }
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// 起本机服务（已经在跑就什么也不做）。返回它的进程号。
pub fn start(git: &Git) -> Result<u32> {
    if let Some(pid) = running(git)? {
        return Ok(pid);
    }
    Config::load(git)?.remote()?;
    let common = git.common_dir.to_string_lossy().into_owned();
    let exe = aigit_plugin_kit::aigit::exe();
    let pid = platform::spawn_detached(
        &std::env::current_exe()?,
        &["-C", &common, "_daemon"],
        &git.common_dir,
        &dir(git).join("daemon.log"),
        &[("AIGIT_EXE", exe.as_os_str())],
    )?;
    // 等它拿到锁，`start` 之后马上 `status` 就看得到。
    for _ in 0..100 {
        if running(git)?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(pid)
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
    let Some(pid) = running(git)? else {
        return Ok(false);
    };
    platform::kill_pid(pid);
    for _ in 0..250 {
        if running(git)?.is_none() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    crate::err("busy", format!("本机服务（进程 {pid}）没有停下来"))
}

/// 看着本机中心的事件，有新的就叫醒主循环。
fn watch_local(git: &Git) -> Receiver<()> {
    let (tx, rx) = channel();
    let run = crate::run::Runner::new(&git.common_dir);
    let data_dir = git.data_dir.clone();
    std::thread::spawn(move || {
        // 从现在的最后一个事件之后开始看（O(1) 拿尾序号，不拉 10 万条历史事件）。
        let last = run.aigit(&["plugin", "ls", "--json"]);
        let mut at = last["last_event"].as_i64().unwrap_or_else(|| {
            crate::local::State::open(&data_dir)
                .ok()
                .and_then(|s| s.seq(crate::machine::LOCAL_SEQ).ok())
                .unwrap_or(0)
        });
        loop {
            let s = at.to_string();
            let since = run.aigit(&["events", "--since", &s, "--wait", "30", "--json"]);
            match since["next"].as_i64() {
                Some(n) if n > at => {
                    at = n;
                    if tx.send(()).is_err() {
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

enum LoopEnd {
    /// 配置改了，立刻按新配置重连。
    Reconnect,
    /// 连不上或断线，按断网记时并退避重连。
    Offline,
    /// 协议不匹配等错误，断开连接并退避重连，但不误算作断网。
    Backoff,
}

/// 本机服务的主循环（`_daemon`）。拿不到锁（已经有一个在跑）就退出。
pub fn run(git: &Git, clock: &dyn Clock) -> Result<()> {
    let lock = lock_file(git)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    std::fs::write(dir(git).join("daemon.pid"), std::process::id().to_string())?;
    let local = watch_local(git);
    let mut backoff = Backoff::default();
    let mut machine = Machine::from_git(git.clone())?;
    loop {
        if !git.data_dir.is_dir() {
            return Ok(()); // 仓库没了
        }
        let config = Config::load(git)?;
        if config.remote.is_none() {
            return Ok(()); // 上游拿掉了
        }
        match PipeLink::connect(git, &config) {
            Ok(mut link) => match connected(
                &mut machine,
                &mut link,
                &config,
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
            Err(e) => eprintln!("aigit-upstream：连不上服务器：{}", e.message),
        }
        offline(&machine, &config, clock)?;
        clock.sleep(backoff.wait());
    }
}

/// 连着的时候：同步一次，等事，再同步。
fn connected(
    machine: &mut Machine,
    link: &mut PipeLink,
    config: &Config,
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
                if Config::load(&machine.git)
                    .map(|c| c.remote != config.remote)
                    .unwrap_or(true)
                {
                    return LoopEnd::Reconnect;
                }
                continue;
            }
        }
        // 等服务器推下来的、本机的事件，或者半分钟（顺便看看连接还在不在）。
        let mut waited = Duration::ZERO;
        loop {
            while local.try_recv().is_ok() {
                waited = Duration::MAX;
            }
            if waited == Duration::MAX {
                break;
            }
            match link.wait_push(Duration::from_millis(100)) {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => return LoopEnd::Offline,
            }
            waited += Duration::from_millis(100);
            if waited >= Duration::from_secs(30) || !machine.git.data_dir.is_dir() {
                break;
            }
        }
        let _ = link.pushes();
        // 攒一会儿一起送。
        clock.sleep(config.interval);
        if Config::load(&machine.git)
            .map(|c| c.remote != config.remote)
            .unwrap_or(true)
        {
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
