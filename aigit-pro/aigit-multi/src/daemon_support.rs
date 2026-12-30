//! 常驻同步程序的辅助设施：唤醒调度、`daemon.log` 写入与截断、PID 记录、
//! 运行版本写入，以及配置/本机中心连接错误的持久化。

use crate::config::Config;
use crate::state::State;
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::log::{self, Level};
use aigit_plugin_kit::platform;
use clap::ValueEnum;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// `daemon.log` 截断上限（1 MiB），超过后保留后半（512 KiB）。
pub const DAEMON_LOG_MAX: u64 = fsutil::DEFAULT_LOG_MAX;
const DAEMON_LOG_KEEP: usize = fsutil::DEFAULT_LOG_KEEP;
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(60);
pub(crate) const MIN_WAKE_STEP: Duration = Duration::from_millis(100);
pub(crate) const START_WAIT_LIMIT: Duration = Duration::from_secs(5);
/// Passed only to the daemon's own command line, so child commands do not
/// inherit how the daemon was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BackgroundMode {
    Start,
    Event,
    Install,
}

/// 决定常驻循环下一次唤醒时刻的输入快照（纯函数可单测）。
#[derive(Debug, Clone)]
pub(crate) struct DaemonSchedule {
    pub poll_interval: Duration,
    pub idle_exit: Duration,
    pub last_round_at: Instant,
    pub last_round_ok: bool,
    pub consecutive_errors: u32,
    pub push_deferred: bool,
    pub last_local_activity: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NextAction {
    RunAt(Instant),
    ExitAt(Instant),
}

/// 全常驻循环唯一一处算“下次什么时候醒”：最短不低于轮询间隔，任何情况不空转；
/// 上一轮出错或有欠推时不退出，出错按指数退避最长 60 秒重试。
pub(crate) fn compute_next_action(s: &DaemonSchedule) -> NextAction {
    let min_wait = s.poll_interval.max(MIN_WAKE_STEP);
    let run_due = if !s.last_round_ok {
        let shift = s.consecutive_errors.saturating_sub(1).min(6);
        let factor = 1u32 << shift;
        let backoff = min_wait
            .saturating_mul(factor)
            .min(MAX_BACKOFF)
            .max(min_wait);
        s.last_round_at + backoff
    } else {
        s.last_round_at + min_wait
    };

    let can_idle_exit = !s.idle_exit.is_zero() && s.last_round_ok && !s.push_deferred;
    if can_idle_exit {
        let idle_due = s.last_local_activity + s.idle_exit;
        if idle_due <= run_due {
            return NextAction::ExitAt(idle_due);
        }
    }
    NextAction::RunAt(run_due)
}

pub(crate) fn write_daemon_pid(lock: &FileLock) {
    let mut file = lock.file();
    if file.set_len(0).is_ok() && file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
    }
}

/// 读取当前常驻同步程序的 PID：优先读 `daemon.lock`（Unix 上立即可读），
/// 读不到（如 Windows 上排他锁拒绝并发读）或其中 PID 已退出时回退 `state.json` 的 `daemon_pid`；
/// 两条路径均经 `platform::is_process_alive` 核对进程存活，避免强杀后极短窗口读到旧 PID。
pub(crate) fn read_daemon_pid(repo: &Repo) -> Option<u32> {
    if let Ok(text) = fs::read_to_string(repo.daemon_lock_path())
        && let Ok(pid) = text.trim().parse::<u32>()
        && pid > 0
        && platform::is_process_alive(pid)
    {
        return Some(pid);
    }
    State::read(&repo.state_path())
        .ok()
        .flatten()
        .and_then(|st| st.daemon_pid)
        .filter(|&pid| pid > 0 && platform::is_process_alive(pid))
}

/// 短暂重试读取常驻 PID（兜住刚拿到 `daemon.lock`、尚未写完 PID 的极短窗口）。
pub(crate) fn read_daemon_pid_with_retry(repo: &Repo) -> Option<u32> {
    for i in 0..10 {
        if let Some(pid) = read_daemon_pid(repo) {
            return Some(pid);
        }
        if i + 1 < 10 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    None
}

/// 脱开拉起后台常驻 `aigit-multi run`（`on-event`、`install`、`start` 共用）。
pub(crate) fn spawn_background_daemon(repo: &Repo, mode: BackgroundMode) -> Result<u32> {
    let exe = platform::invoked_exe()?;
    let arg = mode
        .to_possible_value()
        .expect("background mode has a CLI value");
    let pid = platform::spawn_detached(
        &exe,
        &["run", "--background", arg.get_name()],
        &repo.common_dir,
        &repo.daemon_log_path(),
        &[],
    )?;
    Ok(pid)
}

/// 全包统一的“同步程序已在运行”提示（`daemon` 前台与 `control::start` 共用）。
pub(crate) fn format_already_running(pid: Option<u32>) -> String {
    match pid {
        Some(p) => format!("aigit-multi：同步程序已在运行（PID {p}）"),
        None => "aigit-multi：同步程序已在运行".to_string(),
    }
}

/// 确保后台常驻在跑：若已在跑直接返回 `(false, pid)`；否则脱开拉起并等到 `daemon.lock` 被拿住。
pub(crate) fn ensure_daemon_started(
    repo: &Repo,
    mode: BackgroundMode,
) -> Result<(bool, Option<u32>)> {
    if repo.is_daemon_running()? {
        return Ok((false, read_daemon_pid_with_retry(repo)));
    }
    let spawned_pid = spawn_background_daemon(repo, mode)?;
    let deadline = Instant::now() + START_WAIT_LIMIT;
    loop {
        if repo.is_daemon_running()? {
            let pid = read_daemon_pid_with_retry(repo).or(Some(spawned_pid));
            return Ok((true, pid));
        }
        if !platform::is_process_alive(spawned_pid) {
            // 再复查一次锁：可能刚被并发进程抢先拉起而本次进程正常退出。
            if repo.is_daemon_running()? {
                return Ok((false, read_daemon_pid_with_retry(repo)));
            }
            let tail = read_log_tail(&repo.daemon_log_path());
            let detail = if tail.is_empty() {
                "后台同步程序启动后立即退出".to_string()
            } else {
                format!("后台同步程序启动后立即退出（见 daemon.log）：{tail}")
            };
            return err("daemon_start", detail);
        }
        if Instant::now() >= deadline {
            return err(
                "timeout",
                format!(
                    "等待后台同步程序启动超过 {} 秒（可查看 {}）",
                    START_WAIT_LIMIT.as_secs(),
                    repo.daemon_log_path().display()
                ),
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 等待常驻同步程序释放 `daemon.lock`；在 `limit` 内放开返回 `Ok(true)`，超时返回 `Ok(false)`。
pub(crate) fn wait_daemon_stopped(repo: &Repo, limit: Duration) -> Result<bool> {
    let deadline = Instant::now() + limit;
    loop {
        if !repo.is_daemon_running()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn read_log_tail(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// 一次启动只读一次程序。补写状态时也要用启动时的身份。
pub(crate) static DAEMON_EXE: std::sync::LazyLock<Option<aigit_plugin_kit::platform::ExeWatch>> =
    std::sync::LazyLock::new(aigit_plugin_kit::platform::ExeWatch::for_current_exe);

/// 写入常驻程序版本号与 PID（启动拿锁后写入，或正常退出时尽力清空）。
/// 清空时仅在 `state.json` 仍存在且立即拿到 `round.lock` 时更新，避免阻塞退出或复活已卸载目录。
pub(crate) fn set_daemon_meta(repo: &Repo, version: Option<&str>, pid: Option<u32>) {
    match version {
        Some(ver) => {
            if let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked_within(
                &repo.round_lock_path(),
                Duration::from_secs(2),
            ) {
                ensure_daemon_meta_unlocked(repo, ver, pid, None);
            }
        }
        None => {
            if !repo.state_path().is_file() {
                return;
            }
            if let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked(&repo.round_lock_path())
                && let Ok(Some(mut st)) = State::read(&repo.state_path())
            {
                let v_cleared = st.daemon_version.take().is_some();
                let exe_cleared = st.daemon_exe.take().is_some();
                let p_cleared = st.daemon_pid.take().is_some();
                let c_cleared = st.clear_config_error();
                if exe_cleared || v_cleared || p_cleared || c_cleared {
                    let _ = st.write(&repo.state_path());
                }
            }
        }
    }
}

/// 持有 `round.lock` 时确保 `state.json` 里记着当前常驻程序版本、PID 与运行中配置错误态
/// （不改动 `last_round`，仅在缺失或不同才写盘）。
pub(crate) fn ensure_daemon_meta_unlocked(
    repo: &Repo,
    version: &str,
    pid: Option<u32>,
    config_error: Option<&str>,
) {
    if !repo.state_dir.is_dir() {
        return;
    }
    let mut st = match State::read(&repo.state_path()) {
        Ok(Some(s)) => s,
        Ok(None) => State::default(),
        Err(_) => return,
    };
    let mut dirty = false;
    if st.daemon_version.as_deref() != Some(version) {
        st.daemon_version = Some(version.to_string());
        dirty = true;
    }
    let exe = DAEMON_EXE.as_ref().map(|watch| watch.fingerprint());
    if st.daemon_exe != exe {
        st.daemon_exe = exe;
        dirty = true;
    }
    if st.daemon_pid != pid {
        st.daemon_pid = pid;
        // 上一个进程的连接已经结束，新进程要重新完成订阅握手。
        st.subscriptions.clear();
        st.notification = crate::notify::Mode::Poll;
        dirty = true;
    }
    match config_error {
        Some(msg) => {
            if st.config_error.as_ref().map(|c| c.text.as_str()) != Some(msg) {
                st.set_config_error(msg.to_string(), now());
                dirty = true;
            }
        }
        None => {
            if st.clear_config_error() {
                dirty = true;
            }
        }
    }
    if dirty {
        let _ = st.write(&repo.state_path());
    }
}

/// 尽力拿 `round.lock` 单独更新 `state.json::config_error`（绝不覆盖 `last_round`）。
pub(crate) fn set_config_error(repo: &Repo, msg: Option<&str>, version: &str) {
    if let Ok(Some(_lock)) =
        fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), Duration::from_secs(2))
    {
        ensure_daemon_meta_unlocked(repo, version, Some(std::process::id()), msg);
    }
}

/// 一批变化收了很久、还没轮到下一轮同步时，先把订阅状态写出来。
pub(crate) fn record_subscriptions(
    repo: &Repo,
    mode: crate::notify::Mode,
    subscriptions: std::collections::BTreeMap<String, crate::notify::ConnectionStatus>,
) {
    if let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked(&repo.round_lock_path())
        && let Ok(Some(mut st)) = State::read(&repo.state_path())
    {
        st.notification = mode;
        st.subscriptions = subscriptions;
        let _ = st.write(&repo.state_path());
    }
}

/// 持有 `round.lock` 且配置刚成功读出时清除 `state.json` 里残留的 `config_error`（供 `run --once` 用）。
pub(crate) fn clear_config_error_unlocked(repo: &Repo) {
    if let Ok(Some(mut st)) = State::read(&repo.state_path())
        && st.clear_config_error()
    {
        let _ = st.write(&repo.state_path());
    }
}

/// 尽力拿 `round.lock` 把常驻连不上本机中心的错误（`center`）记入 `state.json`。
pub(crate) fn record_daemon_error(repo: &Repo, cfg: &Config, code: &str, msg: &str, version: &str) {
    if let Ok(Some(_lock)) =
        fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), Duration::from_secs(2))
    {
        let remote = cfg.remote.as_deref().unwrap_or("");
        let mut st = match State::read(&repo.state_path()) {
            Ok(Some(s)) => s,
            Ok(None) => State::default(),
            Err(_) => return,
        };
        st.daemon_version = Some(version.to_string());
        st.daemon_exe = DAEMON_EXE.as_ref().map(|watch| watch.fingerprint());
        st.daemon_pid = Some(std::process::id());
        st.record_error(remote, now(), 0, code, msg.to_string());
        // 尽力写入状态文件，写盘失败不影响常驻主循环继续运行。
        let _ = st.write(&repo.state_path());
    }
}

/// 写一行常驻日志：总是输出到 stderr；若当前进程不是经 `daemon.log` 重定向启动（如从终端直接运行），
/// 同时追加进 `daemon.log`，保证无论哪种方式拉起都能在 `daemon.log` 看到诊断。
/// 各插件共用的日志里也记一条，那里会合并重复。
pub(crate) fn log_daemon(repo: &Repo, level: Level, code: Option<&str>, msg: &str) {
    log::write_in(&repo.common_dir, level, code, msg, None);
    let log_path = repo.daemon_log_path();
    trim_log_if_large(&log_path);
    let line = format!("aigit-multi [{}]: {msg}\n", now());
    let _ = std::io::stderr().write_all(line.as_bytes());
    if repo.state_dir.is_dir()
        && !platform::stderr_is_file(&log_path)
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// `daemon.log` 超过 1 MiB 时原地截掉前半（保持同 inode，让 `O_APPEND` 的 stderr 继续写入）。
pub fn trim_log_if_large(path: &Path) {
    fsutil::trim_log_if_large(path, DAEMON_LOG_MAX, DAEMON_LOG_KEEP);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_never_busy_spins_and_suppresses_idle_exit_on_error_or_deferred() {
        let t0 = Instant::now();

        let normal = DaemonSchedule {
            poll_interval: Duration::from_secs(5),
            idle_exit: Duration::from_secs(10),
            last_round_at: t0,
            last_round_ok: true,
            consecutive_errors: 0,
            push_deferred: false,
            last_local_activity: t0,
        };
        assert_eq!(
            compute_next_action(&normal),
            NextAction::RunAt(t0 + Duration::from_secs(5))
        );

        let idle_ready = DaemonSchedule {
            last_round_at: t0 + Duration::from_secs(8),
            ..normal.clone()
        };
        assert_eq!(
            compute_next_action(&idle_ready),
            NextAction::ExitAt(t0 + Duration::from_secs(10))
        );

        let deferred = DaemonSchedule {
            push_deferred: true,
            last_round_at: t0 + Duration::from_secs(20),
            ..normal.clone()
        };
        assert_eq!(
            compute_next_action(&deferred),
            NextAction::RunAt(t0 + Duration::from_secs(25))
        );

        let err1 = DaemonSchedule {
            last_round_ok: false,
            consecutive_errors: 1,
            last_round_at: t0 + Duration::from_secs(20),
            ..normal.clone()
        };
        assert_eq!(
            compute_next_action(&err1),
            NextAction::RunAt(t0 + Duration::from_secs(25))
        );
        let err10 = DaemonSchedule {
            consecutive_errors: 10,
            ..err1
        };
        assert_eq!(
            compute_next_action(&err10),
            NextAction::RunAt(t0 + Duration::from_secs(80))
        );

        let zero_poll = DaemonSchedule {
            poll_interval: Duration::ZERO,
            idle_exit: Duration::ZERO,
            ..normal
        };
        assert_eq!(
            compute_next_action(&zero_poll),
            NextAction::RunAt(t0 + MIN_WAKE_STEP)
        );
    }

    #[test]
    fn trim_log_truncates_first_half_over_1_mib() {
        let path =
            std::env::temp_dir().join(format!("aigit-multi-log-trim-{}.log", std::process::id()));
        let _ = fs::remove_file(&path);
        let line = "aigit-multi: test log entry line 0123456789abcdef\n";
        let repeats = (DAEMON_LOG_MAX as usize / line.len()) + 100;
        let mut content = String::with_capacity(repeats * line.len());
        for i in 0..repeats {
            content.push_str(&format!("{i:06} {line}"));
        }
        fs::write(&path, &content).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > DAEMON_LOG_MAX);

        trim_log_if_large(&path);
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.len() as u64 <= DAEMON_LOG_KEEP as u64);
        assert!(after.len() > DAEMON_LOG_KEEP / 2);
        assert!(after.ends_with(&format!("{:06} {line}", repeats - 1)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_daemon_pid_filters_dead_pids_in_lock_and_state_fallback() {
        let dir =
            std::env::temp_dir().join(format!("aigit-multi-pid-check-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let out = aigit_plugin_kit::git::output(
            aigit_plugin_kit::git::command(&dir).args(["init", "-q"]),
            None,
        )
        .unwrap();
        assert_eq!(out.code, 0);
        let repo = Repo::discover(&dir).unwrap();
        fs::create_dir_all(&repo.state_dir).unwrap();

        // 取一个已经退出的子进程 PID，确保它肯定不再活着。
        let mut short_child = platform::shell_command("exit 0", &[]).spawn().unwrap();
        let dead_pid = short_child.id();
        let _ = short_child.wait();

        // 1. state.json 回退里是死 PID、daemon.lock 缺失 -> 返回 None。
        let mut st = State {
            daemon_pid: Some(dead_pid),
            ..State::default()
        };
        st.write(&repo.state_path()).unwrap();
        assert_eq!(read_daemon_pid(&repo), None);

        // 2. daemon.lock 写着死 PID，但 state.json 回退里是当前活进程 PID -> 跳过死 PID 返回活 PID。
        fs::write(repo.daemon_lock_path(), format!("{dead_pid}\n")).unwrap();
        let live_pid = std::process::id();
        st.daemon_pid = Some(live_pid);
        st.write(&repo.state_path()).unwrap();
        assert_eq!(read_daemon_pid(&repo), Some(live_pid));

        let _ = fs::remove_dir_all(&dir);
    }
}
