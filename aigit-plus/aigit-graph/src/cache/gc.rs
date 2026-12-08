//! 缓存清理与跨进程低成本抽检：按 `v<N>/` 目录隔离版本，只清理 `< current` 的旧版本目录
//! （绝不删除更高版本目录，避免多二进制升级期互清），不读盘解析 JSON，不删当前版本的分片目录。

use super::codec::SNAPSHOT_HEADER_LEN;
use super::snapshot::{TREES_SUBDIR, has_valid_magic};
use super::version_dir;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub(super) static LAST_GC: OnceLock<Mutex<HashMap<(PathBuf, u32), Instant>>> = OnceLock::new();

/// 默认缓存保留时间（30 天）。
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(30 * 86_400);
/// 默认单文件 blob 缓存最多保留的条目数。
pub const DEFAULT_MAX_ENTRIES: usize = 50_000;
/// 默认整树快照最多保留的份数。
pub const DEFAULT_MAX_SNAPSHOTS: usize = 32;
/// 残留临时文件清理阈值（避免误删正在并发写入的临时文件）。
const STALE_TMP_AGE: Duration = Duration::from_secs(3600);
/// 跨进程与进程内自动 GC 抽检的最小间隔（10 分钟）。
pub(super) const GC_CHECK_INTERVAL: Duration = Duration::from_secs(600);
/// 抽检单个分片时最多检查 `mtime` 的文件数。
const SAMPLE_MTIME_LIMIT: usize = 16;
/// 跨进程节流戳文件名。
pub(super) const GC_STAMP_FILE: &str = ".gc-stamp";

/// 缓存淘汰策略：`None` 表示关闭该项淘汰（配置写 0）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePolicy {
    pub max_age: Option<Duration>,
    pub max_entries: Option<usize>,
    pub max_snapshots: Option<usize>,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            max_age: Some(DEFAULT_MAX_AGE),
            max_entries: Some(DEFAULT_MAX_ENTRIES),
            max_snapshots: Some(DEFAULT_MAX_SNAPSHOTS),
        }
    }
}

/// 缓存清理统计。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct GcStats {
    pub removed_stale_version: usize,
    pub removed_expired: usize,
    pub removed_overflow: usize,
    pub removed_corrupt: usize,
    pub removed_tmp: usize,
    pub kept: usize,
}

/// 解析 `v<N>` 版本目录名。
fn parse_version_dir(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('v')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

// 过渡兼容：识别 v2 及之前平铺在 `<cache_dir>/<ab>/` 下的两位十六进制旧分片目录。
// 删除条件：确认所有已部署仓库均已迁至 `v<N>/` 目录布局且不再存在平铺缓存时删除。
fn is_legacy_shard_dir(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 清理低于 `parser_version` 的旧版本目录、过期、空/截断损坏以及超过上限的缓存文件；
/// 保留更高版本目录（`v<M>` 且 `M > parser_version`）避免跨二进制版本漂移互清，
/// 不读盘解析 JSON，也不删除当前版本的分片目录（避免与并发写竞争）。
pub fn gc(cache_dir: &Path, parser_version: u32, max_age: Duration, max_entries: usize) -> GcStats {
    gc_with_policy(
        cache_dir,
        parser_version,
        CachePolicy {
            max_age: Some(max_age),
            max_entries: Some(max_entries),
            max_snapshots: Some(DEFAULT_MAX_SNAPSHOTS),
        },
    )
}

/// 按 `CachePolicy` 清理缓存（`max_age`/`max_entries`/`max_snapshots` 为 `None` 时跳过对应项）。
pub fn gc_with_policy(cache_dir: &Path, parser_version: u32, policy: CachePolicy) -> GcStats {
    let mut stats = GcStats::default();
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return stats;
    };
    let now = SystemTime::now();
    let mut live_blobs: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut live_snapshots: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == GC_STAMP_FILE {
            continue;
        }
        if path.is_dir() {
            match parse_version_dir(&name_str) {
                Some(v) if v == parser_version => {
                    gc_active_version_dir(
                        &path,
                        policy.max_age,
                        now,
                        &mut stats,
                        &mut live_blobs,
                        &mut live_snapshots,
                    );
                }
                Some(v) if v < parser_version => {
                    gc_stale_dir(&path, now, &mut stats);
                }
                Some(_) => {
                    // 更高版本的缓存目录（其他刚升级的插件写入）：绝不删除。
                }
                None if is_legacy_shard_dir(&name_str) => {
                    gc_stale_dir(&path, now, &mut stats);
                }
                None => {}
            }
        } else if path.is_file() {
            // 过渡期旧版平铺短 blob 缓存文件或残留临时文件。
            gc_stale_file(&path, now, &mut stats);
        }
    }

    evict_overflow(&mut live_blobs, policy.max_entries, &mut stats);
    evict_overflow(&mut live_snapshots, policy.max_snapshots, &mut stats);
    stats.kept = live_blobs.len() + live_snapshots.len();
    stats
}

fn evict_overflow(
    live: &mut Vec<(SystemTime, PathBuf)>,
    limit: Option<usize>,
    stats: &mut GcStats,
) {
    if let Some(max_n) = limit
        && live.len() > max_n
    {
        live.sort_by_key(|(mtime, _)| *mtime);
        let drop_n = live.len() - max_n;
        for (_, path) in live.drain(..drop_n) {
            if fs::remove_file(&path).is_ok() {
                stats.removed_overflow += 1;
            }
        }
    }
}

fn gc_active_version_dir(
    ver_dir: &Path,
    max_age: Option<Duration>,
    now: SystemTime,
    stats: &mut GcStats,
    live_blobs: &mut Vec<(SystemTime, PathBuf)>,
    live_snapshots: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(ver_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let is_trees = entry.file_name().to_str() == Some(TREES_SUBDIR);
            // 保留 `trees/` 与两位十六进制分片目录，绝不 rmdir，防止并发 write 报 ENOENT。
            if let Ok(sub) = fs::read_dir(&path) {
                for item in sub.flatten() {
                    let p = item.path();
                    if p.is_file() {
                        if is_trees {
                            inspect_active_snapshot(&p, max_age, now, stats, live_snapshots);
                        } else {
                            inspect_active_file(&p, max_age, now, stats, live_blobs);
                        }
                    }
                }
            }
        } else if path.is_file() {
            inspect_active_file(&path, max_age, now, stats, live_blobs);
        }
    }
}

fn inspect_active_snapshot(
    path: &Path,
    max_age: Option<Duration>,
    now: SystemTime,
    stats: &mut GcStats,
    live: &mut Vec<(SystemTime, PathBuf)>,
) {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let age = now.duration_since(mtime).unwrap_or_default();

    if name.starts_with(".tmp.") {
        if age >= STALE_TMP_AGE && fs::remove_file(path).is_ok() {
            stats.removed_tmp += 1;
        }
        return;
    }
    if !name.ends_with(".snap") {
        return;
    }
    if meta.len() < SNAPSHOT_HEADER_LEN as u64 || !has_valid_magic(path) {
        if fs::remove_file(path).is_ok() {
            stats.removed_corrupt += 1;
        }
        return;
    }
    if let Some(limit) = max_age
        && age > limit
    {
        if fs::remove_file(path).is_ok() {
            stats.removed_expired += 1;
        }
        return;
    }
    live.push((mtime, path.to_path_buf()));
}

fn inspect_active_file(
    path: &Path,
    max_age: Option<Duration>,
    now: SystemTime,
    stats: &mut GcStats,
    live: &mut Vec<(SystemTime, PathBuf)>,
) {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let age = now.duration_since(mtime).unwrap_or_default();

    if name.starts_with(".tmp.") {
        if age >= STALE_TMP_AGE && fs::remove_file(path).is_ok() {
            stats.removed_tmp += 1;
        }
        return;
    }
    if !name.ends_with(".json") {
        return;
    }
    if meta.len() == 0 {
        if fs::remove_file(path).is_ok() {
            stats.removed_corrupt += 1;
        }
        return;
    }
    if let Some(limit) = max_age
        && age > limit
    {
        if fs::remove_file(path).is_ok() {
            stats.removed_expired += 1;
        }
        return;
    }
    live.push((mtime, path.to_path_buf()));
}

fn gc_stale_dir(dir: &Path, now: SystemTime, stats: &mut GcStats) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut remaining = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            gc_stale_dir(&path, now, stats);
            if path.exists() {
                remaining += 1;
            }
        } else if path.is_file() && !gc_stale_file(&path, now, stats) {
            remaining += 1;
        }
    }
    if remaining == 0 {
        let _ = fs::remove_dir(dir);
    }
}

/// 删除旧版本目录里的单个文件；返回是否已删掉（或已不存在）。
fn gc_stale_file(path: &Path, now: SystemTime, stats: &mut GcStats) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.starts_with(".tmp.") {
        let mtime = fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if now.duration_since(mtime).unwrap_or_default() >= STALE_TMP_AGE {
            if fs::remove_file(path).is_ok() {
                stats.removed_tmp += 1;
                return true;
            }
            return !path.exists();
        }
        return false;
    }
    if name.ends_with(".json") || name.ends_with(".snap") {
        if fs::remove_file(path).is_ok() {
            stats.removed_stale_version += 1;
            return true;
        }
        return !path.exists();
    }
    false
}

/// 写入新缓存后低成本抽检：先做进程内与 `.gc-stamp` 跨进程节流，仅在通过节流后才按需读策略并抽检
/// 旧版本目录、整树快照目录、分片条目数与少量样本的 `mtime`（不读盘解析 JSON）；必要时触发全目录清理。
pub(crate) fn maybe_gc_with(
    cache_dir: &Path,
    parser_version: u32,
    sample_blob: Option<&str>,
    load_policy: impl FnOnce() -> CachePolicy,
) {
    // 进程内先占位再检查，避免同进程多线程并发进入 GC。
    let key = (cache_dir.to_path_buf(), parser_version);
    let map = LAST_GC.get_or_init(|| Mutex::new(HashMap::new()));
    let now_inst = Instant::now();
    if let Ok(mut guard) = map.lock() {
        if let Some(prev) = guard.get(&key)
            && now_inst.duration_since(*prev) < GC_CHECK_INTERVAL
        {
            return;
        }
        guard.insert(key, now_inst);
    }

    // 跨进程节流：短命 CLI 每次只 stat 一次 `.gc-stamp`。
    let now = SystemTime::now();
    let stamp = cache_dir.join(GC_STAMP_FILE);
    if let Ok(meta) = fs::metadata(&stamp)
        && let Ok(mtime) = meta.modified()
        && now.duration_since(mtime).unwrap_or_default() < GC_CHECK_INTERVAL
    {
        return;
    }
    touch_stamp(&stamp, now);

    let policy = load_policy();
    let shard_dirty = sample_blob
        .filter(|b| b.len() >= 2 && b.is_ascii())
        .is_some_and(|b| shard_needs_gc(cache_dir, parser_version, &b[..2], now, policy));
    let need_gc = has_stale_version_dir(cache_dir, parser_version)
        || trees_needs_gc(cache_dir, parser_version, now, policy)
        || shard_dirty;
    if need_gc {
        let _ = gc_with_policy(cache_dir, parser_version, policy);
    }
}

#[cfg(test)]
pub(super) fn maybe_gc(cache_dir: &Path, parser_version: u32, sample_blob: &str) {
    maybe_gc_with(
        cache_dir,
        parser_version,
        Some(sample_blob),
        CachePolicy::default,
    );
}

pub(super) fn touch_stamp(stamp: &Path, now: SystemTime) {
    if let Some(parent) = stamp.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(f) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(stamp)
    {
        let _ = f.set_modified(now);
    }
}

fn has_stale_version_dir(cache_dir: &Path, parser_version: u32) -> bool {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == GC_STAMP_FILE {
            continue;
        }
        let p = entry.path();
        if p.is_dir() {
            match parse_version_dir(&name) {
                Some(v) if v < parser_version => return true,
                Some(_) => continue, // 当前或更高版本目录
                None if is_legacy_shard_dir(&name) => return true,
                None => continue,
            }
        }
        if name.ends_with(".json") {
            return true;
        }
    }
    false
}

fn trees_needs_gc(
    cache_dir: &Path,
    parser_version: u32,
    now: SystemTime,
    policy: CachePolicy,
) -> bool {
    let dir = version_dir(cache_dir, parser_version).join(TREES_SUBDIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    let mut count = 0usize;
    let mut sampled = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".snap") {
            continue;
        }
        count += 1;
        if let Some(cap) = policy.max_snapshots
            && count > cap
        {
            return true;
        }
        if let Some(max_age) = policy.max_age
            && sampled < SAMPLE_MTIME_LIMIT
        {
            sampled += 1;
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
                && now.duration_since(mtime).unwrap_or_default() > max_age
            {
                return true;
            }
        }
    }
    false
}

fn shard_needs_gc(
    cache_dir: &Path,
    parser_version: u32,
    shard_name: &str,
    now: SystemTime,
    policy: CachePolicy,
) -> bool {
    let shard = version_dir(cache_dir, parser_version).join(shard_name);
    let Ok(entries) = fs::read_dir(&shard) else {
        return false;
    };
    let shard_cap = policy.max_entries.map(|m| (m / 128).max(1));
    let mut count = 0usize;
    let mut sampled = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".json") {
            continue;
        }
        count += 1;
        if let Some(cap) = shard_cap
            && count > cap
        {
            return true;
        }
        if let Some(max_age) = policy.max_age
            && sampled < SAMPLE_MTIME_LIMIT
        {
            sampled += 1;
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
                && now.duration_since(mtime).unwrap_or_default() > max_age
            {
                return true;
            }
        }
    }
    false
}
