//! 基于已钉住目录句柄（`DirFd`）的目录树快照、先原子隔离再复核删除与 O(N) 回收站清理。
//!
//! 所有叶子、子目录和 `staging` 根目录在删除前，均先经 `renameat2(RENAME_NOREPLACE)`
//! 原子移入 `disk/quarantine/<q-slot>` 私有命名空间，在隔离位置复核预期身份后再删除；
//! 身份不符时完整保全至持久 `preserved/`，绝不直接对未隔离条目做 `fstatat -> unlinkat`。

use super::disk::{PinnedDisk, RemoveError};
use super::quarantine::{ItemDeleteResult, QuarantineBox};
use aigit_plugin_kit::platform::{
    DirFd, DirStat, EntryType, FileIdentity, is_symlink_or_not_dir_error,
};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 非目录条目的完整身份与元数据戳（直接取自 `fstatat(..., AT_SYMLINK_NOFOLLOW)` 与 `readlinkat`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryStamp {
    pub stat: DirStat,
    pub link_target: Option<PathBuf>,
}

pub(crate) fn capture_entry_stamp(dir: &DirFd, name: &OsStr) -> Option<EntryStamp> {
    let stat = dir.stat_entry(name).ok()?;
    if stat.kind == EntryType::Dir {
        return None;
    }
    let link_target = if stat.kind == EntryType::Symlink {
        Some(dir.read_link(name).ok()?)
    } else {
        None
    };
    Some(EntryStamp { stat, link_target })
}

#[derive(Debug, Clone)]
pub(crate) struct VerifiedNode {
    pub id: FileIdentity,
    pub mtime_secs: i64,
    pub mtime_nsec: i64,
    pub child_names: Vec<OsString>,
    pub leaves: Vec<(OsString, EntryStamp)>,
    pub subdirs: Vec<(OsString, usize)>,
}

/// 经 `DirFd` 单趟遍历捕获的整棵目录树清单（`nodes[0]` 为根）。
#[derive(Debug, Clone)]
pub(crate) struct VerifiedTree {
    pub root_id: FileIdentity,
    pub root_dev: u64,
    pub nodes: Vec<VerifiedNode>,
}

impl VerifiedTree {
    pub(crate) fn capture(root_fd: &DirFd) -> Option<Self> {
        Self::capture_observed(root_fd, |_, _, _| {})
    }

    /// 前序排序遍历 `root_fd`：在单趟 `DirFd` 遍历内同时产出 `VerifiedTree` 并回传每条元数据。
    /// 遇到跨文件系统子目录（`dev != root_dev`）、符号链接根或任一读取错误均返回 `None`。
    pub(crate) fn capture_observed(
        root_fd: &DirFd,
        mut observe: impl FnMut(&Path, &DirStat, Option<&Path>),
    ) -> Option<Self> {
        let root_stat = root_fd.stat().ok()?;
        if !root_stat.is_dir() {
            return None;
        }
        let root_id = root_stat.identity();
        let root_dev = root_stat.dev;
        observe(Path::new(""), &root_stat, None);

        let mut nodes = Vec::new();
        let root_clone = root_fd.try_clone().ok()?;
        capture_node(
            &root_clone,
            Path::new(""),
            root_stat,
            root_dev,
            &mut nodes,
            &mut observe,
        )?;
        Some(Self {
            root_id,
            root_dev,
            nodes,
        })
    }
}

fn capture_node(
    dir_fd: &DirFd,
    rel: &Path,
    dir_stat: DirStat,
    root_dev: u64,
    nodes: &mut Vec<VerifiedNode>,
    observe: &mut impl FnMut(&Path, &DirStat, Option<&Path>),
) -> Option<usize> {
    let mut names = dir_fd.read_entries().ok()?;
    names.sort();

    let mut leaves = Vec::new();
    let mut pending_subdirs = Vec::new();
    for name in &names {
        let stat = dir_fd.stat_entry(name).ok()?;
        let child_rel = rel.join(name);
        if stat.kind == EntryType::Dir {
            if stat.dev != root_dev {
                return None;
            }
            observe(&child_rel, &stat, None);
            pending_subdirs.push((name.clone(), child_rel, stat));
        } else {
            let link_target = if stat.kind == EntryType::Symlink {
                Some(dir_fd.read_link(name).ok()?)
            } else {
                None
            };
            observe(&child_rel, &stat, link_target.as_deref());
            leaves.push((name.clone(), EntryStamp { stat, link_target }));
        }
    }

    let node_idx = nodes.len();
    nodes.push(VerifiedNode {
        id: dir_stat.identity(),
        mtime_secs: dir_stat.mtime_secs,
        mtime_nsec: dir_stat.mtime_nsec,
        child_names: names,
        leaves,
        subdirs: Vec::with_capacity(pending_subdirs.len()),
    });

    let mut subdirs = Vec::with_capacity(pending_subdirs.len());
    for (sub_name, sub_rel, expected_stat) in pending_subdirs {
        let sub_fd = dir_fd.open_dir(&sub_name).ok()?;
        let sub_stat = sub_fd.stat().ok()?;
        if !sub_stat.is_dir()
            || sub_stat.dev != root_dev
            || sub_stat.identity() != expected_stat.identity()
        {
            return None;
        }
        let child_idx = capture_node(&sub_fd, &sub_rel, sub_stat, root_dev, nodes, observe)?;
        subdirs.push((sub_name, child_idx));
    }
    nodes[node_idx].subdirs = subdirs;
    Some(node_idx)
}

pub(crate) enum DeleteOutcome {
    Deleted,
    ChangedBeforeDelete,
    ChangedMidDelete,
    /// `staging` 根目录自身在隔离后身份不符并已完整保全至持久 `preserved/`。
    RootReplacedAndPreserved,
}

fn changed_outcome(any_deleted: bool) -> DeleteOutcome {
    if any_deleted {
        DeleteOutcome::ChangedMidDelete
    } else {
        DeleteOutcome::ChangedBeforeDelete
    }
}

fn verify_tree_before_delete(root_fd: &DirFd, tree: &VerifiedTree) -> bool {
    let Ok(first) = root_fd.try_clone() else {
        return false;
    };
    let mut stack = vec![(first, 0usize)];
    while let Some((dir_fd, idx)) = stack.pop() {
        let node = &tree.nodes[idx];
        let Ok(st) = dir_fd.stat() else {
            return false;
        };
        if !st.is_dir()
            || st.dev != tree.root_dev
            || st.identity() != node.id
            || st.mtime_secs != node.mtime_secs
            || st.mtime_nsec != node.mtime_nsec
        {
            return false;
        }
        let Ok(mut names) = dir_fd.read_entries() else {
            return false;
        };
        names.sort();
        if names != node.child_names {
            return false;
        }
        for (leaf_name, expected) in &node.leaves {
            if capture_entry_stamp(&dir_fd, leaf_name).as_ref() != Some(expected) {
                return false;
            }
        }
        for (sub_name, sub_idx) in node.subdirs.iter().rev() {
            let Ok(sub_fd) = dir_fd.open_dir(sub_name) else {
                return false;
            };
            let Ok(sub_st) = sub_fd.stat() else {
                return false;
            };
            if !sub_st.is_dir()
                || sub_st.dev != tree.root_dev
                || sub_st.identity() != tree.nodes[*sub_idx].id
            {
                return false;
            }
            stack.push((sub_fd, *sub_idx));
        }
    }
    true
}

struct DeleteFrame {
    dir_fd: DirFd,
    node_idx: usize,
    next_sub: usize,
    name_in_parent: Option<OsString>,
}

#[derive(Default)]
struct PauseState {
    leaf_quarantine: bool,
    mid_delete: bool,
    subdir_quarantine: bool,
}

fn delete_frame_leaves(
    disk: &PinnedDisk,
    qbox: &QuarantineBox,
    dir_fd: &DirFd,
    node: &VerifiedNode,
    any_deleted: &mut bool,
    pauses: &mut PauseState,
) -> Result<Option<DeleteOutcome>, RemoveError> {
    let Ok(mut current_names) = dir_fd.read_entries() else {
        return Ok(Some(changed_outcome(*any_deleted)));
    };
    current_names.sort();
    if !current_names
        .iter()
        .map(OsString::as_os_str)
        .eq(node.leaves.iter().map(|(n, _)| n.as_os_str()))
    {
        return Ok(Some(changed_outcome(*any_deleted)));
    }

    for (leaf_name, expected_stamp) in &node.leaves {
        let pinned_leaf = match dir_fd.pin_entry(leaf_name) {
            Ok(p) => p,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Some(changed_outcome(*any_deleted)));
            }
            Err(e) => return Err(RemoveError::Io(e)),
        };
        if pinned_leaf.stat().ok().as_ref() != Some(&expected_stamp.stat)
            || capture_entry_stamp(dir_fd, leaf_name).as_ref() != Some(expected_stamp)
        {
            return Ok(Some(changed_outcome(*any_deleted)));
        }
        if !pauses.leaf_quarantine {
            pauses.leaf_quarantine = true;
            crate::testhook::pause("before_leaf_quarantine");
        }
        match qbox.quarantine_and_remove_leaf(
            disk,
            dir_fd,
            leaf_name,
            expected_stamp,
            pinned_leaf,
        )? {
            ItemDeleteResult::Deleted => {
                *any_deleted = true;
                if !pauses.mid_delete {
                    pauses.mid_delete = true;
                    crate::testhook::pause("mid_verified_delete");
                }
            }
            ItemDeleteResult::MissingBeforeQuarantine => {
                return Ok(Some(changed_outcome(*any_deleted)));
            }
            ItemDeleteResult::MismatchedAndPreserved => {
                return Ok(Some(DeleteOutcome::ChangedMidDelete));
            }
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn delete_finished_dir(
    disk: &PinnedDisk,
    qbox: &QuarantineBox,
    finished: DeleteFrame,
    parent_fd: &DirFd,
    root_name: &OsStr,
    stack: &[DeleteFrame],
    tree: &VerifiedTree,
    any_deleted: &mut bool,
    pauses: &mut PauseState,
) -> Result<Option<DeleteOutcome>, RemoveError> {
    let expected_id = tree.nodes[finished.node_idx].id;
    let Ok(dir_st) = finished.dir_fd.stat() else {
        return Ok(Some(changed_outcome(*any_deleted)));
    };
    if !dir_st.is_dir()
        || dir_st.dev != tree.root_dev
        || dir_st.identity() != expected_id
        || !finished
            .dir_fd
            .read_entries()
            .is_ok_and(|entries| entries.is_empty())
    {
        return Ok(Some(changed_outcome(*any_deleted)));
    }

    let (src_fd, target_name, is_root, prefix) = match finished.name_in_parent {
        Some(child_name) => (
            &stack.last().expect("parent frame exists").dir_fd,
            child_name,
            false,
            "replaced-dir-",
        ),
        None => (parent_fd, root_name.to_os_string(), true, "replaced-root-"),
    };

    if !src_fd
        .stat_entry(&target_name)
        .is_ok_and(|st| st.is_dir() && st.dev == tree.root_dev && st.identity() == expected_id)
    {
        return Ok(Some(changed_outcome(*any_deleted)));
    }

    if is_root {
        crate::testhook::pause("before_root_quarantine");
    } else if !pauses.subdir_quarantine {
        pauses.subdir_quarantine = true;
        crate::testhook::pause("before_subdir_quarantine");
    }

    // 将 `finished.dir_fd` 持续持有到隔离后身份核验完成，阻止 `rmdir+mkdir` 复用目录 inode 号。
    match qbox.quarantine_and_remove_dir(
        disk,
        src_fd,
        &target_name,
        tree.root_dev,
        expected_id,
        prefix,
        finished.dir_fd,
    )? {
        ItemDeleteResult::Deleted => {
            *any_deleted = true;
            Ok(None)
        }
        ItemDeleteResult::MissingBeforeQuarantine => {
            if is_root {
                Err(RemoveError::UnsafePath(
                    "staging 根目录在原子隔离前意外消失，中止清理".into(),
                ))
            } else {
                Ok(Some(changed_outcome(*any_deleted)))
            }
        }
        ItemDeleteResult::MismatchedAndPreserved => {
            if is_root {
                Ok(Some(DeleteOutcome::RootReplacedAndPreserved))
            } else {
                Ok(Some(DeleteOutcome::ChangedMidDelete))
            }
        }
    }
}

/// 相对已钉住的 `parent_fd` 删除单个已复核目录 `root_name`：
/// 先做零删除全树复核，再自底向上对每个叶子、子目录和根目录统一执行
/// “原子 `RENAME_NOREPLACE` 隔离 -> 隔离位置身份核对 -> 相符删除 / 不符保全至 `preserved/`”。
pub(crate) fn remove_verified_tree(
    disk: &PinnedDisk,
    qbox: &QuarantineBox,
    parent_fd: &DirFd,
    root_name: &OsStr,
    tree: &VerifiedTree,
) -> Result<DeleteOutcome, RemoveError> {
    let root_fd = match parent_fd.open_dir(root_name) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound || is_symlink_or_not_dir_error(&e) => {
            return Ok(DeleteOutcome::ChangedBeforeDelete);
        }
        Err(e) => return Err(RemoveError::Io(e)),
    };
    let root_stat = root_fd.stat().map_err(RemoveError::Io)?;
    if !root_stat.is_dir() || root_stat.dev != tree.root_dev || root_stat.identity() != tree.root_id
    {
        return Ok(DeleteOutcome::ChangedBeforeDelete);
    }
    if !verify_tree_before_delete(&root_fd, tree) {
        return Ok(DeleteOutcome::ChangedBeforeDelete);
    }

    let mut stack = vec![DeleteFrame {
        dir_fd: root_fd,
        node_idx: 0,
        next_sub: 0,
        name_in_parent: None,
    }];
    let mut any_deleted = false;
    let mut pauses = PauseState::default();

    while let Some(frame) = stack.last_mut() {
        let node = &tree.nodes[frame.node_idx];
        if frame.next_sub < node.subdirs.len() {
            let (sub_name, sub_idx) = &node.subdirs[frame.next_sub];
            frame.next_sub += 1;
            let sub_fd = match frame.dir_fd.open_dir(sub_name) {
                Ok(fd) => fd,
                Err(e) if e.kind() == ErrorKind::NotFound || is_symlink_or_not_dir_error(&e) => {
                    return Ok(changed_outcome(any_deleted));
                }
                Err(e) => return Err(RemoveError::Io(e)),
            };
            let sub_st = sub_fd.stat().map_err(RemoveError::Io)?;
            if !sub_st.is_dir()
                || sub_st.dev != tree.root_dev
                || sub_st.identity() != tree.nodes[*sub_idx].id
            {
                return Ok(changed_outcome(any_deleted));
            }
            stack.push(DeleteFrame {
                dir_fd: sub_fd,
                node_idx: *sub_idx,
                next_sub: 0,
                name_in_parent: Some(sub_name.clone()),
            });
            continue;
        }

        if let Some(early) = delete_frame_leaves(
            disk,
            qbox,
            &frame.dir_fd,
            node,
            &mut any_deleted,
            &mut pauses,
        )? {
            return Ok(early);
        }

        let finished = stack.pop().expect("non-empty delete stack");
        if let Some(early) = delete_finished_dir(
            disk,
            qbox,
            finished,
            parent_fd,
            root_name,
            &stack,
            tree,
            &mut any_deleted,
            &mut pauses,
        )? {
            return Ok(early);
        }
    }

    Ok(DeleteOutcome::Deleted)
}

struct TrashFrame {
    dir_fd: DirFd,
    pending_subdirs: Vec<OsString>,
    name_in_parent: Option<OsString>,
}

fn drain_trash_leaves(dir_fd: &DirFd, trash_dev: u64) -> Result<Vec<OsString>, RemoveError> {
    let entries = dir_fd.read_entries().map_err(RemoveError::Io)?;
    let mut subdirs = Vec::new();
    for name in entries {
        let st = match dir_fd.stat_entry(&name) {
            Ok(st) => st,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(RemoveError::Io(e)),
        };
        if st.kind == EntryType::Dir {
            if st.dev != trash_dev {
                return Err(RemoveError::UnsafePath(format!(
                    "trash 内发现跨文件系统挂载点，拒绝清理：{:?}",
                    name
                )));
            }
            subdirs.push(name);
        } else {
            match dir_fd.unlink_file(&name) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(RemoveError::Io(e)),
            }
        }
    }
    Ok(subdirs)
}

/// 严格 O(N) 清空已钉住的 `trash/` 目录内容（不删 `trash/` 本身）：
/// 仅沿真实父子 `DirFd` 推进，不回扫兄弟目录，不跟软链接，遇跨文件系统挂载或软链接替换立刻失败关闭。
pub(crate) fn empty_dir_contents_pinned(trash_fd: &DirFd) -> Result<(), RemoveError> {
    let trash_stat = trash_fd.stat().map_err(RemoveError::Io)?;
    if !trash_stat.is_dir() {
        return Err(RemoveError::UnsafePath("trash 句柄不是真实目录".into()));
    }
    let trash_dev = trash_stat.dev;
    let root_clone = trash_fd.try_clone().map_err(RemoveError::Io)?;
    let root_subdirs = drain_trash_leaves(&root_clone, trash_dev)?;
    let mut stack = vec![TrashFrame {
        dir_fd: root_clone,
        pending_subdirs: root_subdirs,
        name_in_parent: None,
    }];

    while let Some(frame) = stack.last_mut() {
        if let Some(sub_name) = frame.pending_subdirs.pop() {
            let sub_fd = match frame.dir_fd.open_dir(&sub_name) {
                Ok(fd) => fd,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) if is_symlink_or_not_dir_error(&e) => {
                    return Err(RemoveError::UnsafePath(format!(
                        "trash 子项已被替换为软链接或非目录，中止清理：{:?}",
                        sub_name
                    )));
                }
                Err(e) => return Err(RemoveError::Io(e)),
            };
            let sub_stat = sub_fd.stat().map_err(RemoveError::Io)?;
            if sub_stat.dev != trash_dev {
                return Err(RemoveError::UnsafePath(format!(
                    "trash 内发现跨文件系统挂载点，拒绝清理：{:?}",
                    sub_name
                )));
            }
            let sub_pending = drain_trash_leaves(&sub_fd, trash_dev)?;
            stack.push(TrashFrame {
                dir_fd: sub_fd,
                pending_subdirs: sub_pending,
                name_in_parent: Some(sub_name),
            });
            continue;
        }

        let finished = stack.pop().expect("non-empty trash stack");
        drop(finished.dir_fd);
        if let Some(name_in_parent) = finished.name_in_parent {
            let parent = &stack.last().expect("parent trash frame exists").dir_fd;
            match parent.unlink_dir(&name_in_parent) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) if is_symlink_or_not_dir_error(&e) => {
                    return Err(RemoveError::UnsafePath(format!(
                        "trash 子目录已被替换，中止清理：{:?}",
                        name_in_parent
                    )));
                }
                Err(e) => return Err(RemoveError::Io(e)),
            }
        }
    }
    Ok(())
}
