//! 按文件内容缓存：键是 `(blob, lang, parser_version)`，存在 `<AIGIT_DIR>/graph/v<N>/`。
//!
//! 按解析器版本分子目录，再按 blob 号前两位分片（类似 `.git/objects/ab/cdef...`），先写同目录临时
//! 文件再改名。截断、损坏、字段对不上、解析器版本不匹配的缓存都当成没算过，交回调用方重算并覆盖。

use crate::Result;
use crate::model::{Def, FileStatus, Lang, Ref, UnknownReason};
use crate::parse::FileAnalysis;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static LAST_GC: OnceLock<Mutex<HashMap<(PathBuf, u32), Instant>>> = OnceLock::new();

/// 默认缓存保留时间（30 天）。
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(30 * 86_400);
/// 默认缓存最多保留的条目数。
pub const DEFAULT_MAX_ENTRIES: usize = 50_000;
/// 残留临时文件清理阈值（避免误删正在并发写入的临时文件）。
const STALE_TMP_AGE: Duration = Duration::from_secs(3600);
/// 跨进程与进程内自动 GC 抽检的最小间隔（10 分钟）。
const GC_CHECK_INTERVAL: Duration = Duration::from_secs(600);
/// 读命中时超过这个间隔才刷新文件 `mtime`（避免热读频繁写元数据，同时避免活跃文件满 30 天集体过期）。
const MTIME_REFRESH_AGE: Duration = Duration::from_secs(86_400);
/// 抽检单个分片时最多检查 `mtime` 的文件数。
const SAMPLE_MTIME_LIMIT: usize = 16;
/// 跨进程节流戳文件名。
const GC_STAMP_FILE: &str = ".gc-stamp";

/// 缓存清理统计。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcStats {
    pub removed_stale_version: usize,
    pub removed_expired: usize,
    pub removed_overflow: usize,
    pub removed_corrupt: usize,
    pub removed_tmp: usize,
    pub kept: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    parser_version: u32,
    blob: String,
    lang: Lang,
    status: FileStatus,
    reason: Option<UnknownReason>,
    defs: Vec<Def>,
    refs: Vec<Ref>,
}

/// 指定解析器版本对应的子目录：`<cache_dir>/v<parser_version>`。
pub fn version_dir(cache_dir: &Path, parser_version: u32) -> PathBuf {
    cache_dir.join(format!("v{parser_version}"))
}

/// 某条缓存记录对应的磁盘路径：`<cache_dir>/v<parser_version>/<blob[0..2]>/<blob[2..]>.<lang>.json`。
pub fn entry_path(cache_dir: &Path, blob: &str, lang: Lang, parser_version: u32) -> PathBuf {
    let base = version_dir(cache_dir, parser_version);
    let ext = lang.as_str();
    if blob.len() >= 3 && blob.is_ascii() {
        base.join(&blob[..2])
            .join(format!("{}.{ext}.json", &blob[2..]))
    } else {
        base.join(format!("{blob}.{ext}.json"))
    }
}

/// 读缓存；不存在、读不出、截断、损坏、blob/语言/解析器版本对不上时一律返回 `None`。
/// 命中且文件较旧（超过 1 天）时顺带刷新 `mtime`，避免活跃文件在满 30 天时集体过期。
pub fn read(cache_dir: &Path, blob: &str, lang: Lang, parser_version: u32) -> Option<FileAnalysis> {
    let path = entry_path(cache_dir, blob, lang, parser_version);
    let mut file = File::open(&path).ok()?;
    let mtime = file.metadata().and_then(|m| m.modified()).ok();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let entry: CacheEntry = serde_json::from_slice(&bytes).ok()?;
    if entry.parser_version != parser_version || entry.blob != blob || entry.lang != lang {
        return None;
    }
    if entry.status == FileStatus::Unknown && entry.reason.is_none() {
        return None;
    }
    drop(file);
    if let Some(m) = mtime {
        let now = SystemTime::now();
        if now.duration_since(m).unwrap_or_default() >= MTIME_REFRESH_AGE
            && let Ok(w) = OpenOptions::new().write(true).open(&path)
        {
            let _ = w.set_modified(now);
        }
    }
    Some(FileAnalysis {
        status: entry.status,
        reason: entry.reason,
        defs: entry.defs,
        refs: entry.refs,
    })
}

/// 先写同目录临时文件再改名落盘；多进程同时写同一个键不会互相损坏。
pub fn write(
    cache_dir: &Path,
    blob: &str,
    lang: Lang,
    parser_version: u32,
    analysis: &FileAnalysis,
) -> Result<()> {
    let dst = entry_path(cache_dir, blob, lang, parser_version);
    let parent = dst.parent().unwrap_or(cache_dir);
    fs::create_dir_all(parent)?;

    let entry = CacheEntry {
        parser_version,
        blob: blob.to_string(),
        lang,
        status: analysis.status,
        reason: analysis.reason,
        defs: analysis.defs.clone(),
        refs: analysis.refs.clone(),
    };
    let bytes = serde_json::to_vec(&entry)?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tail = if blob.len() >= 3 && blob.is_ascii() {
        &blob[2..]
    } else {
        blob
    };
    let tmp = parent.join(format!(
        ".tmp.{tail}.{}.{}.{seq}",
        lang.as_str(),
        std::process::id()
    ));

    // 若并发 GC 或外部清理在 create_dir_all 之后移走了父目录，遇 NotFound 重建一次再写。
    if let Err(e) = write_tmp_with_retry(parent, &tmp, &bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        // 并发写入时（尤其是 Windows 上）可能另一方刚把相同内容改名到位。
        if read(cache_dir, blob, lang, parser_version).is_some() {
            return Ok(());
        }
        return Err(e.into());
    }
    Ok(())
}

fn write_tmp_with_retry(parent: &Path, tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match fs::write(tmp, bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent)?;
            fs::write(tmp, bytes)
        }
        Err(e) => Err(e),
    }
}

/// 清理旧 `parser_version`、过期、空/截断损坏以及超过上限的缓存文件；
/// 按 `v<N>/` 目录隔离版本，不再读盘解析 JSON，也不删除当前版本的分片目录（避免与并发写竞争）。
pub fn gc(cache_dir: &Path, parser_version: u32, max_age: Duration, max_entries: usize) -> GcStats {
    let mut stats = GcStats::default();
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return stats;
    };
    let now = SystemTime::now();
    let active_name = format!("v{parser_version}");
    let mut live: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == GC_STAMP_FILE {
            continue;
        }
        if path.is_dir() {
            if name_str == active_name {
                gc_active_version_dir(&path, max_age, now, &mut stats, &mut live);
            } else {
                // 清理旧版本 `v<M>` 目录，以及过渡期 v2 及之前平铺在 `<cache_dir>/<ab>/` 下的旧分片目录
                // （删除条件：确认不再存在 v2 平铺缓存时仍可保留此通用旧目录清理逻辑）。
                gc_stale_dir(&path, now, &mut stats);
            }
        } else if path.is_file() {
            // 过渡期旧版平铺短 blob 缓存文件或残留临时文件。
            gc_stale_file(&path, now, &mut stats);
        }
    }

    if live.len() > max_entries {
        live.sort_by_key(|(mtime, _)| *mtime);
        let drop_n = live.len() - max_entries;
        for (_, path) in live.drain(..drop_n) {
            if fs::remove_file(&path).is_ok() {
                stats.removed_overflow += 1;
            }
        }
    }
    stats.kept = live.len();
    stats
}

fn gc_active_version_dir(
    ver_dir: &Path,
    max_age: Duration,
    now: SystemTime,
    stats: &mut GcStats,
    live: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(ver_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // 保留 256 个两位十六进制分片目录（类似 `.git/objects/??`），绝不 rmdir，防止并发 write 报 ENOENT。
            if let Ok(sub) = fs::read_dir(&path) {
                for item in sub.flatten() {
                    let p = item.path();
                    if p.is_file() {
                        inspect_active_file(&p, max_age, now, stats, live);
                    }
                }
            }
        } else if path.is_file() {
            inspect_active_file(&path, max_age, now, stats, live);
        }
    }
}

fn inspect_active_file(
    path: &Path,
    max_age: Duration,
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
    if age > max_age {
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
    if name.ends_with(".json") {
        if fs::remove_file(path).is_ok() {
            stats.removed_stale_version += 1;
            return true;
        }
        return !path.exists();
    }
    false
}

/// 写入新缓存后低成本抽检：先做进程内与 `.gc-stamp` 跨进程节流，仅检查旧版本目录、分片条目数与少量样本的 `mtime`，
/// 不读盘解析任何 JSON；必要时触发全目录清理。
pub(crate) fn maybe_gc(cache_dir: &Path, parser_version: u32, sample_blob: &str) {
    if sample_blob.len() < 2 || !sample_blob.is_ascii() {
        return;
    }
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

    let need_gc = has_stale_version_dir(cache_dir, parser_version)
        || shard_needs_gc(cache_dir, parser_version, &sample_blob[..2], now);
    if need_gc {
        let _ = gc(
            cache_dir,
            parser_version,
            DEFAULT_MAX_AGE,
            DEFAULT_MAX_ENTRIES,
        );
    }
}

fn touch_stamp(stamp: &Path, now: SystemTime) {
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
    let active = format!("v{parser_version}");
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == GC_STAMP_FILE || name == active {
            continue;
        }
        let p = entry.path();
        if p.is_dir() || name.ends_with(".json") {
            return true;
        }
    }
    false
}

fn shard_needs_gc(
    cache_dir: &Path,
    parser_version: u32,
    shard_name: &str,
    now: SystemTime,
) -> bool {
    let shard = version_dir(cache_dir, parser_version).join(shard_name);
    let Ok(entries) = fs::read_dir(&shard) else {
        return false;
    };
    let shard_cap = (DEFAULT_MAX_ENTRIES / 128).max(64);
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
        if count > shard_cap {
            return true;
        }
        if sampled < SAMPLE_MTIME_LIMIT {
            sampled += 1;
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
                && now.duration_since(mtime).unwrap_or_default() > DEFAULT_MAX_AGE
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Def, DefKind, Ref, RefKind};

    fn sample_analysis() -> FileAnalysis {
        FileAnalysis {
            status: FileStatus::Ok,
            reason: None,
            defs: vec![Def {
                name: "foo".into(),
                kind: DefKind::Fn,
                line: 1,
                signature: "pub fn foo()".into(),
                container: None,
            }],
            refs: vec![Ref {
                name: "bar".into(),
                kind: RefKind::Call,
                lines: vec![2],
            }],
        }
    }

    #[test]
    fn cache_roundtrip_and_invalidation() {
        let dir = std::env::temp_dir().join(format!("aigit-graph-cache-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let blob = "0123456789abcdef0123456789abcdef01234567";
        let sample = sample_analysis();

        write(&dir, blob, Lang::Rust, 1, &sample).unwrap();
        assert_eq!(read(&dir, blob, Lang::Rust, 1), Some(sample.clone()));
        assert_eq!(read(&dir, blob, Lang::Rust, 2), None);
        assert_eq!(read(&dir, blob, Lang::Python, 1), None);

        // Truncated cache file returns None.
        let p = entry_path(&dir, blob, Lang::Rust, 1);
        let full = fs::read(&p).unwrap();
        fs::write(&p, &full[..full.len() / 2]).unwrap();
        assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

        // Corrupted JSON returns None.
        fs::write(&p, b"{not valid json").unwrap();
        assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gc_removes_stale_versions_legacy_layout_empty_and_overflow_while_keeping_shards() {
        let dir =
            std::env::temp_dir().join(format!("aigit-graph-cache-gc-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sample = sample_analysis();

        let b1 = "1111111111111111111111111111111111111111";
        let b2 = "2222222222222222222222222222222222222222";
        let b3 = "3333333333333333333333333333333333333333";
        let b4 = "4444444444444444444444444444444444444444";
        write(&dir, b1, Lang::Rust, 1, &sample).unwrap(); // stale version dir v1
        // 模拟旧版平铺缓存（v2 及以前），同样应被清理。
        let legacy = dir.join("aa").join("bb.rust.json");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, b"{}").unwrap();

        write(&dir, b2, Lang::Rust, 2, &sample).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        write(&dir, b3, Lang::Rust, 2, &sample).unwrap();
        // 0 字节损坏缓存文件。
        let empty_corrupt = entry_path(&dir, b4, Lang::Rust, 2);
        fs::create_dir_all(empty_corrupt.parent().unwrap()).unwrap();
        fs::write(&empty_corrupt, b"").unwrap();

        let stats = gc(&dir, 2, Duration::from_secs(3600), 1);
        assert_eq!(stats.removed_stale_version, 2, "{stats:?}");
        assert_eq!(stats.removed_corrupt, 1, "{stats:?}");
        assert_eq!(stats.removed_overflow, 1, "{stats:?}");
        assert_eq!(stats.kept, 1, "{stats:?}");
        assert!(read(&dir, b3, Lang::Rust, 2).is_some());
        assert!(read(&dir, b1, Lang::Rust, 1).is_none());
        assert!(!version_dir(&dir, 1).exists());
        assert!(!dir.join("aa").exists());
        // 当前版本已清空的分片目录必须保留，不与并发 write 竞争 ENOENT。
        assert!(
            version_dir(&dir, 2).join("22").is_dir(),
            "active shard dir should be kept"
        );
        assert!(
            version_dir(&dir, 2).join("44").is_dir(),
            "active shard dir should be kept"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_refreshes_old_mtime_to_prevent_expiry_cliff() {
        let dir =
            std::env::temp_dir().join(format!("aigit-graph-cache-mtime-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let blob = "abcdef0123456789abcdef0123456789abcdef01";
        let sample = sample_analysis();
        write(&dir, blob, Lang::Rust, 3, &sample).unwrap();

        let path = entry_path(&dir, blob, Lang::Rust, 3);
        let old_time = SystemTime::now() - Duration::from_secs(3 * 86_400);
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        assert_eq!(read(&dir, blob, Lang::Rust, 3), Some(sample));
        let updated = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(
            SystemTime::now()
                .duration_since(updated)
                .unwrap_or_default()
                < Duration::from_secs(60),
            "reading an old entry must refresh mtime"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_retries_when_parent_dir_removed_and_maybe_gc_respects_stamp() {
        let dir =
            std::env::temp_dir().join(format!("aigit-graph-cache-stamp-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let blob = "deadbeef0123456789abcdef0123456789abcdef";
        let sample = sample_analysis();

        // 验证 write_tmp_with_retry 在父目录不存在时会自动重建并写入成功。
        let missing_parent = dir.join("v3").join("de");
        let tmp = missing_parent.join(".tmp.test");
        write_tmp_with_retry(&missing_parent, &tmp, b"ok").unwrap();
        assert_eq!(fs::read(&tmp).unwrap(), b"ok");
        let _ = fs::remove_file(&tmp);

        // 放入一个旧版本 v1 文件，但写入新鲜的 `.gc-stamp`：短命进程（或新 key）应受跨进程戳节流，不触发 GC。
        write(&dir, blob, Lang::Rust, 1, &sample).unwrap();
        let stamp = dir.join(GC_STAMP_FILE);
        touch_stamp(&stamp, SystemTime::now());
        maybe_gc(&dir, 3, blob);
        assert!(
            version_dir(&dir, 1).exists(),
            "fresh .gc-stamp must throttle cross-process GC"
        );

        // 把 `.gc-stamp` 改回过期并清掉进程内记录后，maybe_gc 应检测到 v1 目录并触发 GC 清理。
        let expired = SystemTime::now() - GC_CHECK_INTERVAL - Duration::from_secs(60);
        touch_stamp(&stamp, expired);
        if let Some(m) = LAST_GC.get()
            && let Ok(mut g) = m.lock()
        {
            g.remove(&(dir.clone(), 3));
        }
        maybe_gc(&dir, 3, blob);
        assert!(
            !version_dir(&dir, 1).exists(),
            "expired .gc-stamp must allow GC to clean stale v1 dir"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
