//! 本机服务：和服务器保持一条连接，一有事就同步一次；断了按退避重连。
//!
//! 照 git 的 `fsmonitor--daemon`：配了 `aigit-upstream.remote` 之后，本机第一次
//! 需要同步时（被告诉事件、被问落地）由插件拉起，之后一直跑着；也可以
//! `aigit upstream start|stop`。每个仓库一个，进程号直接写在已锁的 `upstream/daemon.lock` 里。

mod watch;

pub use watch::{offline, run};

use crate::config::Config;
use crate::link::Link;
use crate::machine::Machine;
use crate::pipe::PipeLink;
use crate::{Result, platform};
use aigit_plugin_kit::git::Git;
use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

/// 测试用：设了就不自动拉起本机服务（`start` 照样能起）。
pub const NO_DAEMON_ENV: &str = "AIGIT_UPSTREAM_NO_DAEMON";

/// 供 Windows（强制文件锁阻塞跨进程读锁文件）回退读取的进程号元信息键。
pub(super) const DAEMON_PID_META: &str = "daemon_pid";

pub(super) fn dir(git: &Git) -> PathBuf {
    git.data_dir.join("upstream")
}

fn lock_path(git: &Git) -> PathBuf {
    dir(git).join("daemon.lock")
}

pub(super) fn open_lock(git: &Git, create: bool) -> Result<Option<File>> {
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

pub(super) fn write_lock_pid(file: &mut File, pid: u32) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    writeln!(file, "{pid}")?;
    file.flush()?;
    Ok(())
}

/// 从已锁住的 `daemon.lock` 读 PID；仅在读操作本身报系统错误（如 Windows 强制锁）时只读回退 `state.db`。
fn read_locked_pid(file: &mut File, git: &Git) -> u32 {
    let mut text = String::new();
    match file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.read_to_string(&mut text))
    {
        Ok(_) => text.trim().parse().unwrap_or(0),
        Err(_) => crate::local::State::open_readonly(&git.data_dir)
            .ok()
            .flatten()
            .and_then(|s| s.meta(DAEMON_PID_META).ok().flatten())
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(0),
    }
}

/// 持有 `daemon.lock` 的守卫：退出时清空文件里的 PID，避免留下陈旧进程号。
pub(super) struct DaemonLock(pub(super) File);

impl Drop for DaemonLock {
    fn drop(&mut self) {
        let _ = self.0.set_len(0);
    }
}

/// 本机服务在跑的话，它的进程号（0 表示刚拿锁、正在写入进程号）。
/// 只读目录或只读锁文件下不得失败也不改写锁文件（M1）。
pub fn running(git: &Git) -> Result<Option<u32>> {
    let path = lock_path(git);
    if !path.exists() {
        return Ok(None);
    }
    let (mut file, writable) = match File::options()
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
    {
        Ok(f) => (f, true),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            (File::options().read(true).open(&path)?, false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Ok(()) => {
            if writable {
                let _ = file.set_len(0);
            }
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
    crate::role::require_client(git)?;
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

/// 需要同步时看一眼本机服务在不在，不在就拉起。没配上游或角色不是客户端时什么也不做。
pub fn ensure(git: &Git) -> Result<()> {
    let off = std::env::var_os(NO_DAEMON_ENV).is_some_and(|v| !v.is_empty() && v != "0");
    if off {
        return Ok(());
    }
    let role = crate::role::inspect(git)?;
    if role.role != crate::role::Role::Client || role.remote.is_none() || !role.conflicts.is_empty()
    {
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

/// 被告诉事件时（`on-event`）：看一眼本机服务在不在。
pub fn on_event(git: &Git) -> Result<()> {
    ensure(git)
}

/// 前台同步一次（`aigit upstream`）：先校验客户端角色（不建库、不写警报），再连上、送、拿并退出。
pub fn once(git: &Git) -> Result<crate::machine::Report> {
    crate::role::require_client(git)?;
    let config = Config::load(git)?;
    config.remote()?;
    let mut machine = Machine::from_git(git.clone())?;
    let mut link = match PipeLink::connect(git, &config) {
        Ok(l) => l,
        Err(e) => {
            let _ = machine.check_installed();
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
