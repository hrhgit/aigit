//! 旧下层清理（`aigit-readfs cow prune`）与换下层时的后台顺带清理（`cow prune --auto`）。
//!
//! 手动 `cow prune` 与 `cow follow` 顺带清理走同一条路：同一个执行函数、同一把 `.prune.lock`、
//! 同一个 `.last-prune` 冷却与退避状态、同一套工作树配置读取与错误码（`"config"`）。
//!
//! 规则：
//! 1. **按引用保留**：主干（`refs/aigit/main`）、主/链接工作树、显式 `--layer` 引用的下层不删；
//!    根集采不全时报错中止，绝不降级误删；拿排他锁之后再复检一次引用消除 TOCTOU。
//! 2. **触发和删除同一口径**：默认宽限期 7 天（`aigit-readfs.pruneExpire`，支持 `never`、`now`/`0`
//!    与 `s/m/h/d/w`）；自动清理在有孤儿目录或已过宽限期份数超过 `aigit-readfs.autoPrune`（默认 32）时
//!    脱离到后台执行；删了 0 份时冷却指数退避（5 分钟起至 6 小时）。
//! 3. **活挂载与构建中绝不删**：下层和 `.tmp-*`/`.trash-*` 统一走 `<库>/.locks/<名>.lock`。

mod auto;
mod refs;
#[cfg(test)]
mod tests;

pub use auto::{
    AUTO_PRUNE_THRESHOLD_DEFAULT, DEFAULT_EXPIRE_SECS, EXPIRE_NEVER, PruneConfig, parse_duration,
    parse_expire, read_prune_config_from, read_prune_config_in, spawn_auto_prune_if_needed,
};

use super::{LOCKS_DIR, PRUNE_LOCK, entry_lock_path, is_commit_hex};
use crate::config::RepoCtx;
use crate::slots::io_error;
use crate::{Result, timeouts};
use aigit_plugin_kit::fsutil::{self, FileLock};
use auto::{AutoDecision, decide_auto, expire_secs, in_cooldown, is_never, record_cooldown};
use refs::RefCollector;
use serde::Serialize;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static NEXT_TRASH_SEQ: AtomicU64 = AtomicU64::new(0);

/// 清理参数。
#[derive(Debug, Clone)]
pub struct PruneOptions {
    pub store: PathBuf,
    pub repo: Option<PathBuf>,
    pub expire: Duration,
    pub extra_layers: Vec<PathBuf>,
    pub dry_run: bool,
}

/// 为什么把剩下的下层留着。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct KeptCounts {
    /// 当前主干提交。
    pub main: usize,
    /// 工作树或 `--layer` 记着正在用的提交（即使当前没挂着）。
    pub referenced: usize,
    /// 有活进程正持共享锁挂着或读着的提交。
    pub mounted: usize,
    /// 还在宽限期内（或 `--expire never`）。
    pub recent: usize,
}

/// 一次清理的结果。
#[derive(Debug, Clone, Serialize)]
pub struct PruneReport {
    pub store: PathBuf,
    pub dry_run: bool,
    /// 宽限期秒数；`never` 时为 `null`。
    pub expire_secs: Option<u64>,
    pub pruned: Vec<String>,
    pub pruned_tmp: Vec<String>,
    pub kept: KeptCounts,
}

#[derive(Debug, Clone, Copy)]
enum RunMode {
    Manual,
    Auto { threshold: usize },
}

enum StoreEntry {
    Orphan {
        name: String,
        path: PathBuf,
    },
    Commit {
        name: String,
        path: PathBuf,
        /// 自动清理单次扫描缓存的过期判定；手动模式为 `None`（按挂载优先口径分类）。
        expired: Option<bool>,
    },
}

/// RAII 守卫：在 `prune_one` 为旧无锁下层刚建出锁文件后，无论正常保留还是提前 `?` 报错退出，
/// 都在释放 `ex_lock` 之前先删掉新建的锁文件，绝不意外续命宽限期（C7）。
struct NewLockCleanup<'a> {
    path: &'a Path,
    active: bool,
}

impl<'a> NewLockCleanup<'a> {
    fn new(path: &'a Path, created: bool) -> Self {
        Self {
            path,
            active: created,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for NewLockCleanup<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

/// 清理下层库 `opts.store` 里不再被引用、已过宽限期、且没有活挂载锁着的旧下层和孤儿临时目录。
pub fn prune(opts: &PruneOptions) -> Result<PruneReport> {
    crate::imp::check_platform()?;
    let ctx = match &opts.repo {
        Some(r) => Some(RepoCtx::discover(r)?),
        None => None,
    };
    prune_with_common_dir(opts, ctx.as_ref().map(|c| c.common_dir.as_path()))
}

/// 已有 `common_dir` 时直接清理，避免重复发现仓库（C6）。
#[doc(hidden)]
pub fn prune_with_common_dir(
    opts: &PruneOptions,
    common_dir: Option<&Path>,
) -> Result<PruneReport> {
    crate::imp::check_platform()?;
    Ok(run_prune(opts, RunMode::Manual, common_dir)?.expect("manual prune returns report"))
}

/// 供 `cow prune --auto` 调用：复用同一把 `.prune.lock`、同一冷却与同一清理实现。
#[doc(hidden)]
pub fn prune_auto(repo: &Path, store: &Path) -> Result<Option<PruneReport>> {
    crate::imp::check_platform()?;
    let ctx = RepoCtx::from_gitdir(repo)?;
    prune_auto_with_ctx(&ctx, store)
}

/// 已有 `RepoCtx` 时的自动清理入口（避免 `cow prune --auto` 重复发现仓库与读配置，C6）。
#[doc(hidden)]
pub fn prune_auto_with_ctx(ctx: &RepoCtx, store: &Path) -> Result<Option<PruneReport>> {
    crate::imp::check_platform()?;
    let cfg = read_prune_config_from(&ctx.config)?;
    if cfg.threshold == 0 || is_never(cfg.expire) {
        return Ok(None);
    }
    let opts = PruneOptions {
        store: store.to_path_buf(),
        repo: Some(ctx.git_dir.clone()),
        expire: cfg.expire,
        extra_layers: vec![],
        dry_run: false,
    };
    run_prune(
        &opts,
        RunMode::Auto {
            threshold: cfg.threshold,
        },
        Some(&ctx.common_dir),
    )
}

/// 同步版顺带清理（库 API 保留）：与 `cow prune --auto` 走完全同一条路。
pub fn auto_prune_if_needed(repo: &Path, store: &Path) -> Result<Option<PruneReport>> {
    if !store.exists() || in_cooldown(store) {
        return Ok(None);
    }
    prune_auto(repo, store)
}

fn acquire_manual_prune_lock(store: &Path, dry_run: bool) -> Result<Option<FileLock>> {
    if dry_run {
        return Ok(None);
    }
    let lock_path = store.join(PRUNE_LOCK);
    Ok(Some(
        fsutil::lock_exclusive(&lock_path).map_err(|e| io_error(&lock_path, e))?,
    ))
}

/// 枚举下层库条目；提供 `expire_check` 时在同一次遍历内顺带判定宽限期并统计，
/// 供自动清理在锁外单次完成阈值判定与候选采集，避免重复 `read_dir` 和对未过期条目二次 `stat`。
fn scan_store_entries(
    store: &Path,
    expire_check: Option<(SystemTime, Duration)>,
) -> Result<(Vec<StoreEntry>, usize, usize, usize)> {
    if expire_check.is_some() {
        crate::testhook::pause("auto_prune_before_count");
    }
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut expired_count = 0usize;
    let mut orphans = 0usize;
    for entry in std::fs::read_dir(store).map_err(|e| io_error(store, e))? {
        let entry = entry.map_err(|e| io_error(store, e))?;
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if name.starts_with(".tmp-") || name.starts_with(".trash-") {
            orphans += 1;
            out.push(StoreEntry::Orphan {
                name: name.to_string(),
                path,
            });
        } else if is_commit_hex(name) {
            total += 1;
            let expired = match expire_check {
                Some((now, expire)) => {
                    let lock_path = entry_lock_path(store, name);
                    let exp = !is_recent(&path, &lock_path, false, now, expire)?;
                    if exp {
                        expired_count += 1;
                    }
                    Some(exp)
                }
                None => None,
            };
            out.push(StoreEntry::Commit {
                name: name.to_string(),
                path,
                expired,
            });
        }
    }
    Ok((out, total, expired_count, orphans))
}

fn run_prune(
    opts: &PruneOptions,
    mode: RunMode,
    common_dir: Option<&Path>,
) -> Result<Option<PruneReport>> {
    if !opts.store.exists() {
        return Ok(matches!(mode, RunMode::Manual).then(|| PruneReport {
            store: opts.store.clone(),
            dry_run: opts.dry_run,
            expire_secs: expire_secs(opts.expire),
            pruned: vec![],
            pruned_tmp: vec![],
            kept: KeptCounts::default(),
        }));
    }
    let store = std::fs::canonicalize(&opts.store).map_err(|e| io_error(&opts.store, e))?;
    let now = SystemTime::now();
    let (_prune_guard, entries): (Option<FileLock>, Vec<StoreEntry>) = match mode {
        RunMode::Manual => {
            let guard = acquire_manual_prune_lock(&store, opts.dry_run)?;
            let (entries, ..) = scan_store_entries(&store, None)?;
            (guard, entries)
        }
        RunMode::Auto { threshold } => {
            crate::testhook::pause("auto_prune_runner_before_lock");
            let lock_path = store.join(PRUNE_LOCK);
            let Some(guard) =
                fsutil::try_lock_exclusive(&lock_path).map_err(|e| io_error(&lock_path, e))?
            else {
                return Ok(None);
            };
            if in_cooldown(&store) {
                return Ok(None);
            }
            let (entries, total, expired, orphans) =
                scan_store_entries(&store, Some((now, opts.expire)))?;
            match decide_auto(total, expired, orphans, threshold) {
                AutoDecision::Skip => return Ok(None),
                AutoDecision::Backoff => {
                    record_cooldown(&store, false);
                    return Ok(None);
                }
                AutoDecision::Run => (Some(guard), entries),
            }
        }
    };

    let mut collector = RefCollector::new(&store, common_dir, &opts.extra_layers);
    let (main_commit, referenced) = collector.collect()?;
    crate::testhook::pause("prune_after_collect_refs");

    let locks_dir = store.join(LOCKS_DIR);
    if !opts.dry_run {
        std::fs::create_dir_all(&locks_dir).map_err(|e| io_error(&locks_dir, e))?;
    }

    let mut report = PruneReport {
        store: store.clone(),
        dry_run: opts.dry_run,
        expire_secs: expire_secs(opts.expire),
        pruned: vec![],
        pruned_tmp: vec![],
        kept: KeptCounts::default(),
    };
    scan_entries(
        &store,
        &entries,
        opts,
        &mut collector,
        main_commit.as_deref(),
        &referenced,
        now,
        &mut report,
    )?;

    if !opts.dry_run {
        let pruned_commits: HashSet<&str> = report.pruned.iter().map(String::as_str).collect();
        let surviving_commits: HashSet<&str> = entries
            .iter()
            .filter_map(|e| match e {
                StoreEntry::Commit { name, .. } if !pruned_commits.contains(name.as_str()) => {
                    Some(name.as_str())
                }
                _ => None,
            })
            .collect();
        sweep_dangling_locks(&store, &locks_dir, &surviving_commits);
        let did_work = !report.pruned.is_empty() || !report.pruned_tmp.is_empty();
        record_cooldown(&store, did_work);
    }
    report.pruned.sort();
    report.pruned_tmp.sort();
    Ok(Some(report))
}

#[allow(clippy::too_many_arguments)]
fn scan_entries(
    store: &Path,
    entries: &[StoreEntry],
    opts: &PruneOptions,
    collector: &mut RefCollector<'_>,
    main_commit: Option<&str>,
    referenced: &HashSet<String>,
    now: SystemTime,
    report: &mut PruneReport,
) -> Result<()> {
    for item in entries {
        match item {
            StoreEntry::Orphan { name, path } => {
                if prune_orphan_entry(store, path, name, opts.dry_run)? {
                    report.pruned_tmp.push(name.clone());
                }
            }
            StoreEntry::Commit {
                name,
                path,
                expired,
            } => {
                if main_commit == Some(name.as_str()) {
                    report.kept.main += 1;
                    continue;
                }
                if referenced.contains(name.as_str()) {
                    report.kept.referenced += 1;
                    continue;
                }
                if *expired == Some(false) {
                    report.kept.recent += 1;
                    continue;
                }
                let lock_path = entry_lock_path(store, name);
                if opts.dry_run {
                    classify_dry_run(path, &lock_path, now, opts.expire, name, report)?;
                } else {
                    prune_one(
                        store,
                        path,
                        &lock_path,
                        collector,
                        now,
                        opts.expire,
                        name,
                        report,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn prune_orphan_entry(store: &Path, dir: &Path, name: &str, dry_run: bool) -> Result<bool> {
    let lock_path = entry_lock_path(store, name);
    if dry_run {
        return Ok(!fsutil::probe_lock_busy(&lock_path).map_err(|e| io_error(&lock_path, e))?);
    }
    let Some(lock) =
        fsutil::try_lock_exclusive_checked(&lock_path).map_err(|e| io_error(&lock_path, e))?
    else {
        return Ok(false);
    };
    match std::fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let _ = std::fs::remove_file(&lock_path);
            drop(lock);
            return Ok(false);
        }
        Err(e) => return Err(io_error(dir, e)),
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(dir, e)),
    }
    let _ = std::fs::remove_file(&lock_path);
    drop(lock);
    Ok(true)
}

fn time_is_recent(t: SystemTime, now: SystemTime, expire: Duration) -> bool {
    match now.duration_since(t) {
        Ok(age) => age < expire,
        Err(_) => true,
    }
}

pub(super) fn is_recent(
    dir: &Path,
    lock_path: &Path,
    lock_just_created: bool,
    now: SystemTime,
    expire: Duration,
) -> Result<bool> {
    if is_never(expire) {
        return Ok(true);
    }
    if expire.is_zero() {
        return Ok(false);
    }
    let dir_t = match std::fs::metadata(dir) {
        Ok(m) => m.modified().unwrap_or(now),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(io_error(dir, e)),
    };
    if time_is_recent(dir_t, now, expire) {
        return Ok(true);
    }
    if lock_just_created {
        return Ok(false);
    }
    match std::fs::metadata(lock_path) {
        Ok(m) => Ok(time_is_recent(m.modified().unwrap_or(now), now, expire)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(lock_path, e)),
    }
}

fn classify_dry_run(
    path: &Path,
    lock_path: &Path,
    now: SystemTime,
    expire: Duration,
    name: &str,
    report: &mut PruneReport,
) -> Result<()> {
    if fsutil::probe_lock_busy(lock_path).map_err(|e| io_error(lock_path, e))? {
        report.kept.mounted += 1;
        return Ok(());
    }
    if is_recent(path, lock_path, false, now, expire)? {
        report.kept.recent += 1;
        return Ok(());
    }
    report.pruned.push(name.to_string());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn prune_one(
    store: &Path,
    path: &Path,
    lock_path: &Path,
    collector: &mut RefCollector<'_>,
    now: SystemTime,
    expire: Duration,
    name: &str,
    report: &mut PruneReport,
) -> Result<()> {
    let Some(ex_lock) =
        fsutil::try_lock_exclusive_checked(lock_path).map_err(|e| io_error(lock_path, e))?
    else {
        report.kept.mounted += 1;
        return Ok(());
    };
    // 声明顺序保证 `new_lock_cleanup` 先于 `ex_lock` 释放（持锁期间删新建锁文件，C7）。
    let created = ex_lock.was_created();
    let mut new_lock_cleanup = NewLockCleanup::new(lock_path, created);

    if !path.is_dir() {
        return Ok(());
    }
    if is_recent(path, lock_path, created, now, expire)? {
        report.kept.recent += 1;
        return Ok(());
    }
    // S3 TOCTOU：拿到排他锁之后重新核对引用，绝不信锁外采的陈旧结果。
    let (cur_main, cur_refs) = collector.collect()?;
    if cur_main.as_deref() == Some(name) {
        report.kept.main += 1;
        return Ok(());
    }
    if cur_refs.contains(name) {
        report.kept.referenced += 1;
        return Ok(());
    }

    // 先锁 `.trash-*.lock` 再改名，放开提交锁后仍持垃圾锁删除目录（防 M3 并发抢删）。
    let seq = NEXT_TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    let trash_name = format!(".trash-{name}-{}-{seq}", std::process::id());
    let trash = store.join(&trash_name);
    let trash_lock_path = entry_lock_path(store, &trash_name);
    let trash_lock = fsutil::lock_exclusive_checked(&trash_lock_path)
        .map_err(|e| io_error(&trash_lock_path, e))?;

    std::fs::rename(path, &trash).map_err(|e| {
        let _ = std::fs::remove_file(&trash_lock_path);
        io_error(path, e)
    })?;
    new_lock_cleanup.disarm();
    let _ = std::fs::remove_file(lock_path);
    drop(ex_lock);

    crate::testhook::pause("prune_before_trash_remove");

    match std::fs::remove_dir_all(&trash) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&trash, e)),
    }
    let _ = std::fs::remove_file(&trash_lock_path);
    drop(trash_lock);
    report.pruned.push(name.to_string());
    Ok(())
}

/// 清掉对应目录已不存在且无人锁着的残余 `.locks/*.lock` 文件（含提交锁与 `.tmp`/`.trash` 锁）。
fn sweep_dangling_locks(store: &Path, locks_dir: &Path, surviving_commits: &HashSet<&str>) {
    let Ok(entries) = std::fs::read_dir(locks_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(stem) = s.strip_suffix(".lock") else {
            continue;
        };
        let managed =
            is_commit_hex(stem) || stem.starts_with(".tmp-") || stem.starts_with(".trash-");
        if !managed || surviving_commits.contains(stem) || store.join(stem).exists() {
            continue;
        }
        let path = entry.path();
        if (stem.starts_with(".tmp-") || stem.starts_with(".trash-"))
            && let Ok(meta) = std::fs::symlink_metadata(&path)
            && let Ok(mtime) = meta.modified()
            && now
                .duration_since(mtime)
                .is_ok_and(|age| age < timeouts::PRUNE_LOCK_FRESH_GRACE)
        {
            continue;
        }
        if let Ok(Some(ex)) = fsutil::try_lock_exclusive_checked(&path) {
            if !store.join(stem).exists() {
                let _ = std::fs::remove_file(&path);
            }
            drop(ex);
        }
    }
}
