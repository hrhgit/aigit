//! `prune-stage/` 暂存文件的已钉住遍历、非覆盖放回与持久保全批处理。

use crate::prune_guard::{lexical_with_canon_parent, strip_trailing_sep};
use crate::prune_stage::{
    FILES_SUBDIR, META_NAME, PRESERVED_SUBDIR, STAGE_SUBDIR, is_safe_rel, serialize_preserved_meta,
    wt_label,
};
use crate::remove::{PinnedDisk, unique_slot_in};
use aigit_plugin_kit::platform::{DirFd, EntryType};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_WALK_DEPTH: usize = 64;

pub(super) struct StagedEntry {
    pub rel: String,
    pub dir_parts: Vec<OsString>,
    pub file_name: OsString,
    pub kind: EntryType,
}

/// 经已钉住 `DirFd` 枚举 `files/` 下的所有暂存条目（不跟随软链接，拒绝跨文件系统目录）。
pub(super) fn inspect_files_dir(
    run_fd: &DirFd,
    run_dev: u64,
) -> Result<(Option<DirFd>, Vec<StagedEntry>), ()> {
    let files_fd = match run_fd.open_dir(OsStr::new(FILES_SUBDIR)) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((None, Vec::new())),
        Err(_) => return Err(()),
    };
    let st = files_fd.stat().map_err(|_| ())?;
    if !st.is_dir() || st.dev != run_dev {
        return Err(());
    }
    let mut entries = Vec::new();
    let mut parts = Vec::new();
    collect_staged_pinned(&files_fd, run_dev, "", &mut parts, 0, &mut entries)?;
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((Some(files_fd), entries))
}

fn collect_staged_pinned(
    dir_fd: &DirFd,
    root_dev: u64,
    prefix: &str,
    parts: &mut Vec<OsString>,
    depth: usize,
    out: &mut Vec<StagedEntry>,
) -> Result<(), ()> {
    if depth > MAX_WALK_DEPTH {
        return Err(());
    }
    let mut names = dir_fd.read_entries().map_err(|_| ())?;
    names.sort();
    for name in names {
        let st = match dir_fd.stat_entry(&name) {
            Ok(st) => st,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(()),
        };
        let seg = name.to_string_lossy();
        let rel = if prefix.is_empty() {
            seg.into_owned()
        } else {
            format!("{prefix}/{seg}")
        };
        if st.kind == EntryType::Dir {
            if st.dev != root_dev {
                return Err(());
            }
            let sub_fd = dir_fd.open_dir(&name).map_err(|_| ())?;
            let sub_st = sub_fd.stat().map_err(|_| ())?;
            if !sub_st.is_dir() || sub_st.dev != root_dev {
                return Err(());
            }
            parts.push(name);
            collect_staged_pinned(&sub_fd, root_dev, &rel, parts, depth + 1, out)?;
            parts.pop();
        } else {
            out.push(StagedEntry {
                rel,
                dir_parts: parts.clone(),
                file_name: name,
                kind: st.kind,
            });
        }
    }
    Ok(())
}

/// 批量迁出暂存文件：`try_restore` 为 `true` 时先尝试非覆盖放回原工作目录，否则（或放回失败时）
/// 统一经 `rename_noreplace` 迁入持久 `disk/preserved/<run-id>/<wt-label>/<rel>`。
pub(super) fn drain_staged_batch_pinned(
    disk: &PinnedDisk,
    run_name: &OsStr,
    run_id: &str,
    wt_path: &Path,
    files_fd: &DirFd,
    staged_entries: &[StagedEntry],
    try_restore: bool,
) -> (Vec<PathBuf>, Vec<String>, bool) {
    let wt_fd = try_restore
        .then(|| open_worktree_dir_pinned(wt_path))
        .flatten();
    let mut left = Vec::new();
    let mut left_rels = Vec::new();
    let mut drained = true;

    for entry in staged_entries {
        let Ok(src_parent_fd) = open_subpath_pinned(files_fd, &entry.dir_parts) else {
            drained = false;
            left.push(staged_fallback_path(disk, run_id, &entry.rel));
            continue;
        };
        if entry.kind == EntryType::File
            && is_safe_rel(&entry.rel)
            && let Some(ref wt_dir) = wt_fd
            && try_restore_entry_pinned(wt_dir, &src_parent_fd, entry)
        {
            continue;
        }
        match move_entry_to_preserved_pinned(disk, run_name, run_id, wt_path, &src_parent_fd, entry)
        {
            Ok(dst) => {
                left.push(dst);
                left_rels.push(entry.rel.clone());
            }
            Err(()) => {
                drained = false;
                left.push(staged_fallback_path(disk, run_id, &entry.rel));
            }
        }
    }
    (left, left_rels, drained)
}

pub(super) fn write_preserved_meta_pinned(
    disk: &PinnedDisk,
    run_name: &OsStr,
    wt: &Path,
    git_dir: &Path,
    reason: &str,
    rels: &[String],
) {
    let Some(bytes) = serialize_preserved_meta(wt, git_dir, reason, rels) else {
        return;
    };
    let Ok(preserved_fd) = disk.fd.ensure_dir(OsStr::new(PRESERVED_SUBDIR)) else {
        return;
    };
    let Ok(run_pres_fd) = preserved_fd.ensure_dir(run_name) else {
        return;
    };
    let _ = run_pres_fd.write_file_atomic(OsStr::new(META_NAME), &bytes, false);
}

/// 将整个未识别或异常暂存 run 经 `rename_noreplace` 原子移入持久 `disk/preserved/`，绝不覆盖已有项。
pub(super) fn preserve_whole_run_pinned(
    disk: &PinnedDisk,
    stage_fd: &DirFd,
    run_name: &OsStr,
    run_id: &str,
) -> Option<PathBuf> {
    let preserved_fd = disk.fd.ensure_dir(OsStr::new(PRESERVED_SUBDIR)).ok()?;
    let dst_name = rename_into_preserved_noreplace(stage_fd, run_name, &preserved_fd, run_id)?;
    Some(disk.path.join(PRESERVED_SUBDIR).join(dst_name))
}

pub(super) fn rename_into_preserved_noreplace(
    src_fd: &DirFd,
    src_name: &OsStr,
    preserved_fd: &DirFd,
    run_id: &str,
) -> Option<OsString> {
    let preferred = OsString::from(format!("recovered-{run_id}"));
    match src_fd.rename_noreplace(src_name, preserved_fd, &preferred) {
        Ok(()) => return Some(preferred),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let prefix = format!("recovered-{run_id}-");
    for _ in 0..8 {
        let candidate = unique_slot_in(preserved_fd, &prefix).ok()?;
        match src_fd.rename_noreplace(src_name, preserved_fd, &candidate) {
            Ok(()) => return Some(candidate),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn open_worktree_dir_pinned(wt_path: &Path) -> Option<DirFd> {
    let clean = strip_trailing_sep(wt_path);
    if let Ok((fd, _)) = DirFd::open_absolute(&clean) {
        return Some(fd);
    }
    let resolved = lexical_with_canon_parent(&clean);
    DirFd::open_absolute(&resolved).ok().map(|(fd, _)| fd)
}

fn try_restore_entry_pinned(wt_fd: &DirFd, src_parent_fd: &DirFd, entry: &StagedEntry) -> bool {
    let Ok(dst_parent_fd) = ensure_subpath_pinned(wt_fd, &entry.dir_parts) else {
        return false;
    };
    src_parent_fd
        .rename_noreplace(&entry.file_name, &dst_parent_fd, &entry.file_name)
        .is_ok()
}

fn move_entry_to_preserved_pinned(
    disk: &PinnedDisk,
    run_name: &OsStr,
    run_id: &str,
    wt_path: &Path,
    src_parent_fd: &DirFd,
    entry: &StagedEntry,
) -> Result<PathBuf, ()> {
    let preserved_fd = disk
        .fd
        .ensure_dir(OsStr::new(PRESERVED_SUBDIR))
        .map_err(|_| ())?;
    let run_pres_fd = preserved_fd.ensure_dir(run_name).map_err(|_| ())?;
    let label = wt_label(wt_path);
    let wt_pres_fd = run_pres_fd.ensure_dir(OsStr::new(&label)).map_err(|_| ())?;
    let dst_parent_fd = ensure_subpath_pinned(&wt_pres_fd, &entry.dir_parts)?;

    let mut dst_name = entry.file_name.clone();
    let mut n = 1u32;
    loop {
        match src_parent_fd.rename_noreplace(&entry.file_name, &dst_parent_fd, &dst_name) {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                dst_name = OsString::from(format!("{}.{n}", entry.file_name.to_string_lossy()));
                n = n.checked_add(1).ok_or(())?;
            }
            Err(_) => return Err(()),
        }
    }

    let mut full = disk.path.join(PRESERVED_SUBDIR).join(run_id).join(&label);
    for part in &entry.dir_parts {
        full.push(part);
    }
    full.push(&dst_name);
    Ok(full)
}

fn open_subpath_pinned(root: &DirFd, parts: &[OsString]) -> Result<DirFd, ()> {
    let mut cur = root.try_clone().map_err(|_| ())?;
    for part in parts {
        cur = cur.open_dir(part).map_err(|_| ())?;
    }
    Ok(cur)
}

fn ensure_subpath_pinned(root: &DirFd, parts: &[OsString]) -> Result<DirFd, ()> {
    let mut cur = root.try_clone().map_err(|_| ())?;
    for part in parts {
        cur = cur.ensure_dir(part).map_err(|_| ())?;
    }
    Ok(cur)
}

fn staged_fallback_path(disk: &PinnedDisk, run_id: &str, rel: &str) -> PathBuf {
    disk.path
        .join(STAGE_SUBDIR)
        .join(run_id)
        .join(FILES_SUBDIR)
        .join(rel)
}
