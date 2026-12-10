//! 换下层规划（`plan`）：一套统一规则决定上层里读什么、扔什么、留什么，拿不准就留着报冲突。
//!
//! 解决的问题：
//! - S5：上层已有同名非目录文件且残留白名单（`aigit sync` 的 `unlink+create`）不误判为“自己删了它”，
//!   扔副本时一并清理白名单；
//! - S7：正被活跃写句柄打开的上层文件绝不 `unlink`（更新路径报冲突，仅重基路径保留）；
//! - S8：`same()` 比对文件权限位，绝不静默丢掉用户的 `chmod`；
//! - S12：区分 `must_update`（本次主干实际变更）和 `rebase_only`（旧主干已并入上层），
//!   并清理新下层已不存在的僵尸文件/目录白名单；
//! - M6：流式 64 KiB 分块比对，且可在写锁外预比对、写锁内按 stat 指纹复用；
//! - M19：上层非 opaque 目录里的文件全被扔掉变空时，允许主干“目录换文件”。

use super::{Cow, Layers};
use crate::{Error, imp, slots::io_error};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read, Result as IoResult};
use std::path::{Component, Path, PathBuf};

/// 换完了扔掉了什么。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Swapped {
    /// 上层里和下层一样、扔掉的副本。
    pub dropped: Vec<PathBuf>,
    /// 去掉的白名单：旧下层没有、新下层有的路径，或新下层已不存在的僵尸白名单。
    pub unwhited: Vec<PathBuf>,
}

/// 写锁外预比对得到的上层文件指纹与比对结果（M6：写锁内 0 字节读）。
pub(super) struct PrecheckEntry {
    stamp: [i64; 8],
    matches_old: bool,
    matches_new: bool,
}

pub(super) type PrecheckMap = HashMap<PathBuf, PrecheckEntry>;

struct PlanCtx<'a> {
    layers: &'a Layers,
    cow: &'a Cow,
    current: &'a Path,
    old: &'a Path,
    new: &'a Path,
    active_writes: &'a HashSet<PathBuf>,
    precheck: &'a PrecheckMap,
}

#[derive(Default)]
struct PlanState {
    dropped: BTreeSet<PathBuf>,
    unwhited: BTreeSet<PathBuf>,
    refused: Vec<String>,
    upper_dirs_to_check: Vec<PathBuf>,
}

/// 在 `cow.op.write()` 之外流式预比对候选上层普通文件，避免持写锁期间整文件读阻塞全部 FUSE 线程（M6）。
pub(super) fn precheck_upper_copies(
    upper_root: &Path,
    old: &Path,
    new: &Path,
    paths: &[&Path],
) -> PrecheckMap {
    let mut out = HashMap::new();
    for &rel in paths {
        if !plain(rel) || out.contains_key(rel) {
            continue;
        }
        let up = upper_root.join(rel);
        let Ok(before) = std::fs::symlink_metadata(&up) else {
            continue;
        };
        if !before.is_file() {
            continue;
        }
        let stamp = imp::file_stamp(&before);
        let Ok(matches_old) = same_streaming(&up, &old.join(rel)) else {
            continue;
        };
        let Ok(matches_new) = same_streaming(&up, &new.join(rel)) else {
            continue;
        };
        // 读完复核指纹，防止预比对期间并发写入产生脏缓存。
        if std::fs::symlink_metadata(&up).is_ok_and(|after| imp::file_stamp(&after) == stamp) {
            out.insert(
                rel.to_path_buf(),
                PrecheckEntry {
                    stamp,
                    matches_old,
                    matches_new,
                },
            );
        }
    }
    out
}

/// `a` 和 `b` 是不是一样的东西：都没有，或者同为类型、权限位（S8）、内容相同的普通文件，
/// 或指向相同的符号链接。普通文件按 64 KiB 流式比对，不把整文件读入内存（M6）。
pub(super) fn same_streaming(a: &Path, b: &Path) -> IoResult<bool> {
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
    if !(ma.is_file() && mb.is_file()) {
        return Ok(false);
    }
    if ma.len() != mb.len() || imp::file_mode(&ma) != imp::file_mode(&mb) {
        return Ok(false);
    }
    stream_equal(a, b)
}

fn stream_equal(a: &Path, b: &Path) -> IoResult<bool> {
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let mut ba = [0u8; 64 * 1024];
    let mut bb = [0u8; 64 * 1024];
    loop {
        let na = read_full_chunk(&mut fa, &mut ba)?;
        let nb = read_full_chunk(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_full_chunk(f: &mut File, buf: &mut [u8]) -> IoResult<usize> {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

pub(super) fn plain(rel: &Path) -> bool {
    rel.components().all(|c| matches!(c, Component::Normal(_))) && !rel.as_os_str().is_empty()
}

/// `must_update` 中是否存在正被打开来写的上层非目录文件（与 `check_must_update_files` 口径一致）。
pub(super) fn has_blocking_active_write(
    layers: &Layers,
    must_update: &[PathBuf],
    active_writes: &HashSet<PathBuf>,
) -> bool {
    if active_writes.is_empty() {
        return false;
    }
    must_update.iter().any(|rel| {
        plain(rel)
            && active_writes.contains(rel)
            && std::fs::symlink_metadata(layers.upper(rel)).is_ok_and(|m| !m.is_dir())
    })
}

fn matches_old_or_new(
    ctx: &PlanCtx<'_>,
    rel: &Path,
    up: &Path,
    up_meta: &std::fs::Metadata,
) -> IoResult<(bool, bool)> {
    if up_meta.is_file()
        && let Some(hit) = ctx.precheck.get(rel)
        && hit.stamp == imp::file_stamp(up_meta)
    {
        return Ok((hit.matches_old, hit.matches_new));
    }
    let m_old = same_streaming(up, &ctx.old.join(rel))?;
    let m_new = same_streaming(up, &ctx.new.join(rel))?;
    Ok((m_old, m_new))
}

/// 统一规划入口（`cow follow`、`cow swap` 与 `cow connect` 追赶共用）：
/// 冲突直接返回 `Error("conflict", ...)`，不再借 `ErrorKind::InvalidInput` 中转（C10）。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_plan(
    layers: &Layers,
    cow: &Cow,
    current: &Path,
    old: &Path,
    new: &Path,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
    active_writes: &HashSet<PathBuf>,
    precheck: &PrecheckMap,
) -> crate::Result<Swapped> {
    let ctx = PlanCtx {
        layers,
        cow,
        current,
        old,
        new,
        active_writes,
        precheck,
    };
    let mut st = PlanState::default();
    check_must_update_files(&ctx, must_update, &mut st).map_err(|e| io_error(new, e))?;
    check_rebase_only_files(&ctx, rebase_only, &mut st).map_err(|e| io_error(new, e))?;
    check_upper_dirs(&ctx, &mut st).map_err(|e| io_error(new, e))?;
    check_ancestors(&ctx, must_update, rebase_only, &mut st).map_err(|e| io_error(new, e))?;

    if !st.refused.is_empty() {
        return Err(Error::new(
            "conflict",
            format!(
                "上层和这次换下层改到的路径撞上了，没有换：{}",
                st.refused.join("、")
            ),
        ));
    }
    Ok(Swapped {
        dropped: st.dropped.into_iter().collect(),
        unwhited: st.unwhited.into_iter().collect(),
    })
}

fn check_must_update_files(
    ctx: &PlanCtx<'_>,
    must_update: &[PathBuf],
    st: &mut PlanState,
) -> IoResult<()> {
    for rel in must_update {
        if !plain(rel) {
            st.refused
                .push(format!("{}（不是相对的普通路径）", rel.display()));
            continue;
        }
        let up = ctx.layers.upper(rel);
        match std::fs::symlink_metadata(&up) {
            Ok(meta) if meta.is_dir() => st.upper_dirs_to_check.push(rel.clone()),
            Ok(meta) => {
                if ctx.active_writes.contains(rel) {
                    st.refused
                        .push(format!("{}（正被打开来写）", rel.display()));
                    continue;
                }
                let (m_old, m_new) = matches_old_or_new(ctx, rel, &up, &meta)?;
                if m_old || m_new {
                    st.dropped.insert(rel.clone());
                    if ctx.cow.whiteouts.contains(rel) {
                        st.unwhited.insert(rel.clone());
                    }
                } else {
                    st.refused
                        .push(format!("{}（这个目录自己改过）", rel.display()));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if ctx.cow.whiteouts.contains(rel) {
                    let had = ctx.old.join(rel).symlink_metadata().is_ok();
                    let has = ctx.new.join(rel).symlink_metadata().is_ok();
                    match (had, has) {
                        (_, false) | (false, true) => {
                            st.unwhited.insert(rel.clone());
                        }
                        (true, true) => {
                            st.refused
                                .push(format!("{}（这个目录自己删了它）", rel.display()));
                        }
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn check_rebase_only_files(
    ctx: &PlanCtx<'_>,
    rebase_only: &[PathBuf],
    st: &mut PlanState,
) -> IoResult<()> {
    for rel in rebase_only {
        if !plain(rel) {
            st.refused
                .push(format!("{}（不是相对的普通路径）", rel.display()));
            continue;
        }
        let up = ctx.layers.upper(rel);
        match std::fs::symlink_metadata(&up) {
            Ok(meta) if meta.is_dir() => {}
            Ok(meta) => {
                if !ctx.active_writes.contains(rel) {
                    let (_, m_new) = matches_old_or_new(ctx, rel, &up, &meta)?;
                    if m_new {
                        st.dropped.insert(rel.clone());
                        if ctx.cow.whiteouts.contains(rel) {
                            st.unwhited.insert(rel.clone());
                        }
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if ctx.cow.whiteouts.covers(rel) {
                    if ctx.new.join(rel).symlink_metadata().is_err()
                        && ctx.cow.whiteouts.contains(rel)
                    {
                        st.unwhited.insert(rel.clone());
                    }
                } else if !same_streaming(&ctx.current.join(rel), &ctx.new.join(rel))? {
                    st.refused
                        .push(format!("{}（不在更新列表内却会被下层替换）", rel.display()));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn check_upper_dirs(ctx: &PlanCtx<'_>, st: &mut PlanState) -> IoResult<()> {
    let dirs = std::mem::take(&mut st.upper_dirs_to_check);
    for rel in dirs {
        let new_is_dir = ctx
            .new
            .join(&rel)
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir());
        if new_is_dir {
            continue;
        }
        if ctx.cow.whiteouts.contains(&rel)
            || !dir_mode_matches_lower(&ctx.layers.upper(&rel), ctx.old, ctx.new, &rel)
            || !dir_will_empty_after_drop(&ctx.layers.upper_root().join(&rel), &rel, &st.dropped)?
        {
            st.refused
                .push(format!("{}（这个目录自己改过）", rel.display()));
        }
    }
    Ok(())
}

fn check_ancestors(
    ctx: &PlanCtx<'_>,
    must_update: &[PathBuf],
    rebase_only: &[PathBuf],
    st: &mut PlanState,
) -> IoResult<()> {
    for rel in must_update.iter().filter(|r| plain(r)) {
        for anc in rel
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
        {
            let up_a = ctx.layers.upper(anc);
            match std::fs::symlink_metadata(&up_a) {
                Ok(m) if !m.is_dir() => {
                    if !st.dropped.contains(anc) {
                        st.refused.push(format!(
                            "{}（上层改过它所在的 {}）",
                            rel.display(),
                            anc.display()
                        ));
                        break;
                    }
                }
                Ok(_) => {
                    if ctx.cow.whiteouts.contains(anc) {
                        st.refused.push(format!(
                            "{}（上层改过它所在的 {}）",
                            rel.display(),
                            anc.display()
                        ));
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if ctx.cow.whiteouts.contains(anc) {
                        if ctx.old.join(anc).symlink_metadata().is_ok() {
                            st.refused.push(format!(
                                "{}（上层改过它所在的 {}）",
                                rel.display(),
                                anc.display()
                            ));
                            break;
                        }
                        st.unwhited.insert(anc.to_path_buf());
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
    for rel in rebase_only.iter().filter(|r| plain(r)) {
        for anc in rel
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
        {
            if ctx.cow.whiteouts.contains(anc)
                && std::fs::symlink_metadata(ctx.layers.upper(anc)).is_err()
                && ctx.new.join(anc).symlink_metadata().is_err()
            {
                st.unwhited.insert(anc.to_path_buf());
            }
        }
    }
    Ok(())
}

/// 判断上层目录 `up_dir` 的权限位是否和旧/新下层一致（用户改过目录权限就保守留着）。
pub(super) fn dir_mode_matches_lower(up_dir: &Path, old: &Path, new: &Path, rel: &Path) -> bool {
    let Ok(um) = std::fs::symlink_metadata(up_dir) else {
        return false;
    };
    let u_mode = imp::file_mode(&um);
    let old_m = old.join(rel).symlink_metadata().ok();
    let new_m = new.join(rel).symlink_metadata().ok();
    match (old_m, new_m) {
        (Some(m), _) if m.is_dir() && imp::file_mode(&m) == u_mode => true,
        (_, Some(m)) if m.is_dir() && imp::file_mode(&m) == u_mode => true,
        (None, None) => true,
        _ => false,
    }
}

/// 递归检查上层目录 `dir` 里是否除了 `dropped` 里的文件外没有任何其他条目。
fn dir_will_empty_after_drop(
    dir: &Path,
    rel_prefix: &Path,
    dropped: &BTreeSet<PathBuf>,
) -> IoResult<bool> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let child_rel = rel_prefix.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if !dir_will_empty_after_drop(&entry.path(), &child_rel, dropped)? {
                return Ok(false);
            }
        } else if !dropped.contains(&child_rel) {
            return Ok(false);
        }
    }
    Ok(true)
}
