//! 按文件内容缓存：键是 `(blob, lang, parser_version)`，存在 `<AIGIT_DIR>/graph/`。
//!
//! 按 blob 号前两位分目录（类似 `.git/objects/ab/cdef...`），先写同目录临时文件再改名。
//! 截断、损坏、字段对不上、解析器版本不匹配的缓存都当成没算过，交回调用方重算并覆盖。

use crate::Result;
use crate::model::{Def, FileStatus, Lang, Ref, UnknownReason};
use crate::parse::FileAnalysis;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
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
/// 同一进程内两次自动 GC 之间的最小间隔。
const IN_PROCESS_GC_INTERVAL: Duration = Duration::from_secs(600);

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

#[derive(Deserialize)]
struct CacheHeader {
    parser_version: u32,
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

/// 某条缓存记录对应的磁盘路径：`<cache_dir>/<blob[0..2]>/<blob[2..]>.<lang>.json`。
pub fn entry_path(cache_dir: &Path, blob: &str, lang: Lang) -> PathBuf {
    let ext = lang.as_str();
    if blob.len() >= 3 && blob.is_ascii() {
        cache_dir
            .join(&blob[..2])
            .join(format!("{}.{ext}.json", &blob[2..]))
    } else {
        cache_dir.join(format!("{blob}.{ext}.json"))
    }
}

/// 读缓存；不存在、读不出、截断、损坏、blob/语言/解析器版本对不上时一律返回 `None`。
pub fn read(cache_dir: &Path, blob: &str, lang: Lang, parser_version: u32) -> Option<FileAnalysis> {
    let path = entry_path(cache_dir, blob, lang);
    let bytes = fs::read(path).ok()?;
    let entry: CacheEntry = serde_json::from_slice(&bytes).ok()?;
    if entry.parser_version != parser_version || entry.blob != blob || entry.lang != lang {
        return None;
    }
    if entry.status == FileStatus::Unknown && entry.reason.is_none() {
        return None;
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
    let dst = entry_path(cache_dir, blob, lang);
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

    if let Err(e) = fs::write(&tmp, &bytes) {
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

/// 清理过期、旧 `parser_version`、损坏以及超过上限的缓存文件（不写额外元数据文件）。
pub fn gc(cache_dir: &Path, parser_version: u32, max_age: Duration, max_entries: usize) -> GcStats {
    let mut stats = GcStats::default();
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return stats;
    };
    let now = SystemTime::now();
    let mut live: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut dirs_to_check: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            dirs_to_check.push(path);
        } else {
            inspect_cache_file(&path, parser_version, max_age, now, &mut stats, &mut live);
        }
    }
    for dir in dirs_to_check {
        if let Ok(sub) = fs::read_dir(&dir) {
            let mut remaining = 0usize;
            for entry in sub.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let before_live = live.len();
                    inspect_cache_file(&path, parser_version, max_age, now, &mut stats, &mut live);
                    if live.len() > before_live {
                        remaining += 1;
                    }
                } else {
                    remaining += 1;
                }
            }
            if remaining == 0 {
                let _ = fs::remove_dir(&dir);
            }
        }
    }

    if live.len() > max_entries {
        live.sort_by_key(|(mtime, _)| *mtime);
        let drop_n = live.len() - max_entries;
        for (_, path) in live.drain(..drop_n) {
            if fs::remove_file(&path).is_ok() {
                stats.removed_overflow += 1;
                if let Some(parent) = path.parent()
                    && parent != cache_dir
                {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
    }
    stats.kept = live.len();
    stats
}

fn inspect_cache_file(
    path: &Path,
    parser_version: u32,
    max_age: Duration,
    now: SystemTime,
    stats: &mut GcStats,
    live: &mut Vec<(SystemTime, PathBuf)>,
) {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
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
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let Ok(header) = serde_json::from_slice::<CacheHeader>(&bytes) else {
        if fs::remove_file(path).is_ok() {
            stats.removed_corrupt += 1;
        }
        return;
    };
    if header.parser_version != parser_version {
        if fs::remove_file(path).is_ok() {
            stats.removed_stale_version += 1;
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

/// 写入新缓存后低成本抽检对应分片目录：发现旧版本/过期/超量时触发全目录清理。
pub(crate) fn maybe_gc(cache_dir: &Path, parser_version: u32, sample_blob: &str) {
    if sample_blob.len() < 2 || !sample_blob.is_ascii() {
        return;
    }
    let key = (cache_dir.to_path_buf(), parser_version);
    let map = LAST_GC.get_or_init(|| Mutex::new(HashMap::new()));
    let now_inst = Instant::now();
    if let Ok(guard) = map.lock()
        && let Some(prev) = guard.get(&key)
        && now_inst.duration_since(*prev) < IN_PROCESS_GC_INTERVAL
    {
        return;
    }
    let shard = cache_dir.join(&sample_blob[..2]);
    let Ok(entries) = fs::read_dir(&shard) else {
        return;
    };
    let now = SystemTime::now();
    let shard_cap = (DEFAULT_MAX_ENTRIES / 128).max(64);
    let mut count = 0usize;
    let mut need_gc = false;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.ends_with(".json") {
            continue;
        }
        count += 1;
        if count > shard_cap {
            need_gc = true;
            break;
        }
        if let Ok(meta) = fs::metadata(&p)
            && let Ok(mtime) = meta.modified()
            && now.duration_since(mtime).unwrap_or_default() > DEFAULT_MAX_AGE
        {
            need_gc = true;
            break;
        }
        if let Ok(bytes) = fs::read(&p)
            && serde_json::from_slice::<CacheHeader>(&bytes)
                .is_ok_and(|h| h.parser_version != parser_version)
        {
            need_gc = true;
            break;
        }
    }
    if let Ok(mut guard) = map.lock() {
        guard.insert(key, now_inst);
    }
    if need_gc {
        let _ = gc(
            cache_dir,
            parser_version,
            DEFAULT_MAX_AGE,
            DEFAULT_MAX_ENTRIES,
        );
    }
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
        let p = entry_path(&dir, blob, Lang::Rust);
        let full = fs::read(&p).unwrap();
        fs::write(&p, &full[..full.len() / 2]).unwrap();
        assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

        // Corrupted JSON returns None.
        fs::write(&p, b"{not valid json").unwrap();
        assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gc_removes_stale_versions_corrupt_and_overflow() {
        let dir =
            std::env::temp_dir().join(format!("aigit-graph-cache-gc-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sample = sample_analysis();

        let b1 = "1111111111111111111111111111111111111111";
        let b2 = "2222222222222222222222222222222222222222";
        let b3 = "3333333333333333333333333333333333333333";
        let b4 = "4444444444444444444444444444444444444444";
        write(&dir, b1, Lang::Rust, 1, &sample).unwrap(); // stale version
        write(&dir, b2, Lang::Rust, 2, &sample).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        write(&dir, b3, Lang::Rust, 2, &sample).unwrap();
        let corrupt = entry_path(&dir, b4, Lang::Rust);
        fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
        fs::write(&corrupt, b"{broken").unwrap();

        let stats = gc(&dir, 2, Duration::from_secs(3600), 1);
        assert_eq!(stats.removed_stale_version, 1, "{stats:?}");
        assert_eq!(stats.removed_corrupt, 1, "{stats:?}");
        assert_eq!(stats.removed_overflow, 1, "{stats:?}");
        assert_eq!(stats.kept, 1, "{stats:?}");
        assert!(read(&dir, b3, Lang::Rust, 2).is_some());
        assert!(read(&dir, b1, Lang::Rust, 1).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
