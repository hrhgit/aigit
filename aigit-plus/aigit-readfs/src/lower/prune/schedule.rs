//! 清理调度与冷却状态协调：以独立 `.prune-schedule.lock` 串行化自动清理探测、唯一 runner
//! 启动、Backoff 更新、runner 接管复核与手动/自动清理冷却提交，不依赖 `/proc/locks` 或跨
//! PID namespace 可见性。
//!
//! 锁顺序（无环、无死锁）：
//! - `.prune-schedule.lock`（极短临界区）：持有期间绝不阻塞等 `.prune.lock`（只做非阻塞
//!   `probe_lock_busy` 或 `try_lock_exclusive`），绝不做目录扫描或引用收集；
//! - `.prune.lock`（清理执行期）：持有期间可在结束或 runner 写入退避时短暂阻塞取
//!   `.prune-schedule.lock` 提交冷却与调度状态。

use super::super::{LAST_PRUNE, PRUNE_LOCK, PRUNE_SCHEDULE_LOCK, PRUNE_SCHEDULE_STATE};
use crate::slots::io_error;
use crate::{Result, timeouts};
use aigit_plugin_kit::fsutil::{self, FileLock};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// 自动清理基础冷却时长（5 分钟）和删 0 份退避上限（6 小时）。
pub(super) const BASE_COOLDOWN_SECS: u64 = 300;
pub(super) const MAX_COOLDOWN_SECS: u64 = 6 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CooldownStamp {
    pub(super) at: u64,
    pub(super) cooldown_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingRunner {
    /// 发出该启动占位时的 `real_prune_gen`。
    pub(super) real_prune_gen: u64,
    /// 启动时的 Unix 毫秒时间戳；超过 `AUTO_PRUNE_LAUNCH_LEASE` 视为启动失联。
    pub(super) launched_at_ms: u64,
    /// 该启动是否因并发迟到 `Backoff` 写入冷却而被授权越过该 `Backoff` 冷却。
    #[serde(default)]
    pub(super) bypass_backoff: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ScheduleState {
    /// 每次真实清理（手动或自动实际执行完）完成时单调递增。
    #[serde(default)]
    pub(super) real_prune_gen: u64,
    /// 每次调度/冷却状态变更（Backoff、启动占位或真实清理完成）时单调递增。
    #[serde(default)]
    pub(super) state_gen: u64,
    /// 若最近一次写入 `.last-prune` 来自 `AutoDecision::Backoff`，记录该次写入的精确戳。
    #[serde(default)]
    pub(super) backoff_stamp: Option<CooldownStamp>,
    /// 写入 `backoff_stamp` 之前的 `.last-prune` 值，防并发 `Run` 覆盖 Backoff 后删 0 份二次翻倍。
    #[serde(default)]
    pub(super) pre_backoff_cooldown: Option<CooldownStamp>,
    /// 已启动、尚未进入 `run_prune(Auto)` 接管 `.prune.lock` 的后台 runner 占位。
    #[serde(default)]
    pub(super) pending_runner: Option<PendingRunner>,
}

/// 扫描前在 `.prune-schedule.lock` 内采到的调度快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScheduleSnapshot {
    pub(super) cooldown: Option<CooldownStamp>,
    pub(super) real_prune_gen: u64,
    pub(super) state_gen: u64,
}

/// 自动清理 runner 接管 `.prune.lock` 后携带的调度上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AutoRunContext {
    pub(super) bypassed_backoff: bool,
    pub(super) pre_backoff_cooldown: Option<CooldownStamp>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn lock_schedule(store: &Path) -> Result<FileLock> {
    let lock_path = store.join(PRUNE_SCHEDULE_LOCK);
    fsutil::lock_exclusive(&lock_path).map_err(|e| io_error(&lock_path, e))
}

fn prune_lock_is_busy(store: &Path) -> Result<bool> {
    let lock_path = store.join(PRUNE_LOCK);
    fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))
}

fn read_cooldown(store: &Path) -> Option<CooldownStamp> {
    let text = std::fs::read_to_string(store.join(LAST_PRUNE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_cooldown(store: &Path, stamp: CooldownStamp) -> Result<()> {
    let path = store.join(LAST_PRUNE);
    let bytes = serde_json::to_vec(&stamp).expect("CooldownStamp serializes");
    fsutil::write_private_atomic(&path, &bytes, false, false).map_err(|e| io_error(&path, e))
}

fn read_schedule_state(store: &Path) -> ScheduleState {
    let Ok(text) = std::fs::read_to_string(store.join(PRUNE_SCHEDULE_STATE)) else {
        return ScheduleState::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_schedule_state(store: &Path, state: &ScheduleState) -> Result<()> {
    let path = store.join(PRUNE_SCHEDULE_STATE);
    let bytes = serde_json::to_vec(state).expect("ScheduleState serializes");
    fsutil::write_private_atomic(&path, &bytes, false, false).map_err(|e| io_error(&path, e))
}

pub(super) fn stamp_in_cooldown(stamp: Option<CooldownStamp>, now_secs: u64) -> bool {
    let Some(stamp) = stamp else {
        return false;
    };
    now_secs >= stamp.at && now_secs.saturating_sub(stamp.at) < stamp.cooldown_secs
}

pub(super) fn pending_is_active(pending: Option<PendingRunner>, now_ms: u64) -> bool {
    let Some(pending) = pending else {
        return false;
    };
    let lease_ms = u64::try_from(timeouts::AUTO_PRUNE_LAUNCH_LEASE.as_millis()).unwrap_or(u64::MAX);
    now_ms >= pending.launched_at_ms && now_ms.saturating_sub(pending.launched_at_ms) < lease_ms
}

fn is_backoff_cooldown(latest: Option<CooldownStamp>, state: &ScheduleState) -> bool {
    latest.is_some() && state.backoff_stamp == latest
}

pub(super) fn next_cooldown_stamp(
    prev: Option<CooldownStamp>,
    pruned_anything: bool,
    now_secs: u64,
) -> CooldownStamp {
    let next_secs = if pruned_anything {
        BASE_COOLDOWN_SECS
    } else {
        prev.map(|p| {
            p.cooldown_secs
                .saturating_mul(2)
                .clamp(BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS)
        })
        .unwrap_or(BASE_COOLDOWN_SECS)
    };
    CooldownStamp {
        at: now_secs,
        cooldown_secs: next_secs,
    }
}

pub(super) fn in_cooldown(store: &Path) -> bool {
    stamp_in_cooldown(read_cooldown(store), now_unix_secs())
}

/// 扫描候选下层前在 `.prune-schedule.lock` 内检查冷却、待启动占位和 `.prune.lock` 忙状态，
/// 全部空闲才返回快照供锁外扫描使用。
pub(super) fn begin_auto_check(store: &Path) -> Result<Option<ScheduleSnapshot>> {
    if stamp_in_cooldown(read_cooldown(store), now_unix_secs()) {
        return Ok(None);
    }
    let _guard = lock_schedule(store)?;
    let now_secs = now_unix_secs();
    let now_ms = now_unix_ms();
    let cooldown = read_cooldown(store);
    if stamp_in_cooldown(cooldown, now_secs) {
        return Ok(None);
    }
    let state = read_schedule_state(store);
    if pending_is_active(state.pending_runner, now_ms) {
        return Ok(None);
    }
    if prune_lock_is_busy(store)? {
        return Ok(None);
    }
    Ok(Some(ScheduleSnapshot {
        cooldown,
        real_prune_gen: state.real_prune_gen,
        state_gen: state.state_gen,
    }))
}

/// 在 `.prune-schedule.lock` 内复核调度快照仍未变化且无活跃清理/待启动 runner 后，写入 Backoff 冷却。
pub(super) fn commit_auto_backoff(store: &Path, snapshot: ScheduleSnapshot) -> Result<()> {
    let _guard = lock_schedule(store)?;
    if prune_lock_is_busy(store)? {
        return Ok(());
    }
    let now_secs = now_unix_secs();
    let now_ms = now_unix_ms();
    let mut state = read_schedule_state(store);
    if pending_is_active(state.pending_runner, now_ms) {
        return Ok(());
    }
    let latest_cooldown = read_cooldown(store);
    if state.real_prune_gen != snapshot.real_prune_gen
        || state.state_gen != snapshot.state_gen
        || latest_cooldown != snapshot.cooldown
        || stamp_in_cooldown(latest_cooldown, now_secs)
    {
        return Ok(());
    }
    let new_stamp = next_cooldown_stamp(latest_cooldown, false, now_secs);
    state.state_gen = state.state_gen.saturating_add(1);
    state.backoff_stamp = Some(new_stamp);
    state.pre_backoff_cooldown = latest_cooldown;
    write_schedule_state(store, &state)?;
    write_cooldown(store, new_stamp)
}

/// 在 `.prune-schedule.lock` 内复核后唯一启动后台清理 runner。
///
/// 若在“检查冷却 -> 扫描 -> 启动”窗口内仅有并发 `Backoff` 写入冷却（期间无真实清理发生），
/// 仍允许本次 `Run` 启动 runner 并标记 `bypass_backoff`，防止旧 `Backoff` 挡住新 `Run`。
pub(super) fn launch_auto_runner(
    store: &Path,
    snapshot: ScheduleSnapshot,
    spawn: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let _guard = lock_schedule(store)?;
    if prune_lock_is_busy(store)? {
        return Ok(false);
    }
    let now_secs = now_unix_secs();
    let now_ms = now_unix_ms();
    let mut state = read_schedule_state(store);
    if pending_is_active(state.pending_runner, now_ms) {
        return Ok(false);
    }
    if state.real_prune_gen != snapshot.real_prune_gen {
        return Ok(false);
    }
    let latest_cooldown = read_cooldown(store);
    let cooldown_active = stamp_in_cooldown(latest_cooldown, now_secs);
    let only_backoff = is_backoff_cooldown(latest_cooldown, &state);
    if cooldown_active && !only_backoff {
        return Ok(false);
    }

    let prev_state = state.clone();
    state.state_gen = state.state_gen.saturating_add(1);
    state.pending_runner = Some(PendingRunner {
        real_prune_gen: state.real_prune_gen,
        launched_at_ms: now_ms,
        bypass_backoff: cooldown_active && only_backoff,
    });
    write_schedule_state(store, &state)?;
    if let Err(err) = spawn() {
        let _ = write_schedule_state(store, &prev_state);
        return Err(err);
    }
    Ok(true)
}

/// 自动清理 runner 入口：在 `.prune-schedule.lock` 内非阻塞抢占 `.prune.lock`，
/// 消费 `pending_runner` 占位并复核冷却后释放 `.prune-schedule.lock`，仅保留 `.prune.lock` 执行。
pub(super) fn enter_auto_prune(store: &Path) -> Result<Option<(FileLock, AutoRunContext)>> {
    let _sched_guard = lock_schedule(store)?;
    let mut state = read_schedule_state(store);
    let prune_lock = store.join(PRUNE_LOCK);
    let Some(prune_guard) =
        fsutil::try_lock_exclusive(&prune_lock).map_err(|e| io_error(&prune_lock, e))?
    else {
        if state.pending_runner.take().is_some() {
            let _ = write_schedule_state(store, &state);
        }
        return Ok(None);
    };

    let claimed = state.pending_runner.take();
    if claimed.is_some() {
        let _ = write_schedule_state(store, &state);
    }

    let now_secs = now_unix_secs();
    let latest_cooldown = read_cooldown(store);
    let bypassed_backoff = if stamp_in_cooldown(latest_cooldown, now_secs) {
        let allowed = claimed.is_some_and(|p| {
            p.bypass_backoff
                && p.real_prune_gen == state.real_prune_gen
                && is_backoff_cooldown(latest_cooldown, &state)
        });
        if !allowed {
            return Ok(None);
        }
        true
    } else {
        false
    };

    let pre_backoff_cooldown = if bypassed_backoff {
        state.pre_backoff_cooldown
    } else {
        latest_cooldown
    };
    Ok(Some((
        prune_guard,
        AutoRunContext {
            bypassed_backoff,
            pre_backoff_cooldown,
        },
    )))
}

/// runner 持 `.prune.lock` 复核候选时落入 `AutoDecision::Backoff`：
/// 若本次 runner 越过了已写入的 Backoff 冷却则不重复翻倍，否则在 `.prune-schedule.lock` 内记录。
pub(super) fn record_auto_runner_backoff(store: &Path, ctx: AutoRunContext) -> Result<()> {
    if ctx.bypassed_backoff {
        return Ok(());
    }
    let _sched_guard = lock_schedule(store)?;
    let now_secs = now_unix_secs();
    let latest_cooldown = read_cooldown(store);
    if stamp_in_cooldown(latest_cooldown, now_secs) {
        return Ok(());
    }
    let mut state = read_schedule_state(store);
    let new_stamp = next_cooldown_stamp(latest_cooldown, false, now_secs);
    state.state_gen = state.state_gen.saturating_add(1);
    state.backoff_stamp = Some(new_stamp);
    state.pre_backoff_cooldown = latest_cooldown;
    write_schedule_state(store, &state)?;
    write_cooldown(store, new_stamp)
}

/// 手动或自动真实清理完成后（仍持 `.prune.lock`），在 `.prune-schedule.lock` 内提交冷却与代数。
pub(super) fn finish_real_prune(store: &Path, did_work: bool, auto_ctx: Option<AutoRunContext>) {
    let Ok(_sched_guard) = lock_schedule(store) else {
        return;
    };
    let now_secs = now_unix_secs();
    let latest_cooldown = read_cooldown(store);
    let mut state = read_schedule_state(store);
    let prev_for_backoff = match auto_ctx {
        Some(ctx)
            if !did_work
                && ctx.bypassed_backoff
                && is_backoff_cooldown(latest_cooldown, &state) =>
        {
            ctx.pre_backoff_cooldown
        }
        _ => latest_cooldown,
    };
    let new_stamp = next_cooldown_stamp(prev_for_backoff, did_work, now_secs);
    state.real_prune_gen = state.real_prune_gen.saturating_add(1);
    state.state_gen = state.state_gen.saturating_add(1);
    state.backoff_stamp = None;
    state.pre_backoff_cooldown = None;
    state.pending_runner = None;
    let _ = write_schedule_state(store, &state);
    let _ = write_cooldown(store, new_stamp);
}
