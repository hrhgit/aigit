//! Move a plugin's incompatible files together during explicit repair.

use crate::{Error, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The caller holds the writer lock and has rechecked the format. Move the main
/// file last so an interrupted repair still blocks ordinary writers.
pub fn preserve_incompatible(root: &Path, main: &Path, sidecars: &[PathBuf]) -> Result<PathBuf> {
    let parent = root.join("incompatible");
    fs::create_dir_all(&parent)?;
    let name = main
        .file_name()
        .ok_or_else(|| Error::new("io", "缺少状态文件名"))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let dir = parent.join(format!("{}-{}", name.to_string_lossy(), stamp.as_nanos()));
    fs::create_dir(&dir)?;
    for file in sidecars {
        if file.try_exists()? {
            move_file(file, &dir)?;
        }
    }
    move_file(main, &dir)?;
    Ok(dir)
}

fn move_file(path: &Path, dir: &Path) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::new("io", "缺少状态文件名"))?;
    super::rename_with_retry(path, &dir.join(name)).map_err(|e| {
        Error::new(
            "io",
            format!("无法把 {} 移到 {}：{e}", path.display(), dir.display()),
        )
    })
}
