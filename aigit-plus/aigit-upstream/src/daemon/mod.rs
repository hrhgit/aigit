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
use aigit_plugin_kit::fsutil::{FileLock, probe_lock_busy, try_lock_exclusive};
use aigit_plugin_kit::git::Git;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

/// 测试用：设了就不自动拉起本机服务（`start` 照样能起）。
pub const NO_DAEMON_ENV: &str = "AIGIT_UPSTREAM_NO_DAEMON";

/// 供 Windows（强制文件锁阻塞跨进程读锁文件）回退读取的进程号与实例标识元信息键。
pub(super) const DAEMON_PID_META: &str = "daemon_pid";
pub(super) const DAEMON_INSTANCE_META: &str = "daemon_instance";

/// 生成一次性的客户端会话实例标识（区分同主机同路径拷贝的并发连接，每次进程启动或按需同步唯一）。
pub fn fresh_instance_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("i-{}-{nanos:x}-{seq}", std::process::id())
}

pub(super) fn dir(git: &Git) -> PathBuf {
    git.data_dir.join("upstream")
}

fn lock_path(git: &Git) -> PathBuf {
    dir(git).join("daemon.lock")
}

fn write_lock_pid(mut file: &File, pid: u32) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    writeln!(file, "{pid}")?;
    file.flush()?;
    Ok(())
}

/// 在已确认 `daemon.lock` 被占着时读取锁持有者的 PID；仅在读锁文件报系统错误
/// （如 Windows 强制锁）时只读回退 `state.db`。只信活着的进程号，否则返回 0 表示“正在启动”。
fn read_live_pid(path: &std::path::Path, git: &Git) -> u32 {
    let raw = match File::open(path).and_then(|mut f| {
        let mut text = String::new();
        f.read_to_string(&mut text)?;
        Ok(text)
    }) {
        Ok(text) => text.trim().parse::<u32>().unwrap_or(0),
        Err(_) => crate::local::State::open_readonly(&git.data_dir)
            .ok()
            .flatten()
            .and_then(|s| s.meta(DAEMON_PID_META).ok().flatten())
            .and_then(|p| p.trim().parse::<u32>().ok())
            .unwrap_or(0),
    };
    if raw > 0 && platform::is_alive(raw) {
        raw
    } else {
        0
    }
}

/// 持有 `daemon.lock` 的守卫（走 kit `FileLock`）：只有持锁进程写 PID/实例号，放锁前先清文件与 `state.db` 元信息。
pub(super) struct DaemonLock {
    lock: FileLock,
    data_dir: PathBuf,
    instance: String,
}

impl DaemonLock {
    /// 非阻塞拿 `daemon.lock`；已有守护持锁返回 `Ok(None)`。拿锁后立刻清空旧文件内容防读到上一任残号。
    pub(super) fn acquire(git: &Git) -> Result<Option<Self>> {
        let Some(lock) = try_lock_exclusive(&lock_path(git))? else {
            return Ok(None);
        };
        let _ = lock.file().set_len(0);
        Ok(Some(Self {
            lock,
            data_dir: git.data_dir.clone(),
            instance: fresh_instance_id(),
        }))
    }

    pub(super) fn instance(&self) -> &str {
        &self.instance
    }

    /// 持锁期间把当前进程 PID 与实例号写入 `state.db`，并把纯 PID 写入 `daemon.lock`。
    pub(super) fn publish_pid(&self, state: &crate::local::State, pid: u32) -> Result<()> {
        let _ = state.set_meta(DAEMON_PID_META, &pid.to_string());
        let _ = state.set_meta(DAEMON_INSTANCE_META, &self.instance);
        write_lock_pid(self.lock.file(), pid)
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        // 先清空 PID 与实例号再由 `self.lock` 的 Drop 显式 `unlock()`，避免后任或读者看到上一任残留。
        let _ = self.lock.file().set_len(0);
        if let Ok(st) = crate::local::State::open(&self.data_dir) {
            let _ = st.delete_meta(DAEMON_PID_META);
            let _ = st.delete_meta(DAEMON_INSTANCE_META);
        }
    }
}

/// 本机服务在跑的话，它的进程号（0 表示锁已被占但 PID 尚未写完或上一任残号未覆盖、正在启动）。
/// 只经 kit `probe_lock_busy` 只读探测，绝不改写锁文件（不 `set_len(0)`），也不信任未持锁或已死的 PID。
pub fn running(git: &Git) -> Result<Option<u32>> {
    let path = lock_path(git);
    if !probe_lock_busy(&path)? {
        return Ok(None);
    }
    Ok(Some(read_live_pid(&path, git)))
}

/// 若本机常驻服务正在运行且 PID 存活，只读返回其 `instance`（供同机前台/取消复用，避免误判双会话）。
pub fn running_instance(git: &Git) -> Result<Option<String>> {
    let path = lock_path(git);
    if !probe_lock_busy(&path)? || read_live_pid(&path, git) == 0 {
        return Ok(None);
    }
    Ok(crate::local::State::open_readonly(&git.data_dir)?
        .and_then(|s| s.meta(DAEMON_INSTANCE_META).ok().flatten())
        .filter(|s| !s.trim().is_empty()))
}

/// 统一计算本次 `hello` 应携带的 `(是否有常驻服务, 会话实例号)`。
pub(crate) fn client_hello_identity(
    git: &Git,
    own_daemon_instance: Option<&str>,
) -> Result<(bool, String)> {
    if let Some(inst) = own_daemon_instance.filter(|s| !s.is_empty()) {
        return Ok((true, inst.to_string()));
    }
    if let Some(inst) = running_instance(git)? {
        return Ok((true, inst));
    }
    Ok((false, fresh_instance_id()))
}

/// 起本机服务（已经在跑就什么也不做）。返回它的进程号。
pub fn start(git: &Git) -> Result<u32> {
    let cfg = Config::load(git)?;
    start_with_config(git, &cfg)
}

/// 同 [`start`]，复用已读配置快照。
pub fn start_with_config(git: &Git, cfg: &Config) -> Result<u32> {
    crate::role::check(cfg, crate::role::Need::Client)?;
    cfg.validate_timing()?;
    if let Some(pid) = wait_running_pid(git, Duration::from_millis(500))? {
        return Ok(pid);
    }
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

/// 需要同步时看一眼本机服务在不在，不在就拉起。单机无上游时什么也不做；角色错配一律报 `role_conflict`。
pub fn ensure(git: &Git) -> Result<()> {
    let cfg = Config::load(git)?;
    ensure_with_config(git, &cfg)
}

/// 同 [`ensure`]，复用已读配置快照。
pub fn ensure_with_config(git: &Git, cfg: &Config) -> Result<()> {
    match crate::role::check(cfg, crate::role::Need::Client) {
        Ok(()) => {}
        Err(e) if e.code == "no_remote" => return Ok(()),
        Err(e) => return Err(e),
    }
    let off = std::env::var_os(NO_DAEMON_ENV).is_some_and(|v| !v.is_empty() && v != "0");
    if off {
        return Ok(());
    }
    start_with_config(git, cfg).map(|_| ())
}

/// 停掉本机服务。停了是 `true`，本来就没在跑是 `false`。
pub fn stop(git: &Git) -> Result<bool> {
    if running(git)?.is_none() {
        return Ok(false);
    }
    let mut last_killed = 0u32;
    for _ in 0..250 {
        match running(git)? {
            None => {
                // 持锁清理被信号终止来不及跑 Drop 留下的 PID，放锁前已清空。
                let _ = DaemonLock::acquire(git);
                return Ok(true);
            }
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

/// 同 [`on_event`]，复用已读配置快照。
pub fn on_event_with_config(git: &Git, cfg: &Config) -> Result<()> {
    ensure_with_config(git, cfg)
}

/// `PipeLink::connect` 失败时的分类结果（前台 `once_with_config` 与常驻 `watch::run` 共用）。
pub(super) enum ConnectErrorKind {
    /// 配置无效或缺远端地址（`config`、`no_remote`）：记 `config` 警报，不算掉线。
    Config,
    /// 其余连服失败：清 `config` 警报、核对安装并按掉线计 `offline_since`/`offline`。
    Offline,
}

/// 统一处理 `PipeLink::connect` 失败（前台 `once_with_config` 与常驻 `watch::run` 共用）。
pub(super) fn handle_connect_error(
    machine: &Machine,
    cfg: &Config,
    clock: &dyn crate::clock::Clock,
    err: &crate::Error,
) -> Result<ConnectErrorKind> {
    if matches!(err.code.as_ref(), "config" | "no_remote") {
        machine.state.alarm("config", &err.message, clock.unix())?;
        return Ok(ConnectErrorKind::Config);
    }
    let _ = machine.state.clear_alarm("config");
    let _ = machine.check_installed_with(cfg);
    offline(machine, cfg, clock)?;
    Ok(ConnectErrorKind::Offline)
}

/// 前台同步一次（`aigit upstream`）：单次读配置校验客户端角色（不建库、不写警报），再连上、送、拿并退出。
pub fn once(git: &Git) -> Result<crate::machine::Report> {
    let cfg = Config::load(git)?;
    once_with_config(git, &cfg)
}

/// 同 [`once`]，复用已读配置快照（本轮同步不再起 `git config`）。
pub fn once_with_config(git: &Git, cfg: &Config) -> Result<crate::machine::Report> {
    crate::role::check(cfg, crate::role::Need::Client)?;
    cfg.validate_timing()?;
    let mut machine = Machine::from_git(git.clone())?;
    let clock = crate::clock::SystemClock::default();
    let mut link = match PipeLink::connect(git, cfg) {
        Ok(l) => {
            let _ = machine.state.clear_alarm("config");
            l
        }
        Err(e) => {
            handle_connect_error(&machine, cfg, &clock, &e)?;
            return Err(e);
        }
    };
    let report = machine.pass_with_config(&mut link as &mut dyn Link, cfg);
    match &report {
        Ok(_) => {
            machine.state.set_meta("offline_since", "")?;
        }
        Err(e) => {
            crate::reaction::record_pass_error(&machine, cfg, &clock, e)?;
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_is_readonly_and_ignores_stale_or_dead_pid() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-daemon-lock-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("aigit");
        std::fs::create_dir_all(data_dir.join("upstream")).unwrap();
        let git = Git {
            common_dir: root.clone(),
            data_dir: data_dir.clone(),
            config_error: Some("config"),
        };

        // 1. 锁文件里有上一任残留 PID 但锁未占：running 返回 None 且绝不清空/改写锁文件。
        let path = lock_path(&git);
        std::fs::write(&path, "99999999\n").unwrap();
        assert_eq!(running(&git).unwrap(), None);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "99999999\n",
            "只读 running 不得 set_len(0) 改写锁文件"
        );

        // 2. 持锁但写了一个死 PID：running 返回 Some(0)（正在启动），不信死进程号。
        let guard = DaemonLock::acquire(&git).unwrap().expect("acquire");
        write_lock_pid(guard.lock.file(), 99_999_999).unwrap();
        assert_eq!(running(&git).unwrap(), Some(0));
        assert_eq!(running_instance(&git).unwrap(), None);

        // 3. 持锁且写了活着进程的 PID：running 返回该 PID；放锁后锁文件与 state.db 元信息一并清空。
        let state = crate::local::State::open(&data_dir).unwrap();
        let me = std::process::id();
        let inst = guard.instance().to_string();
        guard.publish_pid(&state, me).unwrap();
        assert_eq!(running(&git).unwrap(), Some(me));
        assert_eq!(
            running_instance(&git).unwrap().as_deref(),
            Some(inst.as_str())
        );
        assert_eq!(
            state.meta(DAEMON_PID_META).unwrap().as_deref(),
            Some(me.to_string().as_str())
        );

        drop(guard);
        assert_eq!(running(&git).unwrap(), None);
        assert_eq!(running_instance(&git).unwrap(), None);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(state.meta(DAEMON_PID_META).unwrap(), None);
        assert_eq!(state.meta(DAEMON_INSTANCE_META).unwrap(), None);

        let _ = std::fs::remove_dir_all(&root);
    }
}
