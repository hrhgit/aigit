//! 跑着的同步程序：
//! - `daemon.lock` 保证一个仓库同时只有一个常驻程序；
//! - `round.lock` 串行化每一轮、`forget`、`uninstall` 和 `install` 写操作（最多等 30 秒）；
//! - `run --once` 拿 `round.lock` 自己做一轮，不因常驻在跑而跳过；
//! - 只有一处算“下次何时醒”，等待外部检查时按正常轮询间隔再查；
//! - 每轮醒来比较启动时的程序文件，发现已升级替换就释放锁并交接给新版本；
//! - 轮询本机事件用 `AIGIT_NO_RUNNER=1` 只读流，每轮用独立 `CenterConn` 跑完即关，不留 `[aigit] <defunct>` 僵尸；
//! - 起中心流失败时同一原因只记一次日志、写入 `last_round`（错码 `center`）；
//! - 配置写坏时保留旧配置、记一次日志和 `config` 警报，配置文件再变才重读。

mod pack_maintenance;

pub use crate::daemon_support::{BackgroundMode, DAEMON_LOG_MAX, trim_log_if_large};

use crate::config::{Config, NOT_INSTALLED_REMOTE_MSG};
use crate::daemon_support::{
    DaemonSchedule, MIN_WAKE_STEP, NextAction, clear_config_error_unlocked, compute_next_action,
    ensure_daemon_meta_unlocked, format_already_running, log_daemon, read_daemon_pid_with_retry,
    record_daemon_error, record_subscriptions, set_config_error, set_daemon_meta, write_daemon_pid,
};
use crate::round::{self, RoundOpts, RoundOutcome};
use crate::state::State;
use crate::{CenterConn, Error, Repo, Result, acquire_round_lock, err};
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git::ConfigWatch;
use aigit_plugin_kit::log::Level;
use aigit_plugin_kit::platform::ExeWatch;
use aigit_plugin_kit::run_lock::RunLockWatch;
use std::time::{Duration, Instant};

const EXE_CHANGED_LOG: &str = "程序文件已更新，放锁后交接给新版本";

/// 执行 `aigit multi run --once`：拿 `round.lock` 自己走一轮并退出，不因为常驻在跑就跳过。
pub fn run_once(repo: &Repo) -> Result<RoundOutcome> {
    let cfg = Config::load(repo)?;
    let _ = cfg.require_remote()?;
    let _round_lock = acquire_round_lock(repo)?;
    clear_config_error_unlocked(repo);
    let mut center = CenterConn::new(&repo.common_dir);
    round::run_one(
        repo,
        &cfg,
        &mut center,
        RoundOpts {
            notification: None,
            respect_push_interval: false,
            force_full: false,
            allow_rejoin: false,
            allow_moved: false,
            reuse_fetched_peers: false,
        },
    )
}

struct DaemonCtx {
    run_lock: Option<RunLockWatch>,
    cfg_watch: ConfigWatch<std::result::Result<(Config, bool), Error>>,
    cfg: Config,
    config_error: Option<String>,
    poll_center: CenterConn,
    notifications: crate::notify::Notifications,
    exe_watch: Option<ExeWatch>,
    version: String,
    last_center_error: Option<String>,
    cursor: i64,
    stream_backoff: Duration,
    next_center_check: Instant,
    last_round_at: Instant,
    last_round_ok: bool,
    consecutive_errors: u32,
    push_deferred: bool,
    awaiting_check: bool,
    last_local_activity: Instant,
    skip_initial_round: bool,
    pack_maintenance: pack_maintenance::PackMaintenance,
}

impl DaemonCtx {
    fn note_center_error(&mut self, repo: &Repo, msg: &str, record_state: bool) {
        if self.last_center_error.as_deref() != Some(msg) {
            log_daemon(
                repo,
                Level::Warn,
                Some("center"),
                &format!("连不上本机中心：{msg}"),
            );
            self.last_center_error = Some(msg.to_string());
            if record_state {
                record_daemon_error(repo, &self.cfg, "center", msg, &self.version);
            }
        }
    }
}

fn can_keep_running(installed: bool, cfg: &Config) -> bool {
    installed && cfg.remote.is_some() && !cfg.paused
}

/// 执行常驻 `aigit multi run`：未安装或已停用不建锁直接退；已有常驻在跑时前台说明 PID 并退出 0；
/// 前台跑时在标准错误先印一行启动信息；`daemon.lock` 忙时最多等 1 秒。
pub fn run_daemon(repo: &Repo, background: Option<BackgroundMode>) -> Result<()> {
    let is_foreground = background.is_none();
    let after_install = background == Some(BackgroundMode::Install);

    // 先检查是否已安装及是否停用，避免未安装/停用仓库空建 multi/ 和 daemon.lock。
    let (initial_cfg, installed) = Config::load_with_installed(repo)?;
    if !installed || initial_cfg.remote.is_none() {
        if is_foreground {
            return err("not_installed", NOT_INSTALLED_REMOTE_MSG);
        }
        return Ok(());
    }
    if initial_cfg.paused {
        if is_foreground {
            return err("paused", "多机同步已停用；要恢复请运行 aigit multi start");
        }
        return Ok(());
    }

    let Some(daemon_lock) = acquire_daemon_lock(repo)? else {
        if is_foreground {
            eprintln!(
                "{}",
                format_already_running(read_daemon_pid_with_retry(repo))
            );
        }
        return Ok(());
    };
    write_daemon_pid(&daemon_lock);

    let Some(mut ctx) = init_daemon_ctx(repo, initial_cfg, after_install) else {
        return Ok(());
    };

    if is_foreground {
        let remote = ctx.cfg.remote.as_deref().unwrap_or("");
        eprintln!(
            "aigit-multi：同步程序已启动（远端 {remote}，轮询间隔 {} 秒，按 Ctrl-C 退出）",
            ctx.cfg.poll_interval
        );
    }

    let upgrade = run_daemon_loop(repo, daemon_lock, &mut ctx)?;
    if upgrade {
        log_daemon(repo, Level::Info, Some("exe_changed"), EXE_CHANGED_LOG);
        let watch = ctx.exe_watch.take().expect("upgrade detected by watcher");
        drop(ctx);
        return aigit_plugin_kit::daemon::handoff(&watch);
    }
    Ok(())
}

/// 返回 true 时由调用方释放上下文后交接，普通退出仍遵守暂停和闲退。
fn run_daemon_loop(repo: &Repo, mut daemon_lock: FileLock, ctx: &mut DaemonCtx) -> Result<bool> {
    if !ctx.skip_initial_round && ctx.notifications.mode() != crate::notify::Mode::Connecting {
        if !run_daemon_round(repo, ctx) {
            set_daemon_meta(repo, None, None);
            return Ok(false);
        }
        if exe_changed(&ctx.exe_watch) {
            return upgrade(repo);
        }
    }

    loop {
        match wait_for_next(repo, ctx) {
            WaitEvent::ConfigStop => {
                set_daemon_meta(repo, None, None);
                return Ok(false);
            }
            WaitEvent::Run { woke_by_local } => {
                if exe_changed(&ctx.exe_watch) {
                    return upgrade(repo);
                }
                if woke_by_local {
                    ctx.last_local_activity = Instant::now();
                }
                if !run_daemon_round(repo, ctx) {
                    set_daemon_meta(repo, None, None);
                    return Ok(false);
                }
                if exe_changed(&ctx.exe_watch) {
                    return upgrade(repo);
                }
            }
            WaitEvent::IdleExit => {
                if exe_changed(&ctx.exe_watch) {
                    return upgrade(repo);
                }
                // 放 daemon.lock 后复查一次中心事件，堵住退锁与 on-event 间的极短窗口（F-16）。
                drop(daemon_lock);
                if has_unseen_event(ctx)
                    && let Ok(Some(reacquired)) =
                        fsutil::try_lock_exclusive_checked(&repo.daemon_lock_path())
                {
                    daemon_lock = reacquired;
                    write_daemon_pid(&daemon_lock);
                    if exe_changed(&ctx.exe_watch) {
                        return upgrade(repo);
                    }
                    ctx.last_local_activity = Instant::now();
                    if !run_daemon_round(repo, ctx) {
                        set_daemon_meta(repo, None, None);
                        return Ok(false);
                    }
                    continue;
                }
                set_daemon_meta(repo, None, None);
                return Ok(false);
            }
        }
    }
}

fn upgrade(repo: &Repo) -> Result<bool> {
    set_daemon_meta(repo, None, None);
    Ok(true)
}

fn init_daemon_ctx(repo: &Repo, initial_cfg: Config, after_install: bool) -> Option<DaemonCtx> {
    // 拿锁后用 ConfigWatch 重新读取，防止拿锁期间配置已被卸载/停用却把旧配置缓成新戳。
    let mut cfg_watch = ConfigWatch::new(&repo.common_dir);
    let Ok(reloaded) = cfg_watch
        .get_or_load(|| Ok::<_, std::convert::Infallible>(Config::load_with_installed(repo)));
    let cfg = match reloaded.clone() {
        Ok((new_cfg, installed)) if can_keep_running(installed, &new_cfg) => new_cfg,
        Ok(_) => return None,
        Err(_) => {
            cfg_watch.invalidate();
            initial_cfg
        }
    };
    let version = crate::current_version();
    let exe_watch = crate::daemon_support::DAEMON_EXE.clone();
    set_daemon_meta(repo, Some(&version), Some(std::process::id()));

    let (skip_initial_round, installed_cursor) =
        check_after_install_skip(repo, &cfg, after_install);

    let now_inst = Instant::now();
    let mut poll_center = CenterConn::new_no_runner(&repo.common_dir);
    let (cursor, last_center_error, stream_backoff, next_center_check) =
        match poll_center.main_info(true) {
            Ok(m) => {
                // 刚装完跳过首轮时保留安装第一轮开头时的事件游标，避免安装后瞬间的并发事件被漏掉。
                let cur = installed_cursor.map_or(m.last_event, |c| c.min(m.last_event));
                (cur, None, Duration::ZERO, now_inst)
            }
            Err(e) => {
                log_daemon(
                    repo,
                    Level::Warn,
                    Some(&e.code),
                    &format!("连不上本机中心：{}", e.message),
                );
                record_daemon_error(repo, &cfg, "center", &e.message, &version);
                let wait = Duration::from_millis(200);
                (0, Some(e.message), wait, now_inst + wait)
            }
        };

    Some(DaemonCtx {
        pack_maintenance: Default::default(),
        run_lock: RunLockWatch::from_env(),
        notifications: crate::notify::Notifications::open(repo, &cfg, &mut poll_center),
        cfg_watch,
        cfg,
        config_error: None,
        poll_center,
        exe_watch,
        version,
        last_center_error,
        cursor,
        stream_backoff,
        next_center_check,
        last_round_at: now_inst,
        last_round_ok: true,
        consecutive_errors: 0,
        push_deferred: false,
        awaiting_check: false,
        last_local_activity: now_inst,
        skip_initial_round,
    })
}

/// 刚由 `install` 完成第一轮同步后拉起常驻时，若上一轮已完整成功且无欠推，跳过启动瞬间的冗余首轮。
fn check_after_install_skip(repo: &Repo, cfg: &Config, after_install: bool) -> (bool, Option<i64>) {
    if !after_install {
        return (false, None);
    }
    let Some(remote) = cfg.remote.as_deref() else {
        return (false, None);
    };
    let Ok(Some(st)) = State::read(&repo.state_path()) else {
        return (false, None);
    };
    let Some(fp) = st.fingerprint.as_ref().filter(|fp| fp.remote == remote) else {
        return (false, None);
    };
    if st.last_round_complete(remote) {
        (true, Some(fp.last_event))
    } else {
        (false, None)
    }
}

fn exe_changed(watch: &Option<ExeWatch>) -> bool {
    watch.as_ref().is_some_and(ExeWatch::has_changed)
}

/// 锁忙时最多等 1 秒：可能只是别人在查“在不在跑”，或上一个常驻程序正在退出。
fn acquire_daemon_lock(repo: &Repo) -> Result<Option<FileLock>> {
    Ok(fsutil::try_lock_exclusive_checked_within(
        &repo.daemon_lock_path(),
        Duration::from_secs(1),
    )?)
}

enum WaitEvent {
    ConfigStop,
    IdleExit,
    Run { woke_by_local: bool },
}

fn wait_for_next(repo: &Repo, ctx: &mut DaemonCtx) -> WaitEvent {
    let schedule = DaemonSchedule {
        poll_interval: ctx.notifications.interval(
            &ctx.cfg,
            !ctx.last_round_ok || ctx.awaiting_check,
            ctx.push_deferred,
        ),
        idle_exit: Duration::from_secs(ctx.cfg.idle_exit),
        last_round_at: ctx.last_round_at,
        last_round_ok: ctx.last_round_ok,
        // 主远端掉线时，每轮仍要从在线的直连来源接收。
        consecutive_errors: if ctx.cfg.versions && !ctx.cfg.also.is_empty() {
            1
        } else {
            ctx.consecutive_errors
        },
        push_deferred: ctx.push_deferred,
        last_local_activity: ctx.last_local_activity,
    };
    let mut next = compute_next_action(&schedule);

    loop {
        match check_config_reload(repo, ctx, false, |error, version| {
            set_config_error(repo, error, version);
        }) {
            ConfigCheck::Stop => return WaitEvent::ConfigStop,
            ConfigCheck::Reloaded
                if ctx.notifications.mode() == crate::notify::Mode::Connecting =>
            {
                next =
                    NextAction::RunAt(Instant::now() + Duration::from_secs(ctx.cfg.poll_interval));
            }
            ConfigCheck::Reloaded => {
                return WaitEvent::Run {
                    woke_by_local: false,
                };
            }
            ConfigCheck::Unchanged => {}
        }

        if let Some((mode, subscriptions)) = ctx.notifications.slow() {
            record_subscriptions(repo, mode, subscriptions);
        }
        if ctx.notifications.changed(repo) {
            return WaitEvent::Run {
                woke_by_local: false,
            };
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
                    // 重连首批就会补齐变化；连接失败也会唤醒，届时再普通拉取。
                    if ctx.notifications.on_poll(repo, &ctx.cfg) {
                        next = NextAction::RunAt(now_inst + schedule.poll_interval);
                        continue;
                    }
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

        ctx.pack_maintenance.idle(repo);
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

fn check_config_reload(
    repo: &Repo,
    ctx: &mut DaemonCtx,
    refresh: bool,
    save_error: impl FnOnce(Option<&str>, &str),
) -> ConfigCheck {
    if ctx.run_lock.as_mut().is_some_and(RunLockWatch::ended) || !repo.common_dir.is_dir() {
        return ConfigCheck::Stop;
    }
    let Ok((res, changed)) = ctx.cfg_watch.get_or_load_changed(|| {
        Ok::<_, std::convert::Infallible>(Config::load_with_installed(repo))
    });
    let res = if changed {
        res.clone()
    } else if refresh {
        Config::load_with_installed(repo)
    } else {
        return ConfigCheck::Unchanged;
    };
    match res {
        Ok((new_cfg, installed)) => {
            if ctx.config_error.take().is_some() {
                save_error(None, &ctx.version);
            }
            let connection_changed = changed || new_cfg != ctx.cfg;
            ctx.cfg = new_cfg;
            if !can_keep_running(installed, &ctx.cfg) {
                ConfigCheck::Stop
            } else if !connection_changed {
                ConfigCheck::Unchanged
            } else {
                ctx.notifications.close();
                ctx.notifications =
                    crate::notify::Notifications::open(repo, &ctx.cfg, &mut ctx.poll_center);
                ConfigCheck::Reloaded
            }
        }
        Err(e) => {
            // 配置戳变化时更新独立的错误状态，连续无效期间只记一次日志。
            if ctx.config_error.is_none() {
                log_daemon(
                    repo,
                    Level::Warn,
                    Some(&e.code),
                    &format!("配置读取失败（留用旧配置）：{}", e.message),
                );
            }
            save_error(Some(&e.message), &ctx.version);
            ctx.config_error = Some(e.message);
            ConfigCheck::Unchanged
        }
    }
}

fn poll_center_for_events(repo: &Repo, ctx: &mut DaemonCtx) -> bool {
    let now_inst = Instant::now();
    if now_inst < ctx.next_center_check {
        return false;
    }
    match ctx.poll_center.main_info(true) {
        Ok(info) => {
            let recovered = ctx.last_center_error.take().is_some();
            ctx.stream_backoff = Duration::ZERO;
            if info.last_event > ctx.cursor {
                ctx.cursor = info.last_event;
                true
            } else {
                recovered
            }
        }
        Err(e) => {
            ctx.note_center_error(repo, &e.message, true);
            // 中心流断了退避着重开（200ms -> 400ms -> ... -> 30s），不每 100ms 狂刷。
            let next_wait = if ctx.stream_backoff.is_zero() {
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
    ctx.poll_center
        .main_info(true)
        .is_ok_and(|info| info.last_event > ctx.cursor)
}

fn run_daemon_round(repo: &Repo, ctx: &mut DaemonCtx) -> bool {
    let _round_lock = match acquire_round_lock(repo) {
        Ok(l) => l,
        Err(e) => {
            log_daemon(
                repo,
                Level::Warn,
                Some(&e.code),
                &format!("{} ({})", e.message, e.code),
            );
            ctx.last_round_at = Instant::now();
            ctx.last_round_ok = false;
            ctx.consecutive_errors = ctx.consecutive_errors.saturating_add(1);
            return true;
        }
    };

    aigit_plugin_kit::git::clear_queries();
    // Install and uninstall write configuration while holding round.lock. The
    // daemon may have noticed an intermediate config before waiting for this
    // lock, so compare the config stamp again after acquiring it and use the
    // completed configuration for this round.
    if matches!(
        check_config_reload(repo, ctx, true, |error, version| {
            ensure_daemon_meta_unlocked(repo, version, Some(std::process::id()), error);
        }),
        ConfigCheck::Stop
    ) {
        return false;
    }

    // 每轮起独立的 CenterConn，跑完立刻关闭回收 `aigit request --stream`，
    // 防止它 finish() 时拉起的后台 `aigit` 子进程长期挂成 `[aigit] <defunct>` 僵尸。
    let mut round_center = CenterConn::new(&repo.common_dir);
    let round_repo = ctx.notifications.for_round(repo);
    let res = round::run_one(
        &round_repo,
        &ctx.cfg,
        &mut round_center,
        RoundOpts {
            notification: Some(ctx.notifications.mode()),
            respect_push_interval: true,
            force_full: false,
            allow_rejoin: false,
            allow_moved: false,
            reuse_fetched_peers: false,
        },
    );
    drop(round_center);
    ctx.last_round_at = Instant::now();

    match res {
        Ok(outcome) => {
            ctx.notifications.pushed(repo, &outcome);
            ctx.last_center_error = None;
            ctx.cursor = ctx.cursor.max(outcome.start_event);
            ctx.last_round_ok = true;
            ctx.consecutive_errors = 0;
            ctx.push_deferred = outcome.push_deferred || outcome.needs_retry;
            // 检查结束不一定会动远端引用。照常轮询，避免当作欠推每秒问一次。
            ctx.awaiting_check = !outcome.push_deferred
                && outcome
                    .check
                    .as_ref()
                    .is_some_and(crate::check::Check::waiting);
            // 同步常驻版本、PID 与独立 config_error（若配置仍损坏则保留警报而不覆盖真实 last_round）。
            ensure_daemon_meta_unlocked(
                repo,
                &ctx.version,
                Some(std::process::id()),
                ctx.config_error.as_deref(),
            );
            true
        }
        Err(e) => {
            if e.code == "center" {
                ctx.note_center_error(repo, &e.message, false);
            } else {
                log_daemon(
                    repo,
                    Level::Warn,
                    Some(&e.code),
                    &format!("{} ({})", e.message, e.code),
                );
            }
            ctx.last_round_ok = false;
            ctx.consecutive_errors = ctx.consecutive_errors.saturating_add(1);
            // 出错时不清除内存中的 push_deferred，避免过 idleExit 提前退出（F-15）。
            if let Ok(Some(st)) = State::read(&repo.state_path()) {
                ctx.push_deferred |= st.push_deferred;
            }
            ensure_daemon_meta_unlocked(
                repo,
                &ctx.version,
                Some(std::process::id()),
                ctx.config_error.as_deref(),
            );
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 查“在不在跑”的办法是短暂拿一下 `daemon.lock`，正要启动的程序不能因此以为已有别人在跑。
    #[test]
    fn a_passing_probe_does_not_stop_the_daemon_from_starting() {
        let dir = std::env::temp_dir().join(format!("aigit-multi-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let init = aigit_plugin_kit::git::output(
            aigit_plugin_kit::git::command(&dir).args(["init", "-q"]),
            None,
        );
        assert_eq!(init.unwrap().code, 0);
        let repo = Repo::discover(&dir).unwrap();
        std::fs::create_dir_all(&repo.state_dir).unwrap();
        let path = repo.daemon_lock_path();
        let probe = fsutil::try_lock_exclusive_checked(&path).unwrap().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(probe);
        });
        assert!(acquire_daemon_lock(&repo).unwrap().is_some());
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
