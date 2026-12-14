//! 清理配置解析、宽限期时长、统一 `.last-prune` 冷却/退避以及 `cow follow` 后台顺带清理触发（C7）。

use super::{LAST_PRUNE, PRUNE_LOCK, is_recent};
use crate::config::{CowConfig, RepoCtx};
use crate::lower::{entry_lock_path, is_commit_hex};
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::{fsutil, platform};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 默认宽限期：7 天（对齐内核 7 天保留期，也护住独立层过长周末；可通过 `aigit-readfs.pruneExpire` 或 `--expire` 调整）。
pub const DEFAULT_EXPIRE_SECS: u64 = 7 * 24 * 3600;
/// 永不按时间删除提交下层的哨兵时长（对应 `never`，仍清理孤儿 `.tmp-*`/`.trash-*`）。
pub const EXPIRE_NEVER: Duration = Duration::MAX;
/// `cow follow` 顺带清理的默认触发阈值：存在孤儿目录或已过宽限期的下层数超过此值才触发（`aigit-readfs.autoPrune`，0 关闭）。
pub const AUTO_PRUNE_THRESHOLD_DEFAULT: usize = 32;
/// 自动清理基础冷却时长（5 分钟）和删 0 份退避上限（6 小时）。
const BASE_COOLDOWN_SECS: u64 = 300;
const MAX_COOLDOWN_SECS: u64 = 6 * 3600;

/// 仓库/工作树级清理配置（`aigit-readfs.autoPrune`、`aigit-readfs.pruneExpire`）。
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct PruneConfig {
    pub threshold: usize,
    pub expire: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct CooldownStamp {
    at: u64,
    cooldown_secs: u64,
}

pub(super) fn is_never(expire: Duration) -> bool {
    expire == EXPIRE_NEVER
}

pub(super) fn expire_secs(expire: Duration) -> Option<u64> {
    (!is_never(expire)).then_some(expire.as_secs())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 解析宽限期：`never`、`now`、`0`、纯秒数，或带 `s`/`m`/`h`/`d`/`w` 后缀。
pub fn parse_expire(text: &str) -> Result<Duration> {
    let raw = text.trim();
    let lower = raw.to_ascii_lowercase();
    if lower == "never" {
        return Ok(EXPIRE_NEVER);
    }
    parse_duration(raw)
}

/// 解析时长：`now`、`0`、纯秒数，或带 `s`/`m`/`h`/`d`/`w` 后缀。
pub fn parse_duration(text: &str) -> Result<Duration> {
    let raw = text.trim();
    let lower = raw.to_ascii_lowercase();
    if lower == "now" || lower == "0" {
        return Ok(Duration::ZERO);
    }
    let (num, mul) = match lower.as_bytes().last() {
        Some(b's') => (&lower[..lower.len() - 1], 1u64),
        Some(b'm') => (&lower[..lower.len() - 1], 60),
        Some(b'h') => (&lower[..lower.len() - 1], 3600),
        Some(b'd') => (&lower[..lower.len() - 1], 86_400),
        Some(b'w') => (&lower[..lower.len() - 1], 7 * 86_400),
        _ => (lower.as_str(), 1),
    };
    let n: u64 = num.parse().map_err(|_| {
        Error::new(
            "usage",
            format!("看不懂时长 {raw:?}：写成秒数，或带 s/m/h/d/w（如 24h、7d），或 now / never"),
        )
    })?;
    let secs = n
        .checked_mul(mul)
        .ok_or_else(|| Error::new("usage", format!("时长 {raw:?} 太大")))?;
    Ok(Duration::from_secs(secs))
}

/// 从统一读出的 [`CowConfig`] 解析清理配置（非法统一报 `"config"`，C7）。
#[doc(hidden)]
pub fn read_prune_config_from(cfg: &CowConfig) -> Result<PruneConfig> {
    let threshold = match cfg.auto_prune.as_deref() {
        Some(v) => v.parse::<usize>().map_err(|_| {
            Error::new(
                "config",
                format!("aigit-readfs.autoPrune 不是非负整数：{v:?}"),
            )
        })?,
        None => AUTO_PRUNE_THRESHOLD_DEFAULT,
    };
    let expire = match cfg.prune_expire.as_deref() {
        Some(v) => parse_expire(v).map_err(|e| {
            Error::new(
                "config",
                format!("aigit-readfs.pruneExpire 无效：{}", e.message),
            )
        })?,
        None => Duration::from_secs(DEFAULT_EXPIRE_SECS),
    };
    Ok(PruneConfig { threshold, expire })
}

/// 在工作目录/仓库 `dir` 中读取清理配置（尊重 `config.worktree` 与 `[include]`，M7 / C7）。
#[doc(hidden)]
pub fn read_prune_config_in(dir: &Path) -> Result<PruneConfig> {
    let ctx = RepoCtx::discover(dir)?;
    read_prune_config_from(&ctx.config)
}

fn read_cooldown(store: &Path) -> Option<CooldownStamp> {
    let text = std::fs::read_to_string(store.join(LAST_PRUNE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn stamp_in_cooldown(stamp: Option<CooldownStamp>, now: u64) -> bool {
    let Some(stamp) = stamp else {
        return false;
    };
    now >= stamp.at && now.saturating_sub(stamp.at) < stamp.cooldown_secs
}

pub(super) fn in_cooldown(store: &Path) -> bool {
    stamp_in_cooldown(read_cooldown(store), now_unix_secs())
}

pub(super) fn record_cooldown(store: &Path, pruned_anything: bool) {
    let next_secs = if pruned_anything {
        BASE_COOLDOWN_SECS
    } else {
        read_cooldown(store)
            .map(|prev| {
                prev.cooldown_secs
                    .saturating_mul(2)
                    .clamp(BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS)
            })
            .unwrap_or(BASE_COOLDOWN_SECS)
    };
    let stamp = CooldownStamp {
        at: now_unix_secs(),
        cooldown_secs: next_secs,
    };
    if let Ok(bytes) = serde_json::to_vec(&stamp) {
        let _ = fsutil::write_private_atomic(&store.join(LAST_PRUNE), &bytes, false, false);
    }
}

/// 自动清理触发判定（前台触发与后台实跑共用同一规则，C7）：
/// - 只要有孤儿 `.tmp-*`/`.trash-*` 就立即触发（不受阈值与宽限期压制）；
/// - 否则仅当已过宽限期的提交下层超过 `threshold` 时触发；
/// - 提交下层总数超过 `threshold` 但未过宽限期时返回 `Backoff`（拉长冷却，避免重复空扫）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AutoDecision {
    Run,
    Skip,
    Backoff,
}

pub(super) fn decide_auto(
    total: usize,
    expired: usize,
    orphans: usize,
    threshold: usize,
) -> AutoDecision {
    if orphans > 0 || expired > threshold {
        AutoDecision::Run
    } else if total > threshold {
        AutoDecision::Backoff
    } else {
        AutoDecision::Skip
    }
}

/// 返回 `(提交下层总数, 已过宽限期的提交下层数, 孤儿 .tmp/.trash 数)`，全用 `stat` 不起子进程。
pub(super) fn count_candidates(
    store: &Path,
    now: SystemTime,
    expire: Duration,
) -> Result<(usize, usize, usize)> {
    crate::testhook::pause("auto_prune_before_count");
    let entries = match std::fs::read_dir(store) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((0, 0, 0)),
        Err(e) => return Err(io_error(store, e)),
    };
    let mut total = 0usize;
    let mut expired = 0usize;
    let mut orphans = 0usize;
    for entry in entries {
        let entry = entry.map_err(|e| io_error(store, e))?;
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(".tmp-") || name.starts_with(".trash-") {
            orphans += 1;
        } else if is_commit_hex(name) {
            total += 1;
            let lock_path = entry_lock_path(store, name);
            if !is_recent(&entry.path(), &lock_path, false, now, expire)? {
                expired += 1;
            }
        }
    }
    Ok((total, expired, orphans))
}

/// 供 `cow follow` 使用：直接复用当前工作树的 `RepoCtx` 配置（尊重 `config.worktree`），
/// 达标则脱离到后台跑 `cow prune --auto --repo <ctx.git_dir>`（C7）。
#[doc(hidden)]
pub fn spawn_auto_prune_if_needed(ctx: &RepoCtx, store: &Path) -> Result<bool> {
    if !store.exists() {
        return Ok(false);
    }
    let initial_cooldown = read_cooldown(store);
    if stamp_in_cooldown(initial_cooldown, now_unix_secs()) {
        return Ok(false);
    }
    let cfg = read_prune_config_from(&ctx.config)?;
    if cfg.threshold == 0 || is_never(cfg.expire) {
        return Ok(false);
    }
    let prune_lock = store.join(PRUNE_LOCK);
    if fsutil::probe_lock_busy(&prune_lock).unwrap_or(false) {
        return Ok(false);
    }
    let (total, expired, orphans) = count_candidates(store, SystemTime::now(), cfg.expire)?;
    match decide_auto(total, expired, orphans, cfg.threshold) {
        AutoDecision::Skip => return Ok(false),
        AutoDecision::Backoff => {
            crate::testhook::pause("auto_prune_before_backoff_lock");
            // 持 `.prune.lock` 后复核最新 `.last-prune`：仅当旧快照仍有效且未进入冷却时才延长，
            // 避免并发 `Backoff` 连环翻倍或覆盖已被手动/自动清理重置的冷却（C7）。
            if let Ok(Some(_guard)) = fsutil::try_lock_exclusive(&prune_lock) {
                let latest_cooldown = read_cooldown(store);
                if latest_cooldown == initial_cooldown
                    && !stamp_in_cooldown(latest_cooldown, now_unix_secs())
                {
                    record_cooldown(store, false);
                }
            }
            return Ok(false);
        }
        AutoDecision::Run => {}
    }
    crate::testhook::pause("auto_prune_before_final_probe");
    if fsutil::probe_lock_busy(&prune_lock).unwrap_or(false) {
        return Ok(false);
    }
    let exe = std::env::current_exe().map_err(|e| Error::new("io", e.to_string()))?;
    let store_s = store.display().to_string();
    // 传 `ctx.git_dir`（工作树 gitdir），确保后台子进程同样读取该工作树的 `config.worktree`（C7）。
    let repo_s = ctx.git_dir.display().to_string();
    platform::spawn_detached(
        &exe,
        &[
            "cow", "prune", "--auto", "--store", &store_s, "--repo", &repo_s,
        ],
        &ctx.common_dir,
        &store.join(".prune.log"),
        &[],
    )
    .map_err(|e| Error::new("io", format!("后台启动 cow prune 失败：{e}")))?;
    Ok(true)
}
