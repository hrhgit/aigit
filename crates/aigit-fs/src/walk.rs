//! Single-volume traversal. Strict validation and best-effort reporting
//! have different error contracts and metadata requirements.
use crate::file_disk_info;
use std::fs::{self, Metadata};
use std::path::Path;

/// 纯函数：判断子目录是否落在与根目录不同的文件系统上。
pub fn is_different_fs(root_fs: Option<u64>, entry_fs: Option<u64>) -> bool {
    matches!((root_fs, entry_fs), (Some(a), Some(b)) if a != b)
}

/// 严格检查目录树内是否有挂载点，无法读取时报告错误。普通文件不参与判断，软链接不跟随。
pub fn has_mount(root: &Path) -> std::io::Result<bool> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    let root_fs = file_disk_info(&meta).fs_id;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_dir() {
                return Err(std::io::ErrorKind::NotADirectory.into());
            }
            if is_different_fs(root_fs, file_disk_info(&meta).fs_id) {
                return Ok(true);
            }
            stack.push(entry.path());
        }
    }
    Ok(false)
}

/// Visit non-directories, including symlinks themselves. Callers have
/// already looked up the root and handle the root itself. Skip unreadable
/// paths for best-effort reports. Do not use this to authorize deletion.
pub fn visit_files(
    root: &Path,
    root_meta: &Metadata,
    skip: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(&Metadata),
) {
    let root_fs = file_disk_info(root_meta).fs_id;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if skip(&path) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if !is_different_fs(root_fs, file_disk_info(&meta).fs_id) {
                    stack.push(path);
                }
            } else {
                visit(&meta);
            }
        }
    }
}
