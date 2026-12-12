//! 常驻同步程序的辅助设施：唤醒调度、`daemon.log` 写入与截断、PID 记录、
//! 运行版本写入，以及配置/本机中心连接错误的持久化。

use crate::config::Config;
use crate::state::State;
use crate::{Repo, now};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::platform;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// `daemon.log` 截断上限（1 MiB），超过后保留后半（512 KiB）。
pub const DAEMON_LOG_MAX: u64 = 1 << 20;
const DAEMON_LOG_KEEP: usize = 512 * 1024;
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(60);
pub(crate) const MIN_WAKE_STEP: Duration = Duration::from_millis(100);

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

/// 写入常驻程序版本号（启动拿锁后写入，或正常退出时尽力清空）。
/// 清空时仅在 `state.json` 仍存在且立即拿到 `round.lock` 时更新，避免阻塞退出或复活已卸载目录。
pub(crate) fn set_daemon_version(repo: &Repo, version: Option<&str>) {
    match version {
        Some(ver) => {
            if let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked_within(
                &repo.round_lock_path(),
                Duration::from_secs(2),
            ) {
                ensure_daemon_version_unlocked(repo, ver);
            }
        }
        None => {
            if !repo.state_path().is_file() {
                return;
            }
            if let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked(&repo.round_lock_path())
                && let Ok(Some(mut st)) = State::read(&repo.state_path())
                && st.daemon_version.take().is_some()
            {
                let _ = st.write(&repo.state_path());
            }
        }
    }
}

/// 持有 `round.lock` 时确保 `state.json` 里记着当前常驻程序版本（仅在缺失或不同才写盘）。
pub(crate) fn ensure_daemon_version_unlocked(repo: &Repo, version: &str) {
    if !repo.state_dir.is_dir() {
        return;
    }
    let mut st = match State::read(&repo.state_path()) {
        Ok(Some(s)) => s,
        _ => State::default(),
    };
    if st.daemon_version.as_deref() != Some(version) {
        st.daemon_version = Some(version.to_string());
        let _ = st.write(&repo.state_path());
    }
}

pub(crate) fn record_config_alarm(repo: &Repo, cfg: &Config, msg: &str, version: &str) {
    if let Ok(Some(_lock)) =
        fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), Duration::from_secs(2))
    {
        record_error_unlocked(repo, cfg, "config", msg, version);
    }
}

pub(crate) fn record_center_error(repo: &Repo, cfg: &Config, msg: &str, version: &str) {
    if let Ok(Some(_lock)) =
        fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), Duration::from_secs(2))
    {
        record_error_unlocked(repo, cfg, "center", msg, version);
    }
}

pub(crate) fn record_error_unlocked(
    repo: &Repo,
    cfg: &Config,
    code: &str,
    msg: &str,
    version: &str,
) {
    let remote = cfg.remote.as_deref().unwrap_or("");
    let mut st = match State::read(&repo.state_path()) {
        Ok(Some(s)) => s,
        _ => State::default(),
    };
    st.daemon_version = Some(version.to_string());
    st.record_error(remote, now(), 0, code, msg.to_string());
    // 尽力写入状态文件，写盘失败不影响常驻主循环继续运行。
    let _ = st.write(&repo.state_path());
}

/// 写一行常驻日志：总是输出到 stderr；若当前进程不是经 `daemon.log` 重定向启动（如从终端直接运行），
/// 同时追加进 `daemon.log`，保证无论哪种方式拉起都能在 `daemon.log` 看到诊断。
pub(crate) fn log_daemon(repo: &Repo, msg: &str) {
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
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= DAEMON_LOG_MAX {
        return;
    }
    let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else {
        return;
    };
    let keep = (meta.len() as usize).min(DAEMON_LOG_KEEP);
    let start = meta.len().saturating_sub(keep as u64);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut buf = Vec::with_capacity(keep);
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    let trim_idx = buf
        .iter()
        .position(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    let tail = &buf[trim_idx..];
    if file.set_len(0).is_ok() && file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = file.write_all(tail);
    }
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
}
