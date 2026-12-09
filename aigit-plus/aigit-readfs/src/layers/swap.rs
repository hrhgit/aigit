//! 换下层事务（`swap_lower`）与崩溃恢复：
//!
//! 顺序清楚的原子事务（S9、M19、M20）：
//! 1. 锁外持有新/旧下层共享锁并流式预比对候选上层文件（S2、M6）；
//! 2. 持 `cow.op` 写锁算规划（含活跃写句柄检测 S7、权限位 S8、统一规则 S5/S12/M19）；
//! 3. 干净快速路径（无副本可扔、无白名单要删）直接原子写 `lower` 并落盘父目录；
//! 4. 脏事务路径先准备 `lower_tmp`/`whiteouts_tmp` 并把待删副本暂存到 `work/stage-*`
//!    （失败立即回滚，绝不让活进程内存与磁盘 `lower` 分叉），再原子写 `<layer>/swap.pending`
//!    作为唯一提交点；提交点后幂等生效、清理变空非 opaque 父目录并删除 `swap.pending`；
//!    重挂时 `recover_on_load` 按提交点决定前滚或回滚；
//! 5. 仍在 `cow.op` 写锁内切内存下层并调用 `on_switched` 原子解绑旧 inode（S6）。

use super::copy_up::WritableDirGuard;
use super::swap_plan::{Swapped, build_plan, dir_mode_matches_lower, precheck_upper_copies};
use super::{Cow, LOWER, Layers, LowerSlot, SWAP_PENDING, lower_lock_io_error};
use crate::imp;
use crate::whiteouts::Whiteouts;
use aigit_plugin_kit::fsutil;
use std::collections::{BTreeSet, HashSet};
use std::io::{Error, ErrorKind, Result, Write};
use std::path::{Path, PathBuf};

const RESTORE_MANIFEST: &str = "restore";

/// 把一个路径原子写进记录文件（如 `lower`、`mountpoint`、`control`），同时落盘文件和父目录（M9/M20）。
pub(crate) fn write_record(record: &Path, path: &Path) -> Result<()> {
    let mut bytes = imp::path_bytes(path);
    bytes.push(b'\n');
    fsutil::write_private_atomic(record, &bytes, true, true)
}

fn write_record_temp(record: &Path, path: &Path) -> Result<PathBuf> {
    let mut bytes = imp::path_bytes(path);
    bytes.push(b'\n');
    let tmp = fsutil::temp_path(record);
    let mut f = aigit_plugin_kit::platform::create_private_file(&tmp)?;
    let res = f.write_all(&bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// 读一个由 [`write_record`] 写下的路径记录文件；不存在或为空时是 `None`。
pub(crate) fn read_path_file(path: &Path) -> Result<Option<PathBuf>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
            Ok((!line.is_empty()).then(|| imp::path_from_bytes(line)))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 层目录记着的下层；若上次换下层在提交点后崩溃留有 `swap.pending`，优先返回目标新下层（S9）。
pub fn read_record(layer: &Path) -> Result<Option<PathBuf>> {
    if let Some(pending) = read_pending(layer)? {
        return Ok(Some(pending.lower));
    }
    read_path_file(&layer.join(LOWER))
}

struct PendingSwap {
    lower: PathBuf,
    dropped: Vec<PathBuf>,
    unwhited: Vec<PathBuf>,
}

fn escape_line(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.extend(b"\\\\"),
            b'\n' => out.extend(b"\\n"),
            _ => out.push(b),
        }
    }
    out
}

fn unescape_line(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut it = line.iter();
    while let Some(&b) = it.next() {
        match (b, it.as_slice().first()) {
            (b'\\', Some(b'n')) => {
                out.push(b'\n');
                it.next();
            }
            (b'\\', Some(b'\\')) => {
                out.push(b'\\');
                it.next();
            }
            _ => out.push(b),
        }
    }
    out
}

fn write_pending(layer: &Path, new_lower: &Path, plan: &Swapped) -> Result<()> {
    let mut buf = Vec::new();
    buf.extend(b"L ");
    buf.extend(escape_line(&imp::path_bytes(new_lower)));
    buf.push(b'\n');
    for rel in &plan.dropped {
        buf.extend(b"D ");
        buf.extend(escape_line(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    for rel in &plan.unwhited {
        buf.extend(b"U ");
        buf.extend(escape_line(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    fsutil::write_private_atomic(&layer.join(SWAP_PENDING), &buf, true, true)
}

fn read_pending(layer: &Path) -> Result<Option<PendingSwap>> {
    let bytes = match std::fs::read(layer.join(SWAP_PENDING)) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut lower = None;
    let mut dropped = Vec::new();
    let mut unwhited = Vec::new();
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix(b"L ") {
            lower = Some(imp::path_from_bytes(&unescape_line(rest)));
        } else if let Some(rest) = line.strip_prefix(b"D ") {
            dropped.push(imp::path_from_bytes(&unescape_line(rest)));
        } else if let Some(rest) = line.strip_prefix(b"U ") {
            unwhited.push(imp::path_from_bytes(&unescape_line(rest)));
        }
    }
    Ok(lower.map(|lower| PendingSwap {
        lower,
        dropped,
        unwhited,
    }))
}

fn write_restore_manifest(work: &Path, dropped: &[PathBuf]) -> Result<()> {
    let mut buf = Vec::new();
    for (idx, rel) in dropped.iter().enumerate() {
        buf.extend(format!("{idx}\t").as_bytes());
        buf.extend(escape_line(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    fsutil::write_private_atomic(&work.join(RESTORE_MANIFEST), &buf, true, false)
}

fn replay_restore_manifest(upper: &Path, work: &Path) -> Result<()> {
    let manifest = work.join(RESTORE_MANIFEST);
    let bytes = match std::fs::read(&manifest) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let Some(tab) = line.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let Ok(idx) = std::str::from_utf8(&line[..tab]) else {
            continue;
        };
        let stage = work.join(format!("stage-{idx}"));
        if std::fs::symlink_metadata(&stage).is_err() {
            continue;
        }
        let rel = imp::path_from_bytes(&unescape_line(&line[tab + 1..]));
        let dst = upper.join(&rel);
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
            let _guard = WritableDirGuard::enter(parent).ok();
            let _ = std::fs::rename(&stage, &dst);
        }
    }
    Ok(())
}

/// 挂上层目录时处理上次换下层中途崩溃留下的未完成事务（S9）：
/// - 有 `swap.pending`（已在提交点之后）：幂等前滚完剩余清理；
/// - 否则若有 `work/restore`（提交点之前中断）：把暂存的副本搬回 `tree/`；
/// - 最后清空 `work/`。
pub(super) fn recover_on_load(
    layer: &Path,
    upper: &Path,
    work: &Path,
    whiteouts: &Whiteouts,
) -> Result<()> {
    if let Some(pending) = read_pending(layer)? {
        write_record(&layer.join(LOWER), &pending.lower)?;
        for rel in &pending.dropped {
            let p = upper.join(rel);
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let unwhited: Vec<&Path> = pending.unwhited.iter().map(PathBuf::as_path).collect();
        whiteouts.remove_many(&unwhited)?;
        prune_empty_parents(
            upper,
            whiteouts,
            &pending.dropped,
            None,
            Some(&pending.lower),
        );
        let _ = std::fs::remove_file(layer.join(SWAP_PENDING));
        let _ = fsutil::sync_dir(layer);
    } else {
        replay_restore_manifest(upper, work)?;
    }
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work)?;
    Ok(())
}

/// 扔掉上层副本后自底向上清理变空且非 opaque 的父目录（M19）。
/// 若给出 `old`/`new`，用户自定义过目录权限位时保守保留。
fn prune_empty_parents(
    upper: &Path,
    whiteouts: &Whiteouts,
    dropped: &[PathBuf],
    old: Option<&Path>,
    new: Option<&Path>,
) {
    let mut dirs: Vec<PathBuf> = dropped
        .iter()
        .flat_map(|rel| rel.ancestors().skip(1))
        .filter(|a| !a.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // 按深度从深到浅尝试删空目录。
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for rel_dir in dirs {
        if whiteouts.contains(&rel_dir) {
            continue;
        }
        let up_dir = upper.join(&rel_dir);
        if let (Some(old), Some(new)) = (old, new)
            && !dir_mode_matches_lower(&up_dir, old, new, &rel_dir)
        {
            continue;
        }
        let _ = std::fs::remove_dir(&up_dir);
    }
}

/// 换下层时供 FUSE 控制层在 `cow.op` 写锁内同步查询活跃写句柄并解绑旧 inode 的钩子。
pub(crate) struct SwapHooks<FActive, FSwitched> {
    pub active_writes: FActive,
    pub on_switched: FSwitched,
}

impl Layers {
    /// 原子换下层事务（见模块头注释）：支持 `must_update` + `rebase_only`、`active_writes` 回调
    /// 以及在 `cow.op` 写锁内执行的 `on_switched` 回调（解绑旧 inode + 收集待失效路径）。
    pub(crate) fn swap_lower_with<FActive, FSwitched, R>(
        &self,
        new: &Path,
        old: Option<&Path>,
        must_update: &[PathBuf],
        rebase_only: &[PathBuf],
        hooks: SwapHooks<FActive, FSwitched>,
    ) -> Result<(Swapped, R)>
    where
        FActive: FnOnce() -> HashSet<PathBuf>,
        FSwitched: FnOnce(&Layers, &Cow, &Path, &Swapped) -> R,
    {
        let Some(cow) = &self.cow else {
            return Err(Error::new(ErrorKind::Unsupported, "照穿的目录没有下层可换"));
        };
        let new_lock = crate::lower::hold_lower(new).map_err(lower_lock_io_error)?;
        if let Some(lock) = &new_lock {
            let _ = lock.touch();
        }
        let old_lock = match old {
            Some(old_path) => {
                Some(crate::lower::hold_lower(old_path).map_err(lower_lock_io_error)?)
            }
            None => None,
        };

        // 写锁外流式预比对候选上层副本（M6：写锁内按 stat 指纹复用，不整文件读）。
        let pre_old = old.map(Path::to_path_buf).unwrap_or_else(|| {
            cow.lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .path
                .clone()
        });
        let all_candidates: Vec<&Path> = must_update
            .iter()
            .chain(rebase_only.iter())
            .map(PathBuf::as_path)
            .collect();
        let precheck = precheck_upper_copies(&self.upper, &pre_old, new, &all_candidates);

        let (plan, switched_res, old_slot) = {
            let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
            let current = cow
                .lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .path
                .clone();
            let old_dir = old.map_or_else(|| current.clone(), Path::to_path_buf);
            let active_writes = (hooks.active_writes)();
            let plan = build_plan(
                self,
                cow,
                &current,
                &old_dir,
                new,
                must_update,
                rebase_only,
                &active_writes,
                &precheck,
            )?;

            commit_swap_disk(self, cow, &old_dir, new, &plan)?;

            let old_slot = std::mem::replace(
                &mut *cow.lower.write().unwrap_or_else(|e| e.into_inner()),
                LowerSlot {
                    path: new.to_path_buf(),
                    lock: new_lock,
                },
            );
            let res = (hooks.on_switched)(self, cow, &old_dir, &plan);
            (plan, res, old_slot)
        };
        drop(old_lock);
        drop(old_slot);
        Ok((plan, switched_res))
    }
}

/// 两阶段落盘事务：无删减时直接原子写 `lower`；有副本或白名单变动时先暂存再经 `swap.pending` 原子提交。
fn commit_swap_disk(
    layers: &Layers,
    cow: &Cow,
    old: &Path,
    new: &Path,
    plan: &Swapped,
) -> Result<()> {
    if plan.dropped.is_empty() && plan.unwhited.is_empty() {
        return write_record(&cow.record, new);
    }
    let layer_dir = cow.record.parent().unwrap_or_else(|| Path::new("."));
    let lower_tmp = write_record_temp(&cow.record, new)?;
    let unwhited_refs: Vec<&Path> = plan.unwhited.iter().map(PathBuf::as_path).collect();
    let wo_prepared = match cow.whiteouts.prepare_remove_many(&unwhited_refs) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&lower_tmp);
            return Err(e);
        }
    };

    // 先把待删副本暂存到 `work/stage-*`：若任一父目录不可写（如 0555 报 EACCES），
    // 立即回滚已暂存文件并删临时文件，磁盘 `lower` 与内存均毫发无伤（S9）。
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(plan.dropped.len());
    let stage_res = (|| -> Result<()> {
        if !plan.dropped.is_empty() {
            write_restore_manifest(&cow.work, &plan.dropped)?;
            for (idx, rel) in plan.dropped.iter().enumerate() {
                let src = layers.upper(rel);
                let dst = cow.work.join(format!("stage-{idx}"));
                std::fs::rename(&src, &dst)?;
                staged.push((dst, src));
            }
        }
        // 唯一提交点：写入 `swap.pending` 并落盘。
        write_pending(layer_dir, new, plan)?;
        Ok(())
    })();

    if let Err(e) = stage_res {
        for (dst, src) in staged.into_iter().rev() {
            let _ = std::fs::rename(&dst, &src);
        }
        let _ = std::fs::remove_file(cow.work.join(RESTORE_MANIFEST));
        let _ = std::fs::remove_file(&lower_tmp);
        if let Some((wo_tmp, _)) = wo_prepared {
            let _ = std::fs::remove_file(wo_tmp);
        }
        return Err(e);
    }

    crate::pause::test_pause("swap_after_commit");

    // 提交点之后全部幂等生效：任一行中断重挂均由 `recover_on_load` 前滚补齐。
    fsutil::rename_with_retry(&lower_tmp, &cow.record)?;
    if let Some((wo_tmp, next_set)) = wo_prepared {
        cow.whiteouts.commit_prepared(&wo_tmp, next_set)?;
    }
    for (dst, _) in staged {
        let _ = std::fs::remove_file(dst);
    }
    let _ = std::fs::remove_file(cow.work.join(RESTORE_MANIFEST));
    prune_empty_parents(
        &layers.upper,
        &cow.whiteouts,
        &plan.dropped,
        Some(old),
        Some(new),
    );
    let _ = std::fs::remove_file(layer_dir.join(SWAP_PENDING));
    let _ = fsutil::sync_dir(layer_dir);
    Ok(())
}
