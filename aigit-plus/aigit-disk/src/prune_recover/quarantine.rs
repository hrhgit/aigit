//! `prune-stage/` 中断记录的原子隔离、逐项删除与异常保全/非覆盖退回。
//!
//! 绝不对未隔离路径执行“校验 -> `remove_dir_all`/`unlink`”。待清理的暂存 run 目录先经
//! `snapshot::capture_verified_run` 钉住全部对象，再以 `renameat2(RENAME_NOREPLACE)` 原子移入
//! 独占 `0o700` 隔离槽（`disk/quarantine/<q-slot>`），在隔离位置完整复核身份和 SHA-256 摘要；
//! 仅全部确认的对象才逐项隔离删除，任何不符零删除并原样保全至 `disk/preserved/`
//! （若 `preserved/` 不可用则非覆盖退回 `prune-stage/`）并写入提示。

use super::batch::rename_into_preserved_noreplace;
use super::snapshot::{VerifiedFilesTree, VerifiedRun, verify_file_in_dir, verify_isolated_run};
use crate::prune_stage::{FILES_SUBDIR, META_NAME, PRESERVED_SUBDIR};
use crate::remove::{ItemDeleteResult, PinnedDisk, QuarantineBox, RemoveError, unique_slot_in};
use aigit_plugin_kit::platform::{
    DirFd, DirStat, FileIdentity, PinnedNode, is_symlink_or_not_dir_error,
};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(super) struct RunCleanupCtx<'a> {
    pub disk: &'a PinnedDisk,
    pub stage_fd: &'a DirFd,
    pub stage_path: &'a Path,
    pub stage_ids: &'a [FileIdentity],
    pub run_name: &'a OsStr,
    pub run_id: &'a str,
    pub require_absent: Option<(&'a Path, &'a Path)>,
}

pub(super) fn is_path_not_found(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

pub(super) fn stage_path_matches(
    disk: &PinnedDisk,
    stage_path: &Path,
    stage_ids: &[FileIdentity],
) -> bool {
    disk.matches_path_now()
        && DirFd::open_absolute(stage_path).is_ok_and(|(_, ids)| ids.as_slice() == stage_ids)
}

/// 将已预检并钉住的暂存 run 原子隔离进 `0o700` 独占槽位，在隔离位置复核身份与摘要；
/// 全部确认后逐项隔离删除，任何不符零删除并原样保全至 `disk/preserved/`（必要时非覆盖退回）并报告。
pub(super) fn quarantine_verify_and_remove_run(
    ctx: &RunCleanupCtx<'_>,
    verified: VerifiedRun,
    notes: &mut Vec<String>,
) {
    crate::testhook::pause("before_prune_quarantine");

    if !stage_path_matches(ctx.disk, ctx.stage_path, ctx.stage_ids) {
        notes.push(format!(
            "恢复清理暂存目录 {} 前 prune-stage 目录链已变化，已停止删除",
            ctx.run_id
        ));
        return;
    }

    let qbox = match QuarantineBox::create(ctx.disk) {
        Ok(q) => q,
        Err(e) => {
            notes.push(format!(
                "恢复清理暂存目录 {} 时无法创建安全隔离槽，已保留原目录：{}",
                ctx.run_id,
                format_remove_err(&e)
            ));
            return;
        }
    };
    let run_token = match unique_slot_in(&qbox.fd, "prune-run-") {
        Ok(t) => t,
        Err(e) => {
            let _ = qbox.cleanup_or_preserve(&ctx.disk.fd);
            notes.push(format!(
                "恢复清理暂存目录 {} 时无法分配隔离槽名，已保留原目录：{}",
                ctx.run_id,
                format_remove_err(&e)
            ));
            return;
        }
    };

    match ctx
        .stage_fd
        .rename_noreplace(ctx.run_name, &qbox.fd, &run_token)
    {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let _ = qbox.cleanup_or_preserve(&ctx.disk.fd);
            return;
        }
        Err(e) => {
            let _ = qbox.cleanup_or_preserve(&ctx.disk.fd);
            notes.push(format!(
                "恢复清理暂存目录 {} 时原子隔离失败，已保留原目录：{e}",
                ctx.run_id
            ));
            return;
        }
    }
    crate::testhook::failpoint("after_prune_quarantine");

    if !qbox.matches_path_now(ctx.disk) {
        notes.push(format!(
            "恢复清理暂存目录 {} 时隔离目录链发生变化，已停止删除并保留隔离内容",
            ctx.run_id
        ));
        return;
    }

    let absent_ok = ctx
        .require_absent
        .is_none_or(|(wt, git_dir)| is_path_not_found(wt) && is_path_not_found(git_dir));
    if !absent_ok || !verify_isolated_run(&qbox.fd, &run_token, &verified) {
        preserve_or_rollback_run_token(ctx, &qbox, &run_token, notes);
        drop(verified);
        let _ = qbox.cleanup_or_preserve(&ctx.disk.fd);
        return;
    }

    if !delete_verified_isolated_run(ctx, &qbox, &run_token, verified, notes) {
        preserve_or_rollback_run_token(ctx, &qbox, &run_token, notes);
    }
    let _ = qbox.cleanup_or_preserve(&ctx.disk.fd);
}

fn delete_verified_isolated_run(
    ctx: &RunCleanupCtx<'_>,
    qbox: &QuarantineBox,
    run_token: &OsStr,
    mut verified: VerifiedRun,
    notes: &mut Vec<String>,
) -> bool {
    let Ok(q_run_fd) = qbox.fd.open_dir(run_token) else {
        return false;
    };
    if let Some(mut tree) = verified.files.take()
        && !delete_files_tree_node(
            ctx.disk,
            qbox,
            &q_run_fd,
            OsStr::new(FILES_SUBDIR),
            &mut tree,
            0,
        )
    {
        return false;
    }
    if let Some(meta) = verified.meta.take()
        && !matches!(
            quarantine_and_remove_verified_file(
                ctx.disk,
                qbox,
                &q_run_fd,
                OsStr::new(META_NAME),
                &meta.stat,
                &meta.digest,
                meta.pinned,
                "replaced-prune-meta-",
            ),
            Ok(ItemDeleteResult::Deleted)
        )
    {
        return false;
    }
    let Ok(st) = q_run_fd.stat() else {
        return false;
    };
    if !st.is_dir()
        || st.dev != verified.run_stat.dev
        || st.ino != verified.run_stat.ino
        || !q_run_fd.read_entries().is_ok_and(|e| e.is_empty())
    {
        return false;
    }
    drop(q_run_fd);
    drop(verified.run_fd.take());

    match qbox.fd.unlink_dir(run_token) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(e) => {
            notes.push(format!(
                "移除已隔离暂存目录 {} 时发现残留或异常，转入保全：{e}",
                ctx.run_id
            ));
            false
        }
    }
}

fn delete_files_tree_node(
    disk: &PinnedDisk,
    qbox: &QuarantineBox,
    parent_fd: &DirFd,
    dir_name: &OsStr,
    tree: &mut VerifiedFilesTree,
    idx: usize,
) -> bool {
    let expected_id = tree.nodes[idx].id;
    let Ok(cur_fd) = parent_fd.open_dir(dir_name) else {
        return false;
    };
    let Ok(st) = cur_fd.stat() else {
        return false;
    };
    if !st.is_dir() || st.dev != tree.root_dev || st.identity() != expected_id {
        return false;
    }

    let subdirs = std::mem::take(&mut tree.nodes[idx].subdirs);
    for (sub_name, sub_idx) in subdirs {
        if !delete_files_tree_node(disk, qbox, &cur_fd, &sub_name, tree, sub_idx) {
            return false;
        }
    }

    let leaves = std::mem::take(&mut tree.nodes[idx].leaves);
    let Ok(mut remaining) = cur_fd.read_entries() else {
        return false;
    };
    remaining.sort();
    if !remaining
        .iter()
        .map(OsString::as_os_str)
        .eq(leaves.iter().map(|l| l.name.as_os_str()))
    {
        return false;
    }

    for leaf in leaves {
        if !matches!(
            quarantine_and_remove_verified_file(
                disk,
                qbox,
                &cur_fd,
                &leaf.name,
                &leaf.stat,
                &leaf.digest,
                leaf.pinned,
                "replaced-prune-leaf-",
            ),
            Ok(ItemDeleteResult::Deleted)
        ) {
            return false;
        }
    }

    if !cur_fd.read_entries().is_ok_and(|e| e.is_empty()) {
        return false;
    }
    drop(cur_fd);
    let Some(pinned_dir) = tree.nodes[idx].dir_fd.take() else {
        return false;
    };
    matches!(
        qbox.quarantine_and_remove_dir(
            disk,
            parent_fd,
            dir_name,
            tree.root_dev,
            expected_id,
            "replaced-prune-dir-",
            pinned_dir,
        ),
        Ok(ItemDeleteResult::Deleted)
    )
}

#[allow(clippy::too_many_arguments)]
fn quarantine_and_remove_verified_file(
    disk: &PinnedDisk,
    qbox: &QuarantineBox,
    src_fd: &DirFd,
    name: &OsStr,
    expected_stat: &DirStat,
    expected_digest: &str,
    pinned_file: PinnedNode,
    preserve_prefix: &str,
) -> Result<ItemDeleteResult, RemoveError> {
    let token = unique_slot_in(&qbox.fd, "file-")?;
    match src_fd.rename_noreplace(name, &qbox.fd, &token) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(ItemDeleteResult::MissingBeforeQuarantine);
        }
        Err(e) => return Err(RemoveError::Io(e)),
    }
    if !qbox.matches_path_now(disk) {
        return Err(RemoveError::UnsafePath(
            "quarantine 目录链在隔离文件后发生变化，停止删除".into(),
        ));
    }
    if !verify_file_in_dir(&qbox.fd, &token, expected_stat, expected_digest) {
        qbox.preserve_token(&disk.fd, &token, preserve_prefix)?;
        drop(pinned_file);
        return Ok(ItemDeleteResult::MismatchedAndPreserved);
    }
    drop(pinned_file);
    match qbox.fd.unlink_file(&token) {
        Ok(()) => Ok(ItemDeleteResult::Deleted),
        Err(e) if e.kind() == ErrorKind::IsADirectory || is_symlink_or_not_dir_error(&e) => {
            qbox.preserve_token(&disk.fd, &token, preserve_prefix)?;
            Ok(ItemDeleteResult::MismatchedAndPreserved)
        }
        Err(e) => Err(RemoveError::Io(e)),
    }
}

fn preserve_or_rollback_run_token(
    ctx: &RunCleanupCtx<'_>,
    qbox: &QuarantineBox,
    run_token: &OsStr,
    notes: &mut Vec<String>,
) {
    if let Ok(preserved_fd) = ctx.disk.fd.ensure_dir(OsStr::new(PRESERVED_SUBDIR))
        && let Some(dst_name) =
            rename_into_preserved_noreplace(&qbox.fd, run_token, &preserved_fd, ctx.run_id)
    {
        let dst = ctx.disk.path.join(PRESERVED_SUBDIR).join(dst_name);
        notes.push(format!(
            "恢复清理暂存目录 {} 时检测到内容或身份在隔离复核期间变化，已保留在 {} 供找回",
            ctx.run_id,
            dst.display()
        ));
        return;
    }
    if ctx
        .stage_fd
        .stat_entry(ctx.run_name)
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        && qbox
            .fd
            .rename_noreplace(run_token, ctx.stage_fd, ctx.run_name)
            .is_ok()
    {
        notes.push(format!(
            "恢复清理暂存目录 {} 时检测到变化且无法写入 preserved/，已无覆盖退回暂存区保留",
            ctx.run_id
        ));
        return;
    }
    notes.push(format!(
        "恢复清理暂存目录 {} 时检测到变化，已保留在隔离区等待人工找回",
        ctx.run_id
    ));
}

fn format_remove_err(err: &RemoveError) -> String {
    match err {
        RemoveError::UnsafePath(msg) => msg.clone(),
        RemoveError::Io(e) => e.to_string(),
    }
}
