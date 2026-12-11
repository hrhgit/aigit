//! Worktree file scanning utilities: conflict-marker inspection, subtree listing,
//! and test-only concurrent edit hook.
use aigit_core::error::{Result, err};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Whether `path` still contains conflict markers.
/// - `NotFound` -> `Ok(false)` (the file was deleted)
/// - any other I/O error (`EACCES`, `ENOTCONN`, etc.) -> `Err` so callers never
///   clear `unresolved` while a file is temporarily unreadable.
pub(super) fn has_markers(path: &Path) -> Result<bool> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Ok(false);
    }
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return err(
                "worktree_missing",
                format!("无法读取冲突文件 {}：{e}（保留冲突状态）", path.display()),
            );
        }
    };
    let mut open = false;
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"<<<<<<< ") {
            open = true;
        } else if open && line.starts_with(b">>>>>>> ") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Test hook: imitate an editor saving a file at the worst moment.
pub(super) fn test_edit(root: &Path) {
    if let Ok(spec) = std::env::var("AIGIT_TEST_EDIT")
        && let Some((path, content)) = spec.split_once('=')
    {
        let _ = fs::write(root.join(path), content);
    }
}

/// Every file below a directory, as paths from `root`. A directory that is
/// a repository of its own (it has a `.git`) is not gone into: git does not
/// go into it either.
///
/// `odd`: what has a name that text cannot carry (bytes that are not UTF-8).
pub(super) fn files_below(
    root: &Path,
    dir: &str,
    found: &mut BTreeSet<String>,
    odd: &mut Vec<String>,
) {
    let here = root.join(dir);
    if fs::symlink_metadata(here.join(".git")).is_ok() {
        return;
    }
    let Ok(entries) = fs::read_dir(here) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            odd.push(format!("{dir}/{}", name.to_string_lossy()));
            continue;
        };
        let path = format!("{dir}/{name}");
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_below(root, &path, found, odd),
            Ok(_) => {
                found.insert(path);
            }
            Err(_) => {}
        }
    }
}
