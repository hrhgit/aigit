//! 按文件内容缓存：键是 `(blob, lang, parser_version)`，存在 `<AIGIT_DIR>/graph/`。
//!
//! 按 blob 号前两位分目录（类似 `.git/objects/ab/cdef...`），先写同目录临时文件再改名。
//! 截断、损坏、字段对不上、解析器版本不匹配的缓存都当成没算过，交回调用方重算并覆盖。

use crate::Result;
use crate::model::{Def, FileStatus, Lang, Ref, UnknownReason};
use crate::parse::FileAnalysis;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
}
