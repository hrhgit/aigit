//! 目录句柄相对的安全缓存删除与 `staging/` / `quarantine/` / `trash/` / `preserved/` 管理。
//!
//! 缓存根经 `renameat2(RENAME_NOREPLACE)` 移入独立 `staging/` 后完整复核；
//! 逐项删除时，每个叶子、子目录和 `staging` 根目录都先以 `RENAME_NOREPLACE` 原子移入
//! `disk/quarantine/<q-slot>` 私有目录并在隔离位置复核预期身份，仅核对通过的对象才可删除；
//! 身份不符、中断遗留以及任何错误码下的回滚失败一律迁入持久 `preserved/`，绝不自动清空；
//! 跨文件系统（`EXDEV`）无法原子隔离时明确 fail-closed 保留源项并记入失败结果与 `state.json`。

mod disk;
mod quarantine;
mod tree;

pub use self::disk::empty_trash;
pub(crate) use self::disk::{PinnedDisk, RemoveError, map_error, unique_slot_in};
pub(crate) use self::quarantine::{ItemDeleteResult, QuarantineBox};
pub(crate) use self::tree::{EntryStamp, VerifiedTree, capture_entry_stamp};

use self::disk::classify_dir_err;
use self::tree::{DeleteOutcome, remove_verified_tree};
use crate::prune_guard::strip_trailing_sep;
use aigit_plugin_kit::platform::{DirFd, FileIdentity, is_symlink_or_not_dir_error};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// 实际采用的删除方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMethod {
    ViaTrash,
    AlreadyGone,
    Changed,
}

pub(crate) struct RemoveContext<'a> {
    pub cache_path: &'a Path,
    pub expected_ids: &'a [FileIdentity],
    pub worktree_guard_ok: &'a dyn Fn() -> bool,
    pub pre_tag_ok: &'a dyn Fn(&DirFd) -> bool,
    pub verify_tree: &'a dyn Fn(&DirFd, &OsStr, &Path) -> Option<VerifiedTree>,
}

/// 删掉一块缓存（供独立调用方使用）：先钉住 `disk` 目录与目标父目录，
/// 经 `staging/` 与 `quarantine/` 复核后再用目录句柄逐项删除；遇并发替换、跨设备或路径不安全时失败关闭。
pub fn remove_cache(cache_path: &Path, trash_dir: &Path) -> io::Result<RemoveMethod> {
    let clean_trash = strip_trailing_sep(trash_dir);
    let Some(state_dir) = clean_trash.parent() else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("trash 路径缺少父目录：{}", trash_dir.display()),
        ));
    };
    let disk = PinnedDisk::open_or_create(state_dir).map_err(RemoveError::into_io)?;
    remove_cache_in_disk(&disk, cache_path).map_err(RemoveError::into_io)
}

pub(crate) fn remove_cache_in_disk(
    disk: &PinnedDisk,
    cache_path: &Path,
) -> Result<RemoveMethod, RemoveError> {
    let clean = strip_trailing_sep(cache_path);
    let (_, expected_ids) = match DirFd::open_absolute(&clean) {
        Ok(pair) => pair,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(RemoveMethod::AlreadyGone),
        Err(e) => return Err(classify_dir_err(e, &clean.display().to_string())),
    };
    let res = remove_cache_verified(
        disk,
        RemoveContext {
            cache_path: &clean,
            expected_ids: &expected_ids,
            worktree_guard_ok: &|| true,
            pre_tag_ok: &|_| true,
            verify_tree: &|parent_fd, name, _| {
                let fd = parent_fd.open_dir(name).ok()?;
                VerifiedTree::capture(&fd)
            },
        },
    )?;
    if res == RemoveMethod::Changed {
        return Err(RemoveError::UnsafePath(
            "缓存或上层目录在删除期间发生变化，已保留并中止删除".into(),
        ));
    }
    Ok(res)
}

struct PinnedTarget {
    cache_parent_fd: DirFd,
    cache_name: OsString,
    /// 持续钉住原缓存根 inode，阻止 `before_cache_rename` 窗口内 `rmdir+mkdir` 复用原 inode 号。
    cache_fd: Option<DirFd>,
    staging_fd: DirFd,
    staging_path: PathBuf,
    staging_ids: Vec<FileIdentity>,
    slot: OsString,
}

enum PinOutcome {
    Ready(PinnedTarget),
    Short(RemoveMethod),
}

fn pin_and_precheck(
    disk: &PinnedDisk,
    ctx: &RemoveContext<'_>,
    expected_parent_ids: &[FileIdentity],
    expected_root_id: FileIdentity,
) -> Result<PinOutcome, RemoveError> {
    let (cache_parent_fd, cache_name, parent_ids) =
        match DirFd::open_parent_and_name(ctx.cache_path) {
            Ok(triple) => triple,
            Err(e) if e.kind() == ErrorKind::NotFound || is_symlink_or_not_dir_error(&e) => {
                return Ok(PinOutcome::Short(RemoveMethod::Changed));
            }
            Err(e) => return Err(RemoveError::Io(e)),
        };
    if parent_ids != expected_parent_ids {
        return Ok(PinOutcome::Short(RemoveMethod::Changed));
    }
    if !disk.matches_path_now() {
        return Err(RemoveError::UnsafePath(format!(
            "disk 目录链已变化：{}",
            disk.path.display()
        )));
    }
    let staging_fd = disk
        .fd
        .ensure_dir(OsStr::new("staging"))
        .map_err(|e| classify_dir_err(e, "disk/staging"))?;
    let staging_path = disk.path.join("staging");
    let (_, staging_ids) = DirFd::open_absolute(&staging_path)
        .map_err(|e| classify_dir_err(e, &staging_path.display().to_string()))?;
    // 移出缓存前先确认私有 quarantine 根安全可写，避免不安全隔离路径导致先移后卡。
    let _ = disk
        .fd
        .ensure_private_dir(OsStr::new("quarantine"))
        .map_err(|e| classify_dir_err(e, "disk/quarantine"))?;

    let cache_fd = match cache_parent_fd.open_dir(&cache_name) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(PinOutcome::Short(
                if parent_path_matches(ctx.cache_path, expected_parent_ids) {
                    RemoveMethod::AlreadyGone
                } else {
                    RemoveMethod::Changed
                },
            ));
        }
        Err(e) if is_symlink_or_not_dir_error(&e) => {
            return Ok(PinOutcome::Short(RemoveMethod::Changed));
        }
        Err(e) => return Err(RemoveError::Io(e)),
    };
    let root_stat = cache_fd.stat().map_err(RemoveError::Io)?;
    if !root_stat.is_dir()
        || root_stat.identity() != expected_root_id
        || !(ctx.pre_tag_ok)(&cache_fd)
        || !(ctx.worktree_guard_ok)()
    {
        return Ok(PinOutcome::Short(RemoveMethod::Changed));
    }
    let slot = unique_slot_in(&staging_fd, "")?;
    Ok(PinOutcome::Ready(PinnedTarget {
        cache_parent_fd,
        cache_name,
        cache_fd: Some(cache_fd),
        staging_fd,
        staging_path,
        staging_ids,
        slot,
    }))
}

/// 经已钉住 `DirFd` + `staging/` + `quarantine/` + `renameat2(RENAME_NOREPLACE)` 的完整删除流程。
pub(crate) fn remove_cache_verified(
    disk: &PinnedDisk,
    ctx: RemoveContext<'_>,
) -> Result<RemoveMethod, RemoveError> {
    if ctx.expected_ids.len() < 2 {
        return Ok(RemoveMethod::Changed);
    }
    let expected_parent_ids = &ctx.expected_ids[..ctx.expected_ids.len() - 1];
    let expected_root_id = *ctx.expected_ids.last().expect("len >= 2");

    let mut target = match pin_and_precheck(disk, &ctx, expected_parent_ids, expected_root_id)? {
        PinOutcome::Ready(t) => t,
        PinOutcome::Short(method) => return Ok(method),
    };
    crate::testhook::pause("before_cache_rename");

    // 相对两个已钉住目录句柄执行 `renameat2(RENAME_NOREPLACE)`：
    // 即使 `before_cache_rename` 之后原工作目录或父目录被换成外部软链接，也不会触及外部目标。
    match target.cache_parent_fd.rename_noreplace(
        &target.cache_name,
        &target.staging_fd,
        &target.slot,
    ) {
        Ok(()) => finish_staged(
            disk,
            &mut target,
            ctx.cache_path,
            expected_parent_ids,
            expected_root_id,
            ctx.worktree_guard_ok,
            ctx.verify_tree,
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if !staging_path_matches(disk, &target.staging_path, &target.staging_ids) {
                return Err(RemoveError::UnsafePath(format!(
                    "staging 目录链已变化：{}",
                    target.staging_path.display()
                )));
            }
            if parent_path_matches(ctx.cache_path, expected_parent_ids) {
                Ok(RemoveMethod::AlreadyGone)
            } else {
                Ok(RemoveMethod::Changed)
            }
        }
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            if !staging_path_matches(disk, &target.staging_path, &target.staging_ids) {
                return Err(RemoveError::UnsafePath(format!(
                    "staging 目录链在跨文件系统判定时已变化：{}",
                    target.staging_path.display()
                )));
            }
            // 跨设备无法用 renameat2 原子隔离到 pinned disk 下的私有命名空间，
            // 绝不退回到存在同目录 TOCTOU 窗口的原地删除，明确 fail-closed 保留源项。
            Err(RemoveError::Io(io::Error::new(
                ErrorKind::CrossesDevices,
                format!(
                    "缓存与 disk/staging 不在同一文件系统（EXDEV），无法原子隔离复核，已保留：{}",
                    ctx.cache_path.display()
                ),
            )))
        }
        Err(e) => {
            if !staging_path_matches(disk, &target.staging_path, &target.staging_ids) {
                return Err(RemoveError::UnsafePath(format!(
                    "staging 目录链已变化：{}",
                    target.staging_path.display()
                )));
            }
            Err(RemoveError::Io(e))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_staged(
    disk: &PinnedDisk,
    target: &mut PinnedTarget,
    cache_path: &Path,
    expected_parent_ids: &[FileIdentity],
    expected_root_id: FileIdentity,
    worktree_guard_ok: &dyn Fn() -> bool,
    verify_tree: &dyn Fn(&DirFd, &OsStr, &Path) -> Option<VerifiedTree>,
) -> Result<RemoveMethod, RemoveError> {
    crate::testhook::failpoint("after_cache_rename");
    crate::testhook::pause("after_cache_rename_before_verify");

    if !staging_path_matches(disk, &target.staging_path, &target.staging_ids) {
        return Err(RemoveError::UnsafePath(format!(
            "staging 路径或其上层目录在移动后被替换，停止删除：{}",
            target.staging_path.display()
        )));
    }
    if !staged_entry_matches(&target.staging_fd, &target.slot, expected_root_id) {
        // `before_cache_rename` 窗口内源父目录同名条目被替换并移入 staging：绝不删除，原样保全至 preserved/。
        preserve_any_from_staging(
            &disk.fd,
            &target.staging_fd,
            &target.slot,
            "replaced-cache-",
        )?;
        let _ = target.cache_fd.take();
        return Ok(RemoveMethod::Changed);
    }
    // 身份复核通过后即可释放原缓存根预钉住句柄。
    let _ = target.cache_fd.take();

    if !parent_path_matches(cache_path, expected_parent_ids) || !worktree_guard_ok() {
        rollback_or_preserve(&disk.fd, target, expected_root_id)?;
        return Ok(RemoveMethod::Changed);
    }

    let staged_abs = target.staging_path.join(&target.slot);
    let Some(verified) = verify_tree(&target.staging_fd, &target.slot, &staged_abs)
        .filter(|t| t.root_id == expected_root_id)
    else {
        rollback_or_preserve(&disk.fd, target, expected_root_id)?;
        return Ok(RemoveMethod::Changed);
    };

    crate::testhook::pause("after_verify_before_delete");
    if !staging_path_matches(disk, &target.staging_path, &target.staging_ids) {
        return Err(RemoveError::UnsafePath(format!(
            "staging 路径在删除前被替换，停止删除：{}",
            target.staging_path.display()
        )));
    }
    if !staged_entry_matches(&target.staging_fd, &target.slot, expected_root_id) {
        return Err(RemoveError::UnsafePath(format!(
            "staging 中的目标目录在删除前被替换，停止删除：{:?}",
            target.slot
        )));
    }

    let qbox = match QuarantineBox::create(disk) {
        Ok(q) => q,
        Err(e @ RemoveError::UnsafePath(_)) => return Err(e),
        Err(RemoveError::Io(e)) => {
            let _ = rollback_or_preserve(&disk.fd, target, expected_root_id);
            return Err(RemoveError::Io(e));
        }
    };

    match remove_verified_tree(disk, &qbox, &target.staging_fd, &target.slot, &verified) {
        Ok(DeleteOutcome::Deleted) => {
            qbox.cleanup_or_preserve(&disk.fd)?;
            Ok(RemoveMethod::ViaTrash)
        }
        Ok(DeleteOutcome::ChangedBeforeDelete) => {
            qbox.cleanup_or_preserve(&disk.fd)?;
            rollback_or_preserve(&disk.fd, target, expected_root_id)?;
            Ok(RemoveMethod::Changed)
        }
        Ok(DeleteOutcome::ChangedMidDelete) => {
            qbox.cleanup_or_preserve(&disk.fd)?;
            preserve_from_staging(&disk.fd, &target.staging_fd, &target.slot, expected_root_id)?;
            Ok(RemoveMethod::Changed)
        }
        Ok(DeleteOutcome::RootReplacedAndPreserved) => {
            qbox.cleanup_or_preserve(&disk.fd)?;
            Ok(RemoveMethod::Changed)
        }
        Err(e @ RemoveError::UnsafePath(_)) => Err(e),
        Err(RemoveError::Io(e)) => {
            let _ = qbox.cleanup_or_preserve(&disk.fd);
            let _ =
                preserve_any_from_staging(&disk.fd, &target.staging_fd, &target.slot, "failed-");
            Err(RemoveError::Io(e))
        }
    }
}

/// 尝试经已钉住的原父目录句柄用 `renameat2(RENAME_NOREPLACE)` 无覆盖放回；
/// 遇到任何错误码（含 `AlreadyExists`/`NotFound`/`NotADirectory`/`CrossesDevices` 等）均转入持久 `preserved/`。
fn rollback_or_preserve(
    disk_fd: &DirFd,
    target: &PinnedTarget,
    expected_root_id: FileIdentity,
) -> Result<(), RemoveError> {
    if !staged_entry_matches(&target.staging_fd, &target.slot, expected_root_id) {
        return Err(RemoveError::UnsafePath(format!(
            "回滚前 staging 条目身份异常，拒绝移动：{:?}",
            target.slot
        )));
    }
    match target.staging_fd.rename_noreplace(
        &target.slot,
        &target.cache_parent_fd,
        &target.cache_name,
    ) {
        Ok(()) => Ok(()),
        Err(_) => {
            preserve_from_staging(disk_fd, &target.staging_fd, &target.slot, expected_root_id)
        }
    }
}

fn preserve_from_staging(
    disk_fd: &DirFd,
    staging_fd: &DirFd,
    slot: &OsStr,
    expected_root_id: FileIdentity,
) -> Result<(), RemoveError> {
    if !staged_entry_matches(staging_fd, slot, expected_root_id) {
        return Err(RemoveError::UnsafePath(format!(
            "保留前 staging 条目身份异常，拒绝移动：{:?}",
            slot
        )));
    }
    preserve_any_from_staging(disk_fd, staging_fd, slot, "changed-")
}

fn preserve_any_from_staging(
    disk_fd: &DirFd,
    staging_fd: &DirFd,
    slot: &OsStr,
    prefix: &str,
) -> Result<(), RemoveError> {
    let preserved_fd = disk_fd
        .ensure_dir(OsStr::new("preserved"))
        .map_err(|e| classify_dir_err(e, "disk/preserved"))?;
    let dst = unique_slot_in(&preserved_fd, prefix)?;
    match staging_fd.rename_noreplace(slot, &preserved_fd, &dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RemoveError::Io(e)),
    }
}

fn staged_entry_matches(staging_fd: &DirFd, slot: &OsStr, expected_root_id: FileIdentity) -> bool {
    staging_fd
        .stat_entry(slot)
        .is_ok_and(|st| st.is_dir() && st.identity() == expected_root_id)
}

fn staging_path_matches(
    disk: &PinnedDisk,
    staging_path: &Path,
    staging_ids: &[FileIdentity],
) -> bool {
    disk.matches_path_now()
        && DirFd::open_absolute(staging_path).is_ok_and(|(_, ids)| ids.as_slice() == staging_ids)
}

fn parent_path_matches(cache_path: &Path, expected_parent_ids: &[FileIdentity]) -> bool {
    DirFd::open_parent_and_name(cache_path)
        .is_ok_and(|(_, _, ids)| ids.as_slice() == expected_parent_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[cfg(target_os = "linux")]
    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aigit-disk-remove-{tag}-{}-{}",
            std::process::id(),
            disk::SLOT_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn empty_trash_and_remove_cache_refuse_symlinked_trash_staging_and_quarantine() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let root = tmp_root("trash-link");
        let outside = root.join("outside");
        fs::create_dir_all(outside.join("nested")).unwrap();
        fs::write(outside.join("nested/keep.txt"), "keep").unwrap();

        let disk_dir = root.join("disk");
        fs::create_dir_all(&disk_dir).unwrap();
        let trash_link = disk_dir.join("trash");
        symlink(&outside, &trash_link).unwrap();

        assert!(empty_trash(&trash_link).is_err());
        let pinned = PinnedDisk::open_or_create(&disk_dir).unwrap();
        assert!(matches!(
            pinned.prepare_workspace(),
            Err(RemoveError::UnsafePath(_))
        ));
        assert_eq!(
            fs::read_to_string(outside.join("nested/keep.txt")).unwrap(),
            "keep"
        );

        fs::remove_file(&trash_link).unwrap();
        for dir_name in ["staging", "quarantine"] {
            symlink(&outside, disk_dir.join(dir_name)).unwrap();
            assert!(matches!(
                pinned.prepare_workspace(),
                Err(RemoveError::UnsafePath(_))
            ));
            let cache = root.join(format!("cache-{dir_name}"));
            fs::create_dir_all(&cache).unwrap();
            fs::write(cache.join("a.bin"), b"1").unwrap();
            assert!(remove_cache(&cache, &trash_link).is_err());
            assert!(cache.join("a.bin").is_file());
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
            fs::remove_file(disk_dir.join(dir_name)).unwrap();
        }

        let real_trash = root.join("real-disk/trash");
        let leftover = real_trash.join("leftover");
        fs::create_dir_all(&leftover).unwrap();
        symlink(&outside, leftover.join("link-out")).unwrap();
        symlink(&outside, real_trash.join("top-link")).unwrap();
        empty_trash(&real_trash).unwrap();
        assert_eq!(fs::read_dir(&real_trash).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(outside.join("nested/keep.txt")).unwrap(),
            "keep"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preserve_from_staging_refuses_symlinked_preserved_dir() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let root = tmp_root("preserved-link");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();

        let disk_dir = root.join("disk");
        let staging_dir = disk_dir.join("staging");
        let staged = staging_dir.join("item-1");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("a.bin"), b"data").unwrap();
        symlink(&outside, disk_dir.join("preserved")).unwrap();

        let disk = PinnedDisk::open_or_create(&disk_dir).unwrap();
        let staging_fd = disk.fd.open_dir(OsStr::new("staging")).unwrap();
        let id = staging_fd
            .stat_entry(OsStr::new("item-1"))
            .unwrap()
            .identity();
        assert!(matches!(
            preserve_from_staging(&disk.fd, &staging_fd, OsStr::new("item-1"), id),
            Err(RemoveError::UnsafePath(_))
        ));
        assert!(staged.join("a.bin").is_file());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&root);
    }
}
