//! 跑着的同步程序：
//! - `daemon.lock` 保证一个仓库同时只有一个常驻程序；
//! - `round.lock` 串行化每一轮、`forget`、`uninstall` 和 `install` 写操作（最多等 30 秒）；
//! - `run --once` 拿 `round.lock` 自己做一轮，不因常驻在跑而跳过；
//! - 只有一处算“下次什么时候醒”，最短不低于 `pollInterval`，任何情况不空转；
//! - 配置写坏时保留旧配置、记一次日志和 `config` 警报，配置文件再变才重读；
//! - `daemon.log` 超过 1 MiB 截掉前半。

use crate::config::Config;
use crate::round::{self, RoundOpts, RoundOutcome};
use crate::state::State;
use crate::{CenterConn, Error, Repo, Result, acquire_round_lock, now};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git::ConfigWatch;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// `daemon.log` 截断上限（1 MiB），超过后保留后半（512 KiB）。
pub const DAEMON_LOG_MAX: u64 = 1 << 20;
const DAEMON_LOG_KEEP: usize = 512 * 1024;
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const MIN_WAKE_STEP: Duration = Duration::from_millis(100);

/// 执行 `aigit multi run --once`：拿 `round.lock` 自己走一轮并退出，不因为常驻在跑就跳过。
pub fn run_once(repo: &Repo) -> Result<RoundOutcome> {
    let cfg = Config::load(repo)?;
    let _ = cfg.require_remote()?;
    let _round_lock = acquire_round_lock(repo)?;
    let mut center = CenterConn::new(&repo.common_dir);
    round::run_one(
        repo,
        &cfg,
        &mut center,
        RoundOpts {
            respect_push_interval: false,
            force_full: false,
            allow_rejoin: false,
            allow_moved: false,
        },
    )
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

struct DaemonCtx {
    cfg_watch: ConfigWatch<std::result::Result<(Config, bool), Error>>,
    cfg: Config,
    config_error: Option<String>,
    center: CenterConn,
    cursor: i64,
    stream_backoff: Duration,
    next_center_check: Instant,
    last_round_at: Instant,
    last_round_ok: bool,
    consecutive_errors: u32,
    push_deferred: bool,
    last_local_activity: Instant,
}

/// 执行常驻 `aigit multi run`：未安装不建锁直接退；`on-event` 拉起遇 `daemon.lock` 忙等 1 秒再看一次。
pub fn run_daemon(repo: &Repo) -> Result<()> {
    let from_event = std::env::var_os("AIGIT_MULTI_FROM_EVENT").is_some();

    // 先检查是否已安装，避免未安装仓库空建 multi/ 和 daemon.lock。
    let (initial_cfg, installed) = Config::load_with_installed(repo)?;
    if !installed || initial_cfg.remote.is_none() {
        return Ok(());
    }

    let Some(mut daemon_lock) = acquire_daemon_lock(repo, from_event)? else {
        return Ok(());
    };
    write_daemon_pid(&daemon_lock);

    // 拿锁后用 ConfigWatch 重新读取，防止拿锁期间配置已被卸载/删掉却把旧配置缓成新戳。
    let mut cfg_watch = ConfigWatch::new(&repo.common_dir);
    let Ok(reloaded) = cfg_watch
        .get_or_load(|| Ok::<_, std::convert::Infallible>(Config::load_with_installed(repo)));
    let cfg = match reloaded.clone() {
        Ok((new_cfg, installed)) if installed && new_cfg.remote.is_some() => new_cfg,
        Ok(_) => return Ok(()),
        Err(_) => initial_cfg,
    };
    let mut center = CenterConn::new(&repo.common_dir);
    let cursor = match center.main_info(true) {
        Ok(m) => m.last_event,
        // 启动时中心暂不可用由后续循环退避重试，此处取 0 作为初始游标。
        Err(_) => 0,
    };

    let now_inst = Instant::now();
    let mut ctx = DaemonCtx {
        cfg_watch,
        cfg,
        config_error: None,
        center,
        cursor,
        stream_backoff: Duration::ZERO,
        next_center_check: now_inst,
        last_round_at: now_inst,
        last_round_ok: true,
        consecutive_errors: 0,
        push_deferred: false,
        last_local_activity: now_inst,
    };

    run_daemon_round(repo, &mut ctx);

    loop {
        match wait_for_next(repo, &mut ctx) {
            WaitEvent::ConfigStop => return Ok(()),
            WaitEvent::Run { woke_by_local } => {
                if woke_by_local {
                    ctx.last_local_activity = Instant::now();
                }
                run_daemon_round(repo, &mut ctx);
            }
            WaitEvent::IdleExit => {
                // 放 daemon.lock 后复查一次中心事件，堵住退锁与 on-event 间的极短窗口（F-16）。
                drop(daemon_lock);
                if has_unseen_event(&mut ctx)
                    && let Ok(Some(reacquired)) =
                        fsutil::try_lock_exclusive_checked(&repo.daemon_lock_path())
                {
                    daemon_lock = reacquired;
                    write_daemon_pid(&daemon_lock);
                    ctx.last_local_activity = Instant::now();
                    run_daemon_round(repo, &mut ctx);
                    continue;
                }
                return Ok(());
            }
        }
    }
}

fn write_daemon_pid(lock: &FileLock) {
    let mut file = lock.file();
    if file.set_len(0).is_ok() && file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();
    }
}

fn acquire_daemon_lock(repo: &Repo, from_event: bool) -> Result<Option<FileLock>> {
    let path = repo.daemon_lock_path();
    if let Some(lock) = fsutil::try_lock_exclusive_checked(&path)? {
        return Ok(Some(lock));
    }
    if from_event {
        std::thread::sleep(Duration::from_secs(1));
        return Ok(fsutil::try_lock_exclusive_checked(&path)?);
    }
    Ok(None)
}

enum WaitEvent {
    ConfigStop,
    IdleExit,
    Run { woke_by_local: bool },
}

fn wait_for_next(repo: &Repo, ctx: &mut DaemonCtx) -> WaitEvent {
    let schedule = DaemonSchedule {
        poll_interval: Duration::from_secs(ctx.cfg.poll_interval),
        idle_exit: Duration::from_secs(ctx.cfg.idle_exit),
        last_round_at: ctx.last_round_at,
        last_round_ok: ctx.last_round_ok,
        consecutive_errors: ctx.consecutive_errors,
        push_deferred: ctx.push_deferred,
        last_local_activity: ctx.last_local_activity,
    };
    let next = compute_next_action(&schedule);

    loop {
        match check_config_reload(repo, ctx) {
            ConfigCheck::Stop => return WaitEvent::ConfigStop,
            ConfigCheck::Reloaded => {
                return WaitEvent::Run {
                    woke_by_local: false,
                };
            }
            ConfigCheck::Unchanged => {}
        }

        if poll_center_for_events(repo, ctx) {
            return WaitEvent::Run {
                woke_by_local: true,
            };
        }

        let now_inst = Instant::now();
        let due = match next {
            NextAction::RunAt(d) => {
                if now_inst >= d {
                    return WaitEvent::Run {
                        woke_by_local: false,
                    };
                }
                d
            }
            NextAction::ExitAt(d) => {
                if now_inst >= d {
                    return WaitEvent::IdleExit;
                }
                d
            }
        };

        let sleep_for = due
            .saturating_duration_since(now_inst)
            .min(MIN_WAKE_STEP)
            .max(Duration::from_millis(10));
        std::thread::sleep(sleep_for);
    }
}

enum ConfigCheck {
    Unchanged,
    Reloaded,
    Stop,
}

fn check_config_reload(repo: &Repo, ctx: &mut DaemonCtx) -> ConfigCheck {
    if !repo.common_dir.is_dir() {
        return ConfigCheck::Stop;
    }
    let Ok((res, changed)) = ctx.cfg_watch.get_or_load_changed(|| {
        Ok::<_, std::convert::Infallible>(Config::load_with_installed(repo))
    });
    if !changed {
        return ConfigCheck::Unchanged;
    }
    match res.clone() {
        Ok((new_cfg, installed)) => {
            ctx.config_error = None;
            ctx.cfg = new_cfg;
            if !installed || ctx.cfg.remote.is_none() {
                ConfigCheck::Stop
            } else {
                ConfigCheck::Reloaded
            }
        }
        Err(e) => {
            // 配置读不出来：留用上一份好配置，只记一次日志与 config 警报，直到配置文件再变。
            log_daemon(repo, &format!("配置读取失败（留用旧配置）：{}", e.message));
            ctx.config_error = Some(e.message.clone());
            record_config_alarm(repo, &ctx.cfg, &e.message);
            ConfigCheck::Unchanged
        }
    }
}

fn poll_center_for_events(repo: &Repo, ctx: &mut DaemonCtx) -> bool {
    let now_inst = Instant::now();
    if now_inst < ctx.next_center_check {
        return false;
    }
    match ctx.center.main_info(true) {
        Ok(info) => {
            ctx.stream_backoff = Duration::ZERO;
            if info.last_event > ctx.cursor {
                ctx.cursor = info.last_event;
                true
            } else {
                false
            }
        }
        Err(e) => {
            // 中心流断了退避着重开（200ms -> 400ms -> ... -> 30s），不每 100ms 狂刷。
            let next_wait = if ctx.stream_backoff.is_zero() {
                log_daemon(repo, &format!("中心连接中断，退避重试：{}", e.message));
                Duration::from_millis(200)
            } else {
                (ctx.stream_backoff * 2).min(Duration::from_secs(30))
            };
            ctx.stream_backoff = next_wait;
            ctx.next_center_check = now_inst + next_wait;
            false
        }
    }
}

fn has_unseen_event(ctx: &mut DaemonCtx) -> bool {
    ctx.center
        .main_info(true)
        .is_ok_and(|info| info.last_event > ctx.cursor)
}

fn run_daemon_round(repo: &Repo, ctx: &mut DaemonCtx) {
    let _round_lock = match acquire_round_lock(repo) {
        Ok(l) => l,
        Err(e) => {
            log_daemon(repo, &format!("{} ({})", e.message, e.code));
            ctx.last_round_at = Instant::now();
            ctx.last_round_ok = false;
            ctx.consecutive_errors = ctx.consecutive_errors.saturating_add(1);
            return;
        }
    };

    let res = round::run_one(
        repo,
        &ctx.cfg,
        &mut ctx.center,
        RoundOpts {
            respect_push_interval: true,
            force_full: false,
            allow_rejoin: false,
            allow_moved: false,
        },
    );
    ctx.last_round_at = Instant::now();

    match res {
        Ok(outcome) => {
            ctx.cursor = ctx.cursor.max(outcome.start_event);
            ctx.last_round_ok = true;
            ctx.consecutive_errors = 0;
            ctx.push_deferred = outcome.push_deferred;
            // 若运行中配置仍处于损坏态，保持 state.json 中的 config 警报不被成功轮覆盖。
            if let Some(msg) = &ctx.config_error {
                record_config_alarm_unlocked(repo, &ctx.cfg, msg);
            }
        }
        Err(e) => {
            log_daemon(repo, &format!("{} ({})", e.message, e.code));
            ctx.last_round_ok = false;
            ctx.consecutive_errors = ctx.consecutive_errors.saturating_add(1);
            // 出错时不清除内存中的 push_deferred，避免过 idleExit 提前退出（F-15）。
            if let Ok(Some(st)) = State::read(&repo.state_path()) {
                ctx.push_deferred |= st.push_deferred;
            }
        }
    }
}

fn record_config_alarm(repo: &Repo, cfg: &Config, msg: &str) {
    if let Ok(_lock) =
        fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), Duration::from_secs(2))
    {
        record_config_alarm_unlocked(repo, cfg, msg);
    }
}

fn record_config_alarm_unlocked(repo: &Repo, cfg: &Config, msg: &str) {
    let remote = cfg.remote.as_deref().unwrap_or("");
    let mut st = match State::read(&repo.state_path()) {
        Ok(Some(s)) => s,
        _ => State::default(),
    };
    st.record_error(remote, now(), 0, "config", msg.to_string());
    // 尽力写入 config 警报，写盘失败不影响常驻主循环继续运行。
    let _ = st.write(&repo.state_path());
}

fn log_daemon(repo: &Repo, msg: &str) {
    trim_log_if_large(&repo.daemon_log_path());
    eprintln!("aigit-multi [{}]: {msg}", now());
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

        // 1. 正常健康：按 pollInterval 唤醒，或到 idleExit 退出。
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

        // 2. 有欠推时即使过了 idleExit 也不退出，且最短不低于 pollInterval（F-14 / F-15）。
        let deferred = DaemonSchedule {
            push_deferred: true,
            last_round_at: t0 + Duration::from_secs(20),
            ..normal.clone()
        };
        assert_eq!(
            compute_next_action(&deferred),
            NextAction::RunAt(t0 + Duration::from_secs(25))
        );

        // 3. 出错时不退出且按指数退避，上限 60 秒（F-15）。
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

        // 4. pollInterval=0 也不空转，至少等 100ms。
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
