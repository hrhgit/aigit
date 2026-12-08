//! 按 git 树对象号缓存整张依赖图快照：`<cache_dir>/v<N>/trees/<tree_oid>.snap`。
//!
//! 读盘时经 `codec::decode_snapshot` 校验魔数、CRC32、解析器版本、树对象号与精确 EOF；
//! 坏文件顺手删掉并交回调用方重建。写盘先写同目录临时文件再原子改名，并发安全。

use super::codec::{SNAPSHOT_HEADER_LEN, SNAPSHOT_MAGIC, decode_snapshot, encode_snapshot};
use super::{MTIME_REFRESH_AGE, TMP_SEQ, version_dir, write_tmp_with_retry};
use crate::Result;
use crate::git::is_full_oid;
use crate::model::FileGraph;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

pub(crate) const TREES_SUBDIR: &str = "trees";

/// 某解析器版本存放整树快照的目录：`<cache_dir>/v<parser_version>/trees`。
pub fn trees_dir(cache_dir: &Path, parser_version: u32) -> PathBuf {
    version_dir(cache_dir, parser_version).join(TREES_SUBDIR)
}

/// 某棵树快照对应的磁盘路径；`tree_oid` 不是规范完整十六进制对象号时返回 `None`。
pub fn snapshot_path(cache_dir: &Path, tree_oid: &str, parser_version: u32) -> Option<PathBuf> {
    if !is_full_oid(tree_oid) {
        return None;
    }
    Some(trees_dir(cache_dir, parser_version).join(format!("{tree_oid}.snap")))
}

/// 读整树快照；不存在或校验失败时返回 `None`（文件存在但损坏时顺手删掉，免得下次再白读）。
/// 命中且超过 1 天未更新时刷新 `mtime`，避免活跃树的快照满 30 天突然过期。
pub fn read_snapshot(
    cache_dir: &Path,
    tree_oid: &str,
    parser_version: u32,
) -> Option<BTreeMap<String, Arc<FileGraph>>> {
    let path = snapshot_path(cache_dir, tree_oid, parser_version)?;
    let mut file = File::open(&path).ok()?;
    let mtime = file.metadata().and_then(|m| m.modified()).ok();
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return None;
    }
    drop(file);
    let Some(files) = decode_snapshot(&bytes, tree_oid, parser_version) else {
        let _ = fs::remove_file(&path);
        return None;
    };
    if let Some(m) = mtime {
        let now = SystemTime::now();
        if now.duration_since(m).unwrap_or_default() >= MTIME_REFRESH_AGE
            && let Ok(w) = OpenOptions::new().write(true).open(&path)
        {
            let _ = w.set_modified(now);
        }
    }
    Some(files)
}

/// 先写同目录临时文件再原子改名落盘；多进程同时建同一棵树不会互相损坏。
pub fn write_snapshot(
    cache_dir: &Path,
    tree_oid: &str,
    parser_version: u32,
    files: &BTreeMap<String, Arc<FileGraph>>,
) -> Result<()> {
    let Some(dst) = snapshot_path(cache_dir, tree_oid, parser_version) else {
        return Ok(());
    };
    let parent = dst.parent().unwrap_or(cache_dir);
    fs::create_dir_all(parent)?;

    let bytes = encode_snapshot(tree_oid, parser_version, files);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp.{tree_oid}.{}.{seq}", std::process::id()));

    if let Err(e) = write_tmp_with_retry(parent, &tmp, &bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        if read_snapshot(cache_dir, tree_oid, parser_version).is_some() {
            return Ok(());
        }
        return Err(e.into());
    }
    Ok(())
}

/// 列出当前解析器版本下最近更新的若干快照树对象号（按 `mtime` 降序），供增量建图挑选基准快照。
pub fn recent_snapshot_trees(cache_dir: &Path, parser_version: u32, limit: usize) -> Vec<String> {
    let dir = trees_dir(cache_dir, parser_version);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items: Vec<(SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".snap") else {
            continue;
        };
        if !is_full_oid(stem) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() < SNAPSHOT_HEADER_LEN as u64 {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        items.push((mtime, stem.to_string()));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    items.into_iter().take(limit).map(|(_, oid)| oid).collect()
}

/// 快速检查磁盘快照文件头魔数（给 GC 清理明显损坏/截断文件用，不解码全文）。
pub(crate) fn has_valid_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).is_ok() && &magic == SNAPSHOT_MAGIC
}
