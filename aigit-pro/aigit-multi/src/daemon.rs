//! 跑着的同步程序：一把锁保证一个仓库只跑一个；`--once` 走一轮就退；
//! 常驻模式经 kit 流式封装等本机事件、到 `pollInterval` 问远端、`idleExit` 到了自己退。

use crate::config::Config;
use crate::round::{self, RoundOpts, RoundOutcome};
use crate::state::State;
use crate::{CenterConn, Repo, Result, SUBSCRIBED_EVENTS, now};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::ConfigWatch;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// `aigit multi run --once` 的结果。
#[derive(Debug)]
pub enum OnceOutcome {
    /// 另一个同步程序正拿着锁，跳过并退出 0。
    Busy,
    /// 成功跑完一轮。
    Ran(RoundOutcome),
}

impl OnceOutcome {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Busy => json!({
                "ok": true,
                "skipped": true,
                "reason": "running",
                "message": "同步程序已经在运行，跳过这一轮",
            }),
            Self::Ran(r) => r.to_json(),
        }
    }

    pub fn render_text(&self) -> String {
        match self {
            Self::Busy => "aigit-multi：同步程序已经在运行，跳过这一轮".to_string(),
            Self::Ran(r) => {
                if r.noop {
                    format!("aigit-multi：没有变化（{} ms）", r.ms)
                } else {
                    format!(
                        "aigit-multi：完成一轮（{} ms；推主干={}、推现状单={}、推版本={}、删引用={}、收={}、关={}、等主干={}）",
                        r.ms,
                        if r.pushed_main { "是" } else { "否" },
                        if r.pushed_manifest { "是" } else { "否" },
                        r.pushed_versions,
                        r.deleted_refs,
                        r.published_theirs.len(),
                        r.closed_theirs.len(),
                        r.waiting,
                    )
                }
            }
        }
    }
}

/// 执行 `aigit multi run --once`：拿锁，走一轮，退出；拿不到锁返回 `Ok(OnceOutcome::Busy)`。
pub fn run_once(repo: &Repo) -> Result<OnceOutcome> {
    let cfg = Config::load(repo)?;
    let _ = cfg.require_remote()?;
    let Some(_lock) = fsutil::try_lock_exclusive(&repo.lock_path())? else {
        return Ok(OnceOutcome::Busy);
    };
    let mut center = CenterConn::new(&repo.common_dir);
    let outcome = round::run_one(
        repo,
        &cfg,
        &mut center,
        RoundOpts {
            respect_push_interval: false,
            force_full: false,
        },
    )?;
    Ok(OnceOutcome::Ran(outcome))
}

/// 自己写入本机中心的事件签名（避免被当成本机新活动，防止空转或误重置 `idleExit`）。
#[derive(Default)]
struct SelfEmitted {
    published: HashSet<(String, String)>,
    closed: HashSet<String>,
}

impl SelfEmitted {
    fn from_outcome(outcome: &RoundOutcome) -> Self {
        let mut s = Self::default();
        for (c, v) in &outcome.published_theirs {
            s.published.insert((c.clone(), v.clone()));
        }
        for c in &outcome.closed_theirs {
            s.closed.insert(c.clone());
        }
        s
    }

    /// 判断一条中心事件是不是别的本机操作引起的（不是我们自己 `theirs` 写出来的）。
    fn is_external_local_event(&self, ev: &Value) -> bool {
        let kind = ev["kind"].as_str().unwrap_or("");
        let change = ev["change"].as_str().unwrap_or("");
        match kind {
            "opened" => !self.published.iter().any(|(c, _)| c == change),
            "version" => {
                let ver = ev["data"]["version"].as_str().unwrap_or("");
                !self
                    .published
                    .contains(&(change.to_string(), ver.to_string()))
            }
            "closed" => !self.closed.contains(change),
            _ => true,
        }
    }
}

/// 执行常驻 `aigit multi run`：拿不到锁直接退出 0；拿到锁先走一轮，再循环等本机事件或轮询到期。
pub fn run_daemon(repo: &Repo) -> Result<()> {
    let Some(_lock) = fsutil::try_lock_exclusive(&repo.lock_path())? else {
        return Ok(());
    };
    let mut cfg_watch: ConfigWatch<Config> = ConfigWatch::new(&repo.common_dir);
    let mut cfg = cfg_watch.get_or_load(|| Config::load(repo))?.clone();
    if cfg.remote.is_none() {
        return Ok(());
    }

    let mut center = CenterConn::new(&repo.common_dir);
    let mut cursor = center.main_info(true).map(|m| m.last_event).unwrap_or(0);
    let mut last_local_activity = Instant::now();
    let mut last_push_instant = initial_last_push_instant(repo);

    // 启动后先走第一轮。
    let first = run_daemon_round(repo, &cfg, &mut center);
    let mut last_poll = Instant::now();
    let mut push_deferred = first.push_deferred;
    if first.did_push {
        last_push_instant = Some(Instant::now());
    }
    let mut self_emitted = first.self_emitted;
    // 把第一轮自己写出的事件越过，同时不漏掉第一轮期间本机并发产生的事件。
    if advance_cursor_has_local(&mut center, &mut cursor, &self_emitted) {
        last_local_activity = Instant::now();
    }
    self_emitted = SelfEmitted::default();

    loop {
        if reload_config_stopped(repo, &mut cfg_watch, &mut cfg) {
            return Ok(());
        }
        match wait_for_next_trigger(
            repo,
            &mut cfg_watch,
            &mut cfg,
            &mut center,
            &mut cursor,
            &self_emitted,
            last_poll,
            last_push_instant,
            last_local_activity,
            push_deferred,
        ) {
            WaitTrigger::Exit => return Ok(()),
            WaitTrigger::Run { woke_by_local } => {
                let res = run_daemon_round(repo, &cfg, &mut center);
                last_poll = Instant::now();
                push_deferred = res.push_deferred;
                if res.did_push {
                    last_push_instant = Some(Instant::now());
                }
                self_emitted = res.self_emitted;
                let saw_local = advance_cursor_has_local(&mut center, &mut cursor, &self_emitted);
                if saw_local || woke_by_local {
                    last_local_activity = Instant::now();
                }
                self_emitted = SelfEmitted::default();
            }
        }
    }
}

enum WaitTrigger {
    Exit,
    Run { woke_by_local: bool },
}

fn reload_config_stopped(
    repo: &Repo,
    cfg_watch: &mut ConfigWatch<Config>,
    cfg: &mut Config,
) -> bool {
    if let Ok((new_cfg, changed)) = cfg_watch.get_or_load_changed(|| Config::load(repo))
        && changed
    {
        *cfg = new_cfg.clone();
        return cfg.remote.is_none();
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn wait_for_next_trigger(
    repo: &Repo,
    cfg_watch: &mut ConfigWatch<Config>,
    cfg: &mut Config,
    center: &mut CenterConn,
    cursor: &mut i64,
    self_emitted: &SelfEmitted,
    last_poll: Instant,
    last_push_instant: Option<Instant>,
    last_local_activity: Instant,
    push_deferred: bool,
) -> WaitTrigger {
    let poll_step = Duration::from_secs(cfg.poll_interval).max(Duration::from_millis(100));
    let poll_due = last_poll + poll_step;
    let push_due = push_deferred
        .then(|| last_push_instant.unwrap_or(last_poll) + Duration::from_secs(cfg.push_interval));
    let idle_due =
        (cfg.idle_exit > 0).then(|| last_local_activity + Duration::from_secs(cfg.idle_exit));

    loop {
        if let Ok((new_cfg, changed)) = cfg_watch.get_or_load_changed(|| Config::load(repo))
            && changed
        {
            *cfg = new_cfg.clone();
            if cfg.remote.is_none() {
                return WaitTrigger::Exit;
            }
            return WaitTrigger::Run {
                woke_by_local: false,
            };
        }
        if advance_cursor_has_local(center, cursor, self_emitted) {
            return WaitTrigger::Run {
                woke_by_local: true,
            };
        }
        let now_inst = Instant::now();
        if push_due.is_some_and(|d| now_inst >= d) || now_inst >= poll_due {
            return WaitTrigger::Run {
                woke_by_local: false,
            };
        }
        if !push_deferred && idle_due.is_some_and(|d| now_inst >= d) {
            return WaitTrigger::Exit;
        }
        let mut next_wake = poll_due;
        if let Some(d) = push_due {
            next_wake = next_wake.min(d);
        }
        if !push_deferred && let Some(d) = idle_due {
            next_wake = next_wake.min(d);
        }
        let wait = next_wake
            .saturating_duration_since(now_inst)
            .min(Duration::from_millis(100));
        std::thread::sleep(wait.max(Duration::from_millis(10)));
    }
}

struct DaemonRoundInfo {
    push_deferred: bool,
    did_push: bool,
    self_emitted: SelfEmitted,
}

fn run_daemon_round(repo: &Repo, cfg: &Config, center: &mut CenterConn) -> DaemonRoundInfo {
    match round::run_one(
        repo,
        cfg,
        center,
        RoundOpts {
            respect_push_interval: true,
            force_full: false,
        },
    ) {
        Ok(outcome) => {
            let did_push = outcome.pushed_main
                || outcome.pushed_manifest
                || outcome.pushed_versions > 0
                || outcome.deleted_refs > 0;
            DaemonRoundInfo {
                push_deferred: outcome.push_deferred,
                did_push,
                self_emitted: SelfEmitted::from_outcome(&outcome),
            }
        }
        Err(e) => {
            eprintln!("aigit-multi [{}]: {} ({})", now(), e.message, e.code);
            DaemonRoundInfo {
                push_deferred: false,
                did_push: false,
                self_emitted: SelfEmitted::default(),
            }
        }
    }
}

/// 经持久流检查本机中心是否有新事件；返回是否存在非 `self_emitted` 导致的本机订阅事件。
fn advance_cursor_has_local(
    center: &mut CenterConn,
    cursor: &mut i64,
    self_emitted: &SelfEmitted,
) -> bool {
    let Ok(info) = center.main_info(true) else {
        return false;
    };
    if info.last_event <= *cursor {
        return false;
    }
    let req = json!({
        "op": "events",
        "since": *cursor,
        "kinds": SUBSCRIBED_EVENTS,
        "on_disk": true,
    });
    let Ok(resp) = center.ask(&req) else {
        return false;
    };
    let next = resp["next"].as_i64().unwrap_or(info.last_event);
    *cursor = (*cursor).max(next);
    resp["events"]
        .as_array()
        .is_some_and(|list| list.iter().any(|e| self_emitted.is_external_local_event(e)))
}

fn initial_last_push_instant(repo: &Repo) -> Option<Instant> {
    let st = State::read(&repo.state_path()).ok().flatten()?;
    let last_push = st.last_push_at?;
    let elapsed = now().saturating_sub(last_push).max(0) as u64;
    Instant::now().checked_sub(Duration::from_secs(elapsed))
}
