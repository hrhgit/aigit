//! 缓存：按解析器版本隔离在 `<AIGIT_DIR>/graph/v<N>/`。
//!
//! 两层互补：
//! - 整树快照（`v<N>/trees/<tree_oid>.snap`）：紧凑二进制带 CRC32，`Graph::build` 命中时一次顺序读，
//!   未命中时从最近快照按 `git diff-tree` 增量更新再落盘；全量冷建图只落这一份快照，不再铺几万个小文件。
//! - 增量单文件缓存（`v<N>/<ab>/<rest>.<lang>.json`）：只存 `Graph::update` 与增量建图碰到的少量变动 blob，
//!   供重复的在途改动检查复用解析结果而不反复写整树快照。
//!
//! 截断、损坏、字段对不上或解析器版本不匹配的缓存一律当成未命中，交回调用方重算并覆盖。

mod codec;
mod gc;
mod snapshot;
#[cfg(test)]
mod tests;

pub(crate) use gc::maybe_gc_with;
pub use gc::{
    CachePolicy, DEFAULT_MAX_AGE, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_SNAPSHOTS, GcStats, gc,
    gc_with_policy,
};
pub use snapshot::{
    read_snapshot, recent_snapshot_trees, snapshot_path, trees_dir, write_snapshot,
};

use crate::Result;
use crate::model::{Def, FileStatus, Lang, Ref, UnknownReason};
use crate::parse::FileAnalysis;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

pub(super) static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
/// 读命中时超过这个间隔才刷新文件 `mtime`（避免热读频繁写元数据，同时避免活跃文件满 30 天集体过期）。
pub(super) const MTIME_REFRESH_AGE: Duration = Duration::from_secs(86_400);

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

/// 快速检查当前解析器版本目录下是否存在任何单文件 blob 分片目录或缓存文件，
/// 让全量冷建图在空缓存时跳过成千上万次无效 `open()`。
pub(crate) fn has_blob_entries(cache_dir: &Path, parser_version: u32) -> bool {
    let Ok(entries) = fs::read_dir(version_dir(cache_dir, parser_version)) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == snapshot::TREES_SUBDIR || name.starts_with(".tmp.") {
            continue;
        }
        return true;
    }
    false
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

pub(super) fn write_tmp_with_retry(parent: &Path, tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match fs::write(tmp, bytes) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent)?;
            fs::write(tmp, bytes)
        }
        Err(e) => Err(e),
    }
}
