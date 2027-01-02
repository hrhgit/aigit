//! Managed global bundle verification & self-upgrade via sibling digest markers.

use aigit_plugin_kit::{fsutil, owned};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

const MANAGED_FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleState {
    Absent,
    Current,
    Outdated,
    Modified(String),
}

#[derive(Serialize, Deserialize)]
struct ManagedMarker {
    format: u32,
    files: BTreeMap<String, String>,
}

fn load_marker(path: &Path) -> Option<BTreeMap<String, String>> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let m: ManagedMarker = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (m.format == MANAGED_FORMAT).then_some(m.files)
}

fn tree_matches_marker(
    actual: &BTreeMap<String, Vec<u8>>,
    recorded: &BTreeMap<String, String>,
) -> bool {
    actual.len() == recorded.len()
        && recorded.iter().all(|(rel, digest)| {
            actual
                .get(rel)
                .is_some_and(|b| owned::bytes_digest(b) == *digest)
        })
}

/// Read every regular file under `root` without following symlinks.
pub fn read_bundle_tree(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        let rd = fs::read_dir(&dir).map_err(|e| format!("读取 {} 失败：{e}", dir.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("读取 {} 失败：{e}", dir.display()))?;
            let name = entry
                .file_name()
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("目录 {} 含非 UTF-8 文件名，保留原目录", dir.display()))?;
            let child = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("检查 {} 失败：{e}", path.display()))?;
            if meta.file_type().is_dir() {
                stack.push(child);
            } else if meta.file_type().is_file() {
                let bytes =
                    fs::read(&path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
                out.insert(child, bytes);
            } else {
                return Err(format!(
                    "{} 含符号链接或非常规文件，保留原目录",
                    path.display()
                ));
            }
        }
    }
    Ok(out)
}

/// Inspect a generated global bundle directory against expected files and its sibling digest marker.
pub fn inspect_bundle(
    dir: &Path,
    marker: &Path,
    expected: &[(&str, &[u8])],
    unmarked_ok: impl Fn(&BTreeMap<String, Vec<u8>>) -> bool,
) -> Result<BundleState, String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BundleState::Absent),
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return Err(format!("目录含软链接或异常，保留 {}", dir.display())),
    }
    let actual = read_bundle_tree(dir)?;
    let exact = actual.len() == expected.len()
        && expected
            .iter()
            .all(|(rel, bytes)| actual.get(*rel).is_some_and(|v| v == bytes));
    if exact {
        return Ok(BundleState::Current);
    }
    if let Some(recorded) = load_marker(marker) {
        return if tree_matches_marker(&actual, &recorded) {
            Ok(BundleState::Outdated)
        } else {
            Ok(BundleState::Modified(format!(
                "目录 {} 中文件已修改或含额外文件，保留原目录",
                dir.display()
            )))
        };
    }
    if actual.len() == expected.len()
        && expected.iter().all(|(rel, _)| actual.contains_key(*rel))
        && unmarked_ok(&actual)
    {
        return Ok(BundleState::Outdated);
    }
    Ok(BundleState::Modified(format!(
        "目录 {} 含来源不明、已修改或额外文件，保留原目录",
        dir.display()
    )))
}

pub fn dir_matches_marker(dir: &Path, marker: &Path) -> Result<bool, String> {
    let Some(recorded) = load_marker(marker) else {
        return Ok(false);
    };
    Ok(tree_matches_marker(&read_bundle_tree(dir)?, &recorded))
}

pub fn write_marker(marker: &Path, files: &[(&str, &[u8])]) -> Result<(), String> {
    let digests: BTreeMap<String, String> = files
        .iter()
        .map(|(rel, bytes)| ((*rel).to_string(), owned::bytes_digest(bytes)))
        .collect();
    let payload = serde_json::to_vec(&ManagedMarker {
        format: MANAGED_FORMAT,
        files: digests,
    })
    .map_err(|e| e.to_string())?;
    fsutil::write_atomic(marker, &payload, true, false)
        .map_err(|e| format!("写入标记 {} 失败：{e}", marker.display()))
}

pub fn remove_marker(marker: &Path) {
    let _ = fs::remove_file(marker);
}

pub fn write_bundle(dir: &Path, marker: &Path, files: &[(&str, &[u8])]) -> Result<(), String> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    }
    let stage = fsutil::temp_path(dir);
    let fill = (|| -> io::Result<()> {
        fs::create_dir(&stage)?;
        for (rel, bytes) in files {
            let path = stage.join(rel);
            if let Some(p) = path.parent() {
                fs::create_dir_all(p)?;
            }
            fs::File::create_new(path)?.write_all(bytes)?;
        }
        Ok(())
    })();
    if let Err(e) = fill {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("准备 {} 失败：{e}", dir.display()));
    }
    let backup = dir
        .symlink_metadata()
        .is_ok()
        .then(|| fsutil::temp_path(dir));
    if let Some(old) = &backup
        && let Err(e) = fs::rename(dir, old)
    {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("替换 {} 失败：{e}", dir.display()));
    }
    if let Err(e) = fs::rename(&stage, dir) {
        let _ = fs::remove_dir_all(&stage);
        if let Some(old) = &backup {
            let _ = fs::rename(old, dir);
        }
        return Err(format!("写入 {} 失败：{e}", dir.display()));
    }
    if let Some(old) = backup {
        let _ = fs::remove_dir_all(old);
    }
    write_marker(marker, files)
}

pub fn remove_bundle(dir: &Path, marker: &Path) -> Result<(), String> {
    if fs::symlink_metadata(dir).is_ok() {
        let tmp = fsutil::temp_path(dir);
        fs::rename(dir, &tmp).map_err(|e| format!("移除 {} 失败：{e}", dir.display()))?;
        fs::remove_dir_all(&tmp).map_err(|e| format!("清理 {} 失败：{e}", tmp.display()))?;
    }
    remove_marker(marker);
    Ok(())
}
