//! 怎么删：先 `rename` 到 `<数据目录>/disk/trash/` 再同步删掉；跨文件系统原地删。

use crate::now;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TRASH_SEQ: AtomicU64 = AtomicU64::new(0);

/// 实际采用的删除方式（便于测试区分同文件系统改名与跨文件系统原地删）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMethod {
    ViaTrash,
    InPlace,
    AlreadyGone,
}

/// 一圈开头清空 `trash/`（上一圈中途被杀留下的残留一并清掉）。
pub fn empty_trash(trash_dir: &Path) {
    let Ok(rd) = fs::read_dir(trash_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

/// 删掉一块缓存：先改名挪进 `trash_dir` 再立刻删掉；跨文件系统（`CrossesDevices`）时原地删。
pub fn remove_cache(cache_path: &Path, trash_dir: &Path) -> io::Result<RemoveMethod> {
    fs::create_dir_all(trash_dir)?;
    let seq = TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("{}-{}-{seq}", now(), std::process::id());
    let trashed = trash_dir.join(name);

    match fs::rename(cache_path, &trashed) {
        Ok(()) => {
            fs::remove_dir_all(&trashed)?;
            Ok(RemoveMethod::ViaTrash)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(RemoveMethod::AlreadyGone),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => match fs::remove_dir_all(cache_path) {
            Ok(()) => Ok(RemoveMethod::InPlace),
            Err(e2) if e2.kind() == ErrorKind::NotFound => Ok(RemoveMethod::AlreadyGone),
            Err(e2) => Err(e2),
        },
        Err(e) => Err(e),
    }
}
