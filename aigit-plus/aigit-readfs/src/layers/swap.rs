//! 换下层事务（`swap_lower`）与崩溃恢复：
//!
//! 顺序清楚的原子事务（S9、M19、M20、C8、C10、C12）：
//! 1. 锁外持有新/旧下层共享锁（保留原始 `crate::Error`）并流式预比对候选上层文件（S2、M6）；
//! 2. 持 `cow.op` 写锁算规划（含活跃写句柄检测 S7、权限位 S8、统一规则 S5/S12/M19）；
//! 3. 写锁内完成提交点与状态切换：干净路径直接原子写 `lower`，脏路径先暂存再写 `swap.pending`
//!    （同时记录旧下层 `O <old>` 供崩溃前滚保留 `chmod` 过的空目录，C8），随后改名 `lower`、提交白名单、
//!    切内存 `cow.lower` 并调用 `on_switched` 原子解绑旧 inode（S6）；
//! 4. **释放 `cow.op` 写锁后**执行 `testhook::pause("swap_after_commit")`（C12：暂停绝不持写锁）
//!    及清理暂存文件、空父目录与 `swap.pending`。

use super::copy_up::WritableDirGuard;
use super::swap_plan::{
    Swapped, build_plan, dir_mode_matches_lower, has_blocking_active_write, precheck_upper_copies,
};
use super::{Cow, LOWER, Layers, LowerSlot, SWAP_PENDING};
use crate::slots::io_error;
use crate::timeouts::{Settle, wait_release};
use crate::whiteouts::Whiteouts;
use crate::{Error, imp, linefile, testhook};
use aigit_plugin_kit::fsutil;
use std::collections::{BTreeSet, HashSet};
use std::io::{ErrorKind, Result as IoResult};
use std::path::{Path, PathBuf};
use std::sync::RwLockWriteGuard;

const RESTORE_MANIFEST: &str = "restore";

/// 把一个路径原子写进记录文件（如 `lower`），同时落盘文件和父目录（M9/M20）。
pub(crate) fn write_record(record: &Path, path: &Path) -> IoResult<()> {
    linefile::write_path_file(record, path)
}

/// 层目录记着的下层；若上次换下层在提交点后崩溃留有 `swap.pending`，优先返回目标新下层（S9）。
pub fn read_record(layer: &Path) -> IoResult<Option<PathBuf>> {
    if let Some(pending) = read_pending(layer)? {
        return Ok(Some(pending.lower));
    }
    linefile::read_path_file(&layer.join(LOWER))
}

struct PendingSwap {
    old_lower: Option<PathBuf>,
    lower: PathBuf,
    dropped: Vec<PathBuf>,
    unwhited: Vec<PathBuf>,
}

fn write_pending(layer: &Path, old_lower: &Path, new_lower: &Path, plan: &Swapped) -> IoResult<()> {
    let mut buf = Vec::new();
    buf.extend(b"O ");
    buf.extend(linefile::escape(&imp::path_bytes(old_lower)));
    buf.push(b'\n');
    buf.extend(b"L ");
    buf.extend(linefile::escape(&imp::path_bytes(new_lower)));
    buf.push(b'\n');
    for rel in &plan.dropped {
        buf.extend(b"D ");
        buf.extend(linefile::escape(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    for rel in &plan.unwhited {
        buf.extend(b"U ");
        buf.extend(linefile::escape(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    fsutil::write_private_atomic(&layer.join(SWAP_PENDING), &buf, true, true)
}

fn read_pending(layer: &Path) -> IoResult<Option<PendingSwap>> {
    let bytes = match std::fs::read(layer.join(SWAP_PENDING)) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut old_lower = None;
    let mut lower = None;
    let mut dropped = Vec::new();
    let mut unwhited = Vec::new();
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix(b"O ") {
            old_lower = Some(imp::path_from_bytes(&linefile::unescape(rest)));
        } else if let Some(rest) = line.strip_prefix(b"L ") {
            lower = Some(imp::path_from_bytes(&linefile::unescape(rest)));
        } else if let Some(rest) = line.strip_prefix(b"D ") {
            dropped.push(imp::path_from_bytes(&linefile::unescape(rest)));
        } else if let Some(rest) = line.strip_prefix(b"U ") {
            unwhited.push(imp::path_from_bytes(&linefile::unescape(rest)));
        }
    }
    Ok(lower.map(|lower| PendingSwap {
        old_lower,
        lower,
        dropped,
        unwhited,
    }))
}

fn write_restore_manifest(work: &Path, dropped: &[PathBuf]) -> IoResult<()> {
    let mut buf = Vec::new();
    for (idx, rel) in dropped.iter().enumerate() {
        buf.extend(format!("{idx}\t").as_bytes());
        buf.extend(linefile::escape(&imp::path_bytes(rel)));
        buf.push(b'\n');
    }
    fsutil::write_private_atomic(&work.join(RESTORE_MANIFEST), &buf, true, true)
}

fn replay_restore_manifest(upper: &Path, work: &Path) -> IoResult<()> {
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
        let rel = imp::path_from_bytes(&linefile::unescape(&line[tab + 1..]));
        let dst = upper.join(&rel);
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
            let _guard = WritableDirGuard::enter(parent).ok();
            let _ = std::fs::rename(&stage, &dst);
        }
    }
    Ok(())
}

/// 挂上层目录时处理上次换下层中途崩溃留下的未完成事务（S9 / C8）：
/// - 有 `swap.pending`（已在提交点之后）：把旧下层传进 `prune_empty_parents` 幂等前滚，保留 `chmod` 过的空目录；
/// - 否则若有 `work/restore`（提交点之前中断）：把暂存的副本搬回 `tree/`；
/// - 最后清空 `work/`。
pub(super) fn recover_on_load(
    layer: &Path,
    upper: &Path,
    work: &Path,
    whiteouts: &Whiteouts,
) -> IoResult<()> {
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
            pending.old_lower.as_deref(),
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

/// 提交点后、可在释放 `cow.op` 写锁后安全执行的收尾清理信息。
struct PostCommitCleanup {
    layer_dir: PathBuf,
    old_dir: PathBuf,
    staged: Vec<PathBuf>,
}

/// 获取 `cow.op` 写锁并快照活跃写句柄；若 `must_update` 命中正被打开来写的上层文件，
/// 立刻放开写锁并在收尾时间内按翻倍间隔重试（绝不持写锁睡眠，避免阻塞 FUSE 操作），
/// 到时仍开着则带当时的 `active_writes` 交由 `build_plan` 报“正被打开来写”。
fn lock_for_swap<'a>(
    layers: &Layers,
    cow: &'a Cow,
    must_update: &[PathBuf],
    active_writes: &mut impl FnMut() -> HashSet<PathBuf>,
) -> (RwLockWriteGuard<'a, ()>, HashSet<PathBuf>) {
    let settled = wait_release::<_, _, std::convert::Infallible>(|| {
        try_lock_for_swap_once(layers, cow, must_update, active_writes)
    });
    finish_lock_for_swap(cow, active_writes, settled)
}

#[cfg(test)]
pub(super) fn lock_for_swap_within<'a>(
    layers: &Layers,
    cow: &'a Cow,
    must_update: &[PathBuf],
    active_writes: &mut impl FnMut() -> HashSet<PathBuf>,
    limit: std::time::Duration,
    initial: std::time::Duration,
    max_step: std::time::Duration,
) -> (RwLockWriteGuard<'a, ()>, HashSet<PathBuf>) {
    let settled = crate::timeouts::wait_release_within::<_, _, std::convert::Infallible>(
        limit,
        initial,
        max_step,
        || try_lock_for_swap_once(layers, cow, must_update, active_writes),
    );
    finish_lock_for_swap(cow, active_writes, settled)
}

fn try_lock_for_swap_once<'a>(
    layers: &Layers,
    cow: &'a Cow,
    must_update: &[PathBuf],
    active_writes: &mut impl FnMut() -> HashSet<PathBuf>,
) -> std::result::Result<
    Settle<(RwLockWriteGuard<'a, ()>, HashSet<PathBuf>), ()>,
    std::convert::Infallible,
> {
    let guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
    let active = active_writes();
    if has_blocking_active_write(layers, must_update, &active) {
        drop(guard);
        Ok(Settle::Busy(()))
    } else {
        Ok(Settle::Ready((guard, active)))
    }
}

fn finish_lock_for_swap<'a>(
    cow: &'a Cow,
    active_writes: &mut impl FnMut() -> HashSet<PathBuf>,
    settled: std::result::Result<
        Settle<(RwLockWriteGuard<'a, ()>, HashSet<PathBuf>), ()>,
        std::convert::Infallible,
    >,
) -> (RwLockWriteGuard<'a, ()>, HashSet<PathBuf>) {
    match settled {
        Ok(Settle::Ready(pair)) => pair,
        Ok(Settle::Busy(())) => {
            let guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
            let active = active_writes();
            (guard, active)
        }
        Err(never) => match never {},
    }
}

impl Layers {
    /// 原子换下层事务（见模块头注释）：直接返回 `crate::Result` 保留 `hold_lower` 原始错误（C10）。
    pub(crate) fn swap_lower_with<FActive, FSwitched, R>(
        &self,
        new: &Path,
        old: Option<&Path>,
        must_update: &[PathBuf],
        rebase_only: &[PathBuf],
        mut hooks: SwapHooks<FActive, FSwitched>,
    ) -> crate::Result<(Swapped, R)>
    where
        FActive: FnMut() -> HashSet<PathBuf>,
        FSwitched: FnOnce(&Layers, &Cow, &Path, &Swapped) -> R,
    {
        let Some(cow) = &self.cow else {
            return Err(Error::new("unsupported", "照穿的目录没有下层可换"));
        };
        let new_lock = crate::lower::hold_lower(new)?;
        if let Some(lock) = &new_lock {
            let _ = lock.touch();
        }
        let old_lock = match old {
            Some(old_path) => Some(crate::lower::hold_lower(old_path)?),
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

        let (plan, switched_res, old_slot, cleanup) = {
            let (_guard, active_writes) =
                lock_for_swap(self, cow, must_update, &mut hooks.active_writes);
            let current = cow
                .lower
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .path
                .clone();
            let old_dir = old.map_or_else(|| current.clone(), Path::to_path_buf);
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

            let cleanup = commit_swap_in_lock(self, cow, &old_dir, new, &plan)
                .map_err(|e| io_error(&cow.record, e))?;

            let old_slot = std::mem::replace(
                &mut *cow.lower.write().unwrap_or_else(|e| e.into_inner()),
                LowerSlot {
                    path: new.to_path_buf(),
                    lock: new_lock,
                },
            );
            let res = (hooks.on_switched)(self, cow, &old_dir, &plan);
            (plan, res, old_slot, cleanup)
        };

        // 已释放 `cow.op` 写锁：此处暂停不会阻塞任何 FUSE 读写（C12）。
        if let Some(post) = cleanup {
            testhook::pause("swap_after_commit");
            finish_post_commit(self, cow, post, new, &plan.dropped);
        }

        drop(old_lock);
        drop(old_slot);
        Ok((plan, switched_res))
    }
}

/// 写锁内的两阶段提交：写 `swap.pending`（含 `O <old>`）、改名生效 `lower` 与白名单；
/// 暂存文件与空父目录清理由调用方放锁后完成。
fn commit_swap_in_lock(
    layers: &Layers,
    cow: &Cow,
    old: &Path,
    new: &Path,
    plan: &Swapped,
) -> IoResult<Option<PostCommitCleanup>> {
    if plan.dropped.is_empty() && plan.unwhited.is_empty() {
        write_record(&cow.record, new)?;
        return Ok(None);
    }
    let layer_dir = cow.record.parent().unwrap_or_else(|| Path::new("."));
    let lower_tmp = linefile::write_path_file_temp(&cow.record, new)?;
    let unwhited_refs: Vec<&Path> = plan.unwhited.iter().map(PathBuf::as_path).collect();
    let wo_prepared = match cow.whiteouts.prepare_remove_many(&unwhited_refs) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&lower_tmp);
            return Err(e);
        }
    };

    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(plan.dropped.len());
    let stage_res = (|| -> IoResult<()> {
        if !plan.dropped.is_empty() {
            write_restore_manifest(&cow.work, &plan.dropped)?;
            for (idx, rel) in plan.dropped.iter().enumerate() {
                let src = layers.upper(rel);
                let dst = cow.work.join(format!("stage-{idx}"));
                std::fs::rename(&src, &dst)?;
                staged.push((dst, src));
            }
        }
        // 唯一提交点：写入 `swap.pending`（含旧下层 `O`）并落盘。
        write_pending(layer_dir, old, new, plan)?;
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

    fsutil::rename_with_retry(&lower_tmp, &cow.record)?;
    if let Some((wo_tmp, next_set)) = wo_prepared {
        cow.whiteouts.commit_prepared(&wo_tmp, next_set)?;
    }
    Ok(Some(PostCommitCleanup {
        layer_dir: layer_dir.to_path_buf(),
        old_dir: old.to_path_buf(),
        staged: staged.into_iter().map(|(dst, _)| dst).collect(),
    }))
}

fn finish_post_commit(
    layers: &Layers,
    cow: &Cow,
    post: PostCommitCleanup,
    new: &Path,
    dropped: &[PathBuf],
) {
    for dst in post.staged {
        let _ = std::fs::remove_file(dst);
    }
    let _ = std::fs::remove_file(cow.work.join(RESTORE_MANIFEST));
    if !dropped.is_empty() {
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        prune_empty_parents(
            &layers.upper,
            &cow.whiteouts,
            dropped,
            Some(&post.old_dir),
            Some(new),
        );
    }
    let _ = std::fs::remove_file(post.layer_dir.join(SWAP_PENDING));
    let _ = fsutil::sync_dir(&post.layer_dir);
}
