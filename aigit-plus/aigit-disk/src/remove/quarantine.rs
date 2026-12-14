//! 私有隔离命名空间（`disk/quarantine/<q-slot>`）：
//!
//! 所有叶子、子目录和 `staging` 根目录在删除前，必须先经已钉住父目录句柄通过
//! `renameat2(RENAME_NOREPLACE)` 原子移入当前轮独占的 `0o700` 隔离目录，再在隔离目录内核对
//! 预期身份（`kind`/`dev`/`ino`/元数据）。核对不符时绝不删除，原样以 `RENAME_NOREPLACE`
//! 迁入持久 `preserved/`；仅核对通过的对象才在私有隔离目录内 `unlinkat` 删除。

use super::disk::{PinnedDisk, RemoveError, classify_dir_err, unique_slot_in};
use super::tree::EntryStamp;
use aigit_plugin_kit::platform::{
    DirFd, EntryType, FileIdentity, PinnedNode, is_symlink_or_not_dir_error,
};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::PathBuf;

/// 单次已核实树删除独占的 `0o700` 私有隔离目录。
pub(crate) struct QuarantineBox {
    root_fd: DirFd,
    root_path: PathBuf,
    root_ids: Vec<FileIdentity>,
    pub fd: DirFd,
    slot_name: OsString,
    box_id: FileIdentity,
}

/// 单个条目经“原子隔离 -> 身份复核 -> 删除或保全”后的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemDeleteResult {
    Deleted,
    MissingBeforeQuarantine,
    MismatchedAndPreserved,
}

impl QuarantineBox {
    pub(crate) fn create(disk: &PinnedDisk) -> Result<Self, RemoveError> {
        if !disk.matches_path_now() {
            return Err(RemoveError::UnsafePath(format!(
                "创建隔离目录前 disk 目录链已变化：{}",
                disk.path.display()
            )));
        }
        let root_fd = disk
            .fd
            .ensure_private_dir(OsStr::new("quarantine"))
            .map_err(|e| classify_dir_err(e, "disk/quarantine"))?;
        let root_path = disk.path.join("quarantine");
        let (_, root_ids) = DirFd::open_absolute(&root_path)
            .map_err(|e| classify_dir_err(e, &root_path.display().to_string()))?;
        let root_dev = root_fd.stat().map_err(RemoveError::Io)?.dev;

        let slot_name = unique_slot_in(&root_fd, "q-")?;
        let fd = root_fd
            .create_private_dir(&slot_name)
            .map_err(|e| classify_dir_err(e, "disk/quarantine 槽位"))?;
        let box_st = fd.stat().map_err(RemoveError::Io)?;
        if !box_st.is_dir() || box_st.dev != root_dev {
            return Err(RemoveError::UnsafePath(
                "隔离槽位不是同文件系统真实目录，拒绝删除".into(),
            ));
        }
        Ok(Self {
            root_fd,
            root_path,
            root_ids,
            fd,
            slot_name,
            box_id: box_st.identity(),
        })
    }

    pub(crate) fn matches_path_now(&self, disk: &PinnedDisk) -> bool {
        disk.matches_path_now()
            && DirFd::open_absolute(&self.root_path).is_ok_and(|(_, ids)| ids == self.root_ids)
            && self
                .root_fd
                .stat_entry(&self.slot_name)
                .is_ok_and(|st| st.is_dir() && st.identity() == self.box_id)
    }

    pub(crate) fn preserve_token(
        &self,
        disk_fd: &DirFd,
        token: &OsStr,
        prefix: &str,
    ) -> Result<(), RemoveError> {
        let preserved_fd = disk_fd
            .ensure_dir(OsStr::new("preserved"))
            .map_err(|e| classify_dir_err(e, "disk/preserved"))?;
        let dst = unique_slot_in(&preserved_fd, prefix)?;
        self.fd
            .rename_noreplace(token, &preserved_fd, &dst)
            .map_err(RemoveError::Io)
    }

    /// 结束隔离会话：若空则原子删掉独占槽位；若残留任何未预期条目，完整迁入持久 `preserved/`。
    pub(crate) fn cleanup_or_preserve(self, disk_fd: &DirFd) -> Result<(), RemoveError> {
        drop(self.fd);
        match self.root_fd.unlink_dir(&self.slot_name) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => {
                let preserved_fd = disk_fd
                    .ensure_dir(OsStr::new("preserved"))
                    .map_err(|e| classify_dir_err(e, "disk/preserved"))?;
                let dst = unique_slot_in(&preserved_fd, "quarantined-")?;
                match self
                    .root_fd
                    .rename_noreplace(&self.slot_name, &preserved_fd, &dst)
                {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(RemoveError::Io(e)),
                }
            }
        }
    }

    /// 叶子条目：在 `pinned_leaf` 持着原 inode 引用（阻止内核复用 inode 号）期间，
    /// 原子隔离到私有 `q-slot` -> 在隔离位置复核 `kind/dev/ino/len/mtime/link_target`
    /// -> 不符则完整保全到 `preserved/`，相符才释放钉住句柄并在隔离位置 `unlink_file`。
    pub(super) fn quarantine_and_remove_leaf(
        &self,
        disk: &PinnedDisk,
        src_fd: &DirFd,
        name: &OsStr,
        expected: &EntryStamp,
        pinned_leaf: PinnedNode,
    ) -> Result<ItemDeleteResult, RemoveError> {
        let token = unique_slot_in(&self.fd, "leaf-")?;
        match src_fd.rename_noreplace(name, &self.fd, &token) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(ItemDeleteResult::MissingBeforeQuarantine);
            }
            Err(e) => return Err(RemoveError::Io(e)),
        }
        crate::testhook::failpoint("after_item_quarantine");

        if !self.matches_path_now(disk) {
            return Err(RemoveError::UnsafePath(
                "quarantine 目录链在隔离叶子后发生变化，停止删除".into(),
            ));
        }
        if !entry_matches_after_rename(&self.fd, &token, expected) {
            self.preserve_token(&disk.fd, &token, "replaced-leaf-")?;
            drop(pinned_leaf);
            return Ok(ItemDeleteResult::MismatchedAndPreserved);
        }
        drop(pinned_leaf);
        match self.fd.unlink_file(&token) {
            Ok(()) => Ok(ItemDeleteResult::Deleted),
            Err(e) if e.kind() == ErrorKind::IsADirectory => {
                self.preserve_token(&disk.fd, &token, "replaced-leaf-")?;
                Ok(ItemDeleteResult::MismatchedAndPreserved)
            }
            Err(e) => Err(RemoveError::Io(e)),
        }
    }

    /// 子目录或 `staging` 根目录：在 `pinned_dir` 持着原目录 inode 引用（阻止内核复用 inode 号）期间，
    /// 原子隔离到私有 `q-slot` -> 无跟随打开并核对 `dev/ino` 且为空
    /// -> 不符（文件/软链接/新目录/非空目录）则完整保全到 `preserved/`，相符才释放钉住句柄并 `unlink_dir`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn quarantine_and_remove_dir(
        &self,
        disk: &PinnedDisk,
        src_fd: &DirFd,
        name: &OsStr,
        expected_dev: u64,
        expected_id: FileIdentity,
        preserve_prefix: &str,
        pinned_dir: DirFd,
    ) -> Result<ItemDeleteResult, RemoveError> {
        let token = unique_slot_in(&self.fd, "dir-")?;
        match src_fd.rename_noreplace(name, &self.fd, &token) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(ItemDeleteResult::MissingBeforeQuarantine);
            }
            Err(e) => return Err(RemoveError::Io(e)),
        }
        crate::testhook::failpoint("after_item_quarantine");

        if !self.matches_path_now(disk) {
            return Err(RemoveError::UnsafePath(
                "quarantine 目录链在隔离目录后发生变化，停止删除".into(),
            ));
        }
        if !dir_matches_after_rename(&self.fd, &token, expected_dev, expected_id) {
            self.preserve_token(&disk.fd, &token, preserve_prefix)?;
            drop(pinned_dir);
            return Ok(ItemDeleteResult::MismatchedAndPreserved);
        }
        drop(pinned_dir);
        match self.fd.unlink_dir(&token) {
            Ok(()) => Ok(ItemDeleteResult::Deleted),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
                ) || is_symlink_or_not_dir_error(&e) =>
            {
                self.preserve_token(&disk.fd, &token, preserve_prefix)?;
                Ok(ItemDeleteResult::MismatchedAndPreserved)
            }
            Err(e) => Err(RemoveError::Io(e)),
        }
    }
}

/// Linux `renameat2` 会更新被移动对象的 `st_ctime`，但保持 `kind/dev/ino/len/mtime/link_target` 不变。
fn entry_matches_after_rename(dir: &DirFd, name: &OsStr, expected: &EntryStamp) -> bool {
    let Ok(st) = dir.stat_entry(name) else {
        return false;
    };
    if st.kind == EntryType::Dir
        || st.kind != expected.stat.kind
        || st.dev != expected.stat.dev
        || st.ino != expected.stat.ino
        || st.len != expected.stat.len
        || st.mtime_secs != expected.stat.mtime_secs
        || st.mtime_nsec != expected.stat.mtime_nsec
    {
        return false;
    }
    if st.kind == EntryType::Symlink {
        dir.read_link(name).ok().as_ref() == expected.link_target.as_ref()
    } else {
        expected.link_target.is_none()
    }
}

fn dir_matches_after_rename(
    q_fd: &DirFd,
    token: &OsStr,
    expected_dev: u64,
    expected_id: FileIdentity,
) -> bool {
    let Ok(dir_fd) = q_fd.open_dir(token) else {
        return false;
    };
    let Ok(st) = dir_fd.stat() else {
        return false;
    };
    if !st.is_dir() || st.dev != expected_dev || st.identity() != expected_id {
        return false;
    }
    dir_fd
        .read_entries()
        .is_ok_and(|entries| entries.is_empty())
}
