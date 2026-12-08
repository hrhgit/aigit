//! 写时复制：一个层目录（上层的文件和白名单）叠在一个只读的下层上。和系统无关。
//!
//! 层目录里有 `tree/`（上层的文件）、`whiteouts`（删掉的路径）、`work/`（复制时的临时文件）
//! 和 `lock`（挂着的进程一直锁着，同一个层同时只能挂一次）。

use crate::layers::{TREE, WHITEOUTS};
use crate::record::key;
use crate::slots::io_error;
use crate::whiteouts::Whiteouts;
use crate::{Error, Result};
use serde::Serialize;
use std::fs::File;
use std::path::{Path, PathBuf};

/// 上层比下层改了什么。路径相对根、用 `/` 分隔。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    /// 上层里有的文件和符号链接（不算目录）：新建的、改过的、复制上来过的。
    pub changed: Vec<String>,
    /// 白名单里的路径：下层有、这里删掉了的（目录记一条，下面的都算删了）。
    pub deleted: Vec<String>,
}

/// 层目录 `layer` 比下层改了什么。只读，挂着的时候也能看。
pub fn changes(layer: &Path) -> Result<Changes> {
    let tree = layer.join(TREE);
    let mut changed = Vec::new();
    if tree.is_dir() {
        walk_files(&tree, Path::new(""), &mut changed).map_err(|e| io_error(&tree, e))?;
    }
    changed.sort();
    let path = layer.join(WHITEOUTS);
    let deleted = Whiteouts::read(&path).map_err(|e| io_error(&path, e))?;
    Ok(Changes {
        changed: changed.iter().map(|p| key(p)).collect(),
        deleted: deleted.iter().map(|p| key(p)).collect(),
    })
}

fn walk_files(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let child = rel.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            walk_files(root, &child, out)?;
        } else {
            out.push(child);
        }
    }
    Ok(())
}

/// 层目录和它的挂载点被锁着时等多久再报 `busy`（见 `slots::try_lock_within`）。
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// 占住层目录：建好，锁上。别人挂着时报 `busy`。下层和层目录不能互相套着。
pub fn claim(lower: &Path, layer: &Path) -> Result<(PathBuf, PathBuf, File)> {
    let lower = std::fs::canonicalize(lower).map_err(|e| io_error(lower, e))?;
    if !lower.is_dir() {
        return Err(Error::new("io", format!("{} 不是目录", lower.display())));
    }
    std::fs::create_dir_all(layer).map_err(|e| io_error(layer, e))?;
    let layer = std::fs::canonicalize(layer).map_err(|e| io_error(layer, e))?;
    if lower.starts_with(&layer) || layer.starts_with(&lower) {
        return Err(Error::new(
            "mount",
            format!(
                "下层 {} 和层目录 {} 套在一起了",
                lower.display(),
                layer.display()
            ),
        ));
    }
    let lock_path = layer.join("lock");
    let lock = crate::slots::try_lock_within(&lock_path, PATIENCE)?.ok_or_else(|| {
        Error::new(
            "busy",
            format!(
                "层目录 {} 已经挂着了，同一层同时只能挂一次",
                layer.display()
            ),
        )
    })?;
    Ok((lower, layer, lock))
}
