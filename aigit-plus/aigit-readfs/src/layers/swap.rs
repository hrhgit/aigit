//! 换下层：挂着的时候把整个下层换成另一个（跟主干时换成主干新提交的那一份，见
//! `docs/plus/cow/`）。和系统无关。
//!
//! 换的只是一个路径，开销随两个下层不一样的路径数（`paths`）增长，不随仓库大小。
//! 上层是这个目录自己的改动，照旧叠在上面；但上层里也可能有和下层一样的副本（打开来写
//! 却没改、或者 `aigit sync` 照主干写进来的）。这样的副本留着会把新下层盖住，所以换的时候
//! 一起扔掉。`paths` 上真改过的（和新旧下层都不一样），说明这个目录自己改了主干也改的
//! 文件：整个不换，报出来。

use super::{Cow, Layers, LowerSlot};
use std::io::{Error, ErrorKind, Result};
use std::path::{Component, Path, PathBuf};

/// 换完了扔掉了什么。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Swapped {
    /// 上层里和下层一样、扔掉的副本。
    pub dropped: Vec<PathBuf>,
    /// 去掉的白名单：旧下层没有、新下层有的路径。
    pub unwhited: Vec<PathBuf>,
}

/// 把一个路径原子写进记录文件（如 `lower`、`mountpoint`、`control`），同时落盘文件和父目录。
pub(crate) fn write_record(record: &Path, path: &Path) -> Result<()> {
    let mut bytes = crate::imp::path_bytes(path);
    bytes.push(b'\n');
    aigit_plugin_kit::fsutil::write_private_atomic(record, &bytes, true, true)
}

/// 读一个由 [`write_record`] 写下的路径记录文件；不存在或为空时是 `None`。
pub(crate) fn read_path_file(path: &Path) -> Result<Option<PathBuf>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
            Ok((!line.is_empty()).then(|| crate::imp::path_from_bytes(line)))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 层目录记着的下层；没记过是 `None`。
pub fn read_record(layer: &Path) -> Result<Option<PathBuf>> {
    read_path_file(&layer.join(super::LOWER))
}

/// `a` 和 `b` 是不是一样的东西：都没有，或者同为内容相同的文件、指向相同的符号链接。
fn same(a: &Path, b: &Path) -> Result<bool> {
    let (ma, mb) = match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Err(x), Err(y)) if x.kind() == ErrorKind::NotFound && y.kind() == ErrorKind::NotFound => {
            return Ok(true);
        }
        (Ok(ma), Ok(mb)) => (ma, mb),
        (Err(e), _) | (_, Err(e)) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => return Ok(false),
    };
    if ma.file_type().is_symlink() && mb.file_type().is_symlink() {
        return Ok(std::fs::read_link(a)? == std::fs::read_link(b)?);
    }
    if !(ma.is_file() && mb.is_file()) || ma.len() != mb.len() {
        return Ok(false);
    }
    Ok(std::fs::read(a)? == std::fs::read(b)?)
}

fn plain(rel: &Path) -> bool {
    rel.components().all(|c| matches!(c, Component::Normal(_))) && !rel.as_os_str().is_empty()
}

impl Layers {
    /// 把下层换成 `new`。`paths` 是两个下层不一样的路径（相对根）；`old` 是比对用的旧下层，
    /// 不给就是现在的。先查完再动手：有一条不能换就整个不换，报 `InvalidInput`。
    /// 动手的顺序是先记下新下层、再扔多余的副本和白名单、最后在内存里换：中途断了，
    /// 再挂上用的是新下层，再换一次同样的（`old` 给旧的那份）能接着做完。
    pub fn swap_lower(&self, new: &Path, old: Option<&Path>, paths: &[PathBuf]) -> Result<Swapped> {
        let Some(cow) = &self.cow else {
            return Err(Error::new(ErrorKind::Unsupported, "照穿的目录没有下层可换"));
        };
        let new_lock = crate::lower::hold_lower(new).map_err(super::lower_lock_io_error)?;
        if let Some(lock) = &new_lock {
            let _ = lock.touch();
        }
        // S2：显式传入 `old` 时先校验存在并持共享锁直至 `plan()` 结束，防并发 `prune` 删掉 `old` 复活已删文件。
        let old_lock = match old {
            Some(old_path) => {
                Some(crate::lower::hold_lower(old_path).map_err(super::lower_lock_io_error)?)
            }
            None => None,
        };
        let (plan, old_slot) = {
            let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
            let current = cow
                .lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .path
                .clone();
            let old = old.map_or(current, Path::to_path_buf);
            let plan = self.plan(cow, new, &old, paths)?;
            write_record(&cow.record, new)?;
            for rel in &plan.dropped {
                std::fs::remove_file(self.upper(rel))?;
            }
            let unwhited: Vec<&Path> = plan.unwhited.iter().map(PathBuf::as_path).collect();
            cow.whiteouts.remove_many(&unwhited)?;
            let old_slot = std::mem::replace(
                &mut *cow.lower.write().unwrap_or_else(|e| e.into_inner()),
                LowerSlot {
                    path: new.to_path_buf(),
                    lock: new_lock,
                },
            );
            (plan, old_slot)
        };
        drop(old_lock);
        // 放开写锁后再丢旧下层：Drop 自动刷新旧下层锁文件时间并释放共享锁。
        drop(old_slot);
        Ok(plan)
    }

    /// 查一遍 `paths`，算出要扔的副本和白名单；有不能换的就报出全部。
    fn plan(&self, cow: &Cow, new: &Path, old: &Path, paths: &[PathBuf]) -> Result<Swapped> {
        let mut plan = Swapped::default();
        let mut refused = vec![];
        for rel in paths {
            if !plain(rel) {
                refused.push(format!("{}（不是相对的普通路径）", rel.display()));
                continue;
            }
            let (in_old, in_new) = (old.join(rel), new.join(rel));
            // 上面的某个目录被删过、重建过，或者在上层成了文件：新下层的这个路径会被盖住。
            let blocked = rel
                .ancestors()
                .skip(1)
                .filter(|a| !a.as_os_str().is_empty())
                .find(|a| {
                    cow.whiteouts.contains(a)
                        || std::fs::symlink_metadata(self.upper(a)).is_ok_and(|m| !m.is_dir())
                });
            if let Some(dir) = blocked {
                refused.push(format!(
                    "{}（上层改过它所在的 {}）",
                    rel.display(),
                    dir.display()
                ));
                continue;
            }
            let up = self.upper(rel);
            match std::fs::symlink_metadata(&up) {
                Ok(_) if same(&up, &in_old)? || same(&up, &in_new)? => {
                    plan.dropped.push(rel.clone())
                }
                Ok(_) => refused.push(format!("{}（这个目录自己改过）", rel.display())),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            if cow.whiteouts.contains(rel) {
                let (had, has) = (
                    in_old.symlink_metadata().is_ok(),
                    in_new.symlink_metadata().is_ok(),
                );
                match (had, has) {
                    (_, false) => {}
                    (false, true) => plan.unwhited.push(rel.clone()),
                    (true, true) => {
                        refused.push(format!("{}（这个目录自己删了它）", rel.display()))
                    }
                }
            }
        }
        if refused.is_empty() {
            return Ok(plan);
        }
        Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "上层和这次换下层改到的路径撞上了，没有换：{}",
                refused.join("、")
            ),
        ))
    }
}
