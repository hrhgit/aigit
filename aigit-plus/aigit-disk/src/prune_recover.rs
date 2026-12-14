//! `prune` 中断后遗留在 `<数据目录>/disk/prune-stage/` 的暂存记录恢复与只读查询。

mod batch;
mod quarantine;
mod snapshot;

use self::batch::{
    drain_staged_batch_pinned, inspect_files_dir, preserve_whole_run_pinned,
    write_preserved_meta_pinned,
};
use self::quarantine::{
    RunCleanupCtx, is_path_not_found, quarantine_verify_and_remove_run, stage_path_matches,
};
use self::snapshot::capture_verified_run;
use crate::prune_guard::verify_exact_worktree_in_repo;
use crate::prune_stage::{
    FILES_SUBDIR, META_NAME, STAGE_SUBDIR, left_msg, parse_stage_meta, read_stage_meta,
};
use crate::remove::{PinnedDisk, RemoveError};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::owned::bytes_digest;
use aigit_plugin_kit::platform::{DirFd, FileIdentity, is_symlink_or_not_dir_error};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 实跑 `prune` 持锁开头先处理上次中断遗留在 `prune-stage/` 的记录（独立调用入口）：
/// - 经已钉住目录句柄拿 `disk/lock` 排他锁，避免与并发 `prune`/`clean`/`sweep` 竞态；
/// - 原工作目录仍完好且双向匹配：优先经 `DirFd::rename_noreplace` 非覆盖放回原处（冲突项转入 `preserved/`）；
/// - 原工作目录与管理目录均已不存在、且暂存文件全部与已作证摘要一致：经独占隔离槽原子复核后再逐项删除；
/// - 其余任何不确定情形（元数据坏、目录被换、摘要或身份不符）：零删除并整批转入 `preserved/`。
pub fn recover_interrupted(state_dir: &Path, common_dir: &Path) -> Vec<String> {
    let disk = match PinnedDisk::open_existing(state_dir) {
        Ok(Some(d)) => d,
        Ok(None) => return Vec::new(),
        Err(e) => {
            return vec![format!(
                "无法安全打开状态目录 {}，跳过中断恢复：{}",
                state_dir.display(),
                format_remove_err(&e)
            )];
        }
    };
    match disk.fd.open_dir(OsStr::new(STAGE_SUBDIR)) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            return vec![format!("prune-stage 不是可信真实目录，跳过中断恢复：{e}")];
        }
    }
    let _lock = match disk.try_lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => return Vec::new(),
        Err(e) => {
            return vec![format!(
                "无法获取 disk/lock 排他锁，跳过中断恢复：{}",
                format_remove_err(&e)
            )];
        }
    };
    recover_interrupted_in_disk(&disk, common_dir)
}

/// 在已钉住 `PinnedDisk` 且已持有 `disk/lock` 排他锁的上下文内执行 `prune-stage/` 中断恢复。
pub(crate) fn recover_interrupted_in_disk(disk: &PinnedDisk, common_dir: &Path) -> Vec<String> {
    if !disk.matches_path_now() {
        return vec![format!(
            "状态目录链已变化，跳过中断恢复：{}",
            disk.path.display()
        )];
    }
    let stage_fd = match disk.fd.open_dir(OsStr::new(STAGE_SUBDIR)) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            return vec![format!("prune-stage 不是可信真实目录，跳过中断恢复：{e}")];
        }
    };
    let stage_path = disk.path.join(STAGE_SUBDIR);
    let Ok((_, stage_ids)) = DirFd::open_absolute(&stage_path) else {
        return vec![format!(
            "无法核实 prune-stage 真实目录链，跳过中断恢复：{}",
            stage_path.display()
        )];
    };
    let Ok(stage_stat) = stage_fd.stat() else {
        return Vec::new();
    };
    if !stage_stat.is_dir() {
        return vec!["prune-stage 句柄不是真实目录，跳过中断恢复".to_string()];
    }
    let Ok(mut run_names) = stage_fd.read_entries() else {
        return Vec::new();
    };
    run_names.sort();

    let mut notes = Vec::new();
    for run_name in run_names {
        if !stage_path_matches(disk, &stage_path, &stage_ids) {
            notes.push("中断恢复期间 prune-stage 目录链已变化，已中止后续恢复".to_string());
            break;
        }
        recover_one_run(
            disk,
            &stage_fd,
            &stage_path,
            &stage_ids,
            stage_stat.dev,
            common_dir,
            &run_name,
            &mut notes,
        );
    }
    notes
}

/// 只读检查（给 `prune -n` 用）：该工作目录是否有上次中断未恢复的暂存文件。
pub fn has_pending_for(state_dir: &Path, wt_path: &Path, admin_dir: &Path) -> bool {
    let root = state_dir.join(STAGE_SUBDIR);
    if !fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_dir()) {
        return false;
    }
    let Ok(rd) = fs::read_dir(&root) else {
        return false;
    };
    for entry in rd.flatten() {
        let run_dir = entry.path();
        if !fs::symlink_metadata(&run_dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let files_root = run_dir.join(FILES_SUBDIR);
        if fs::symlink_metadata(&files_root).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
        if !has_staged_files_readonly(&files_root) {
            continue;
        }
        let Ok(meta) = read_stage_meta(&run_dir) else {
            return true;
        };
        if fsutil::same_dir(Path::new(&meta.worktree), wt_path)
            || fsutil::same_dir(Path::new(&meta.git_dir), admin_dir)
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn recover_one_run(
    disk: &PinnedDisk,
    stage_fd: &DirFd,
    stage_path: &Path,
    stage_ids: &[FileIdentity],
    stage_dev: u64,
    common_dir: &Path,
    run_name: &OsStr,
    notes: &mut Vec<String>,
) {
    let run_fd = match stage_fd.open_dir(run_name) {
        Ok(fd) => fd,
        Err(e) if e.kind() == ErrorKind::NotFound || is_symlink_or_not_dir_error(&e) => return,
        Err(_) => return,
    };
    let Ok(run_stat) = run_fd.stat() else {
        return;
    };
    let run_id = run_name.to_string_lossy().into_owned();
    if !run_stat.is_dir() || run_stat.dev != stage_dev {
        notes.push(format!(
            "暂存目录 {run_id} 不是同文件系统真实目录，已跳过处理"
        ));
        return;
    }

    let ctx = RunCleanupCtx {
        disk,
        stage_fd,
        stage_path,
        stage_ids,
        run_name,
        run_id: &run_id,
        require_absent: None,
    };
    let Ok(run_entries) = run_fd.read_entries() else {
        preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
        return;
    };
    let has_unexpected_top = run_entries
        .iter()
        .any(|e| e != OsStr::new(META_NAME) && e != OsStr::new(FILES_SUBDIR));
    let (files_fd, staged_entries) = match inspect_files_dir(&run_fd, run_stat.dev) {
        Ok(pair) => pair,
        Err(()) => {
            preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
            return;
        }
    };

    if staged_entries.is_empty() {
        drop(files_fd);
        if has_unexpected_top {
            preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
        } else {
            cleanup_drained_run(&ctx, run_fd, stage_dev, notes);
        }
        return;
    }

    let Ok(meta_bytes) = run_fd.read_file(OsStr::new(META_NAME)) else {
        drop(files_fd);
        drop(run_fd);
        preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
        return;
    };
    let Ok(meta) = parse_stage_meta(&meta_bytes) else {
        drop(files_fd);
        drop(run_fd);
        preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
        return;
    };
    let meta_digest = bytes_digest(&meta_bytes);
    let wt_path = PathBuf::from(&meta.worktree);
    let git_dir = PathBuf::from(&meta.git_dir);
    let files_fd = files_fd.expect("non-empty staged_entries implies files_fd exists");

    if verify_exact_worktree_in_repo(common_dir, &wt_path, &git_dir) {
        let (left, left_rels, drained) = drain_staged_batch_pinned(
            disk,
            run_name,
            &run_id,
            &wt_path,
            &files_fd,
            &staged_entries,
            true,
        );
        if !left_rels.is_empty() {
            write_preserved_meta_pinned(
                disk,
                run_name,
                &wt_path,
                &git_dir,
                "中断恢复时原处已有新文件或上层目录变更，保留暂存副本供找回",
                &left_rels,
            );
            notes.push(format!("上次回收中断：{}", left_msg(&left)));
        }
        drop(files_fd);
        if drained {
            cleanup_drained_run(&ctx, run_fd, stage_dev, notes);
        }
        return;
    }

    if !has_unexpected_top
        && is_path_not_found(&wt_path)
        && is_path_not_found(&git_dir)
        && let Ok(cloned_run_fd) = run_fd.try_clone()
        && let Some(verified) =
            capture_verified_run(cloned_run_fd, stage_dev, Some((&meta, &meta_digest)))
    {
        drop(files_fd);
        drop(run_fd);
        let proven_ctx = RunCleanupCtx {
            require_absent: Some((&wt_path, &git_dir)),
            ..ctx
        };
        quarantine_verify_and_remove_run(&proven_ctx, verified, notes);
        return;
    }

    if has_unexpected_top {
        drop(files_fd);
        drop(run_fd);
        preserve_whole_run_with_note(disk, stage_fd, run_name, &run_id, notes);
        return;
    }

    let (left, left_rels, drained) = drain_staged_batch_pinned(
        disk,
        run_name,
        &run_id,
        &wt_path,
        &files_fd,
        &staged_entries,
        false,
    );
    if !left_rels.is_empty() {
        write_preserved_meta_pinned(
            disk,
            run_name,
            &wt_path,
            &git_dir,
            "上次回收中断且无法核实原工作目录或文件摘要，保守保留供找回",
            &left_rels,
        );
    }
    if !left.is_empty() {
        let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
        notes.push(format!(
            "发现上次回收中断遗留的暂存文件，已移至 {} 供找回",
            list.join("、")
        ));
    }
    drop(files_fd);
    if drained {
        cleanup_drained_run(&ctx, run_fd, stage_dev, notes);
    }
}

fn cleanup_drained_run(
    ctx: &RunCleanupCtx<'_>,
    run_fd: DirFd,
    stage_dev: u64,
    notes: &mut Vec<String>,
) {
    if let Some(verified) = capture_verified_run(run_fd, stage_dev, None) {
        quarantine_verify_and_remove_run(ctx, verified, notes);
    } else {
        preserve_whole_run_with_note(ctx.disk, ctx.stage_fd, ctx.run_name, ctx.run_id, notes);
    }
}

fn preserve_whole_run_with_note(
    disk: &PinnedDisk,
    stage_fd: &DirFd,
    run_name: &OsStr,
    run_id: &str,
    notes: &mut Vec<String>,
) {
    if let Some(dst) = preserve_whole_run_pinned(disk, stage_fd, run_name, run_id) {
        notes.push(format!(
            "发现上次回收中断的未识别暂存目录，已移至 {} 供找回",
            dst.display()
        ));
    }
}

fn format_remove_err(err: &RemoveError) -> String {
    match err {
        RemoveError::UnsafePath(msg) => msg.clone(),
        RemoveError::Io(e) => e.to_string(),
    }
}

fn has_staged_files_readonly(root: &Path) -> bool {
    if !fs::symlink_metadata(root).is_ok_and(|m| m.file_type().is_dir()) {
        return false;
    }
    let Ok(rd) = fs::read_dir(root) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_dir() {
            if has_staged_files_readonly(&p) {
                return true;
            }
        } else {
            return true;
        }
    }
    false
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::prune_stage::{StageFileMeta, StageMeta};
    use aigit_plugin_kit::platform;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aigit-disk-recover-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn write_gone_run(state_dir: &Path, run_id: &str, rel: &str, body: &[u8]) -> PathBuf {
        let run_dir = state_dir.join(STAGE_SUBDIR).join(run_id);
        let file = run_dir.join(FILES_SUBDIR).join(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, body).unwrap();
        let meta = StageMeta {
            format: 1,
            worktree: state_dir.join("gone-wt").to_string_lossy().into_owned(),
            git_dir: state_dir.join("gone-git").to_string_lossy().into_owned(),
            files: vec![StageFileMeta {
                rel: rel.to_string(),
                digest: bytes_digest(body),
            }],
        };
        let bytes = serde_json::to_vec_pretty(&meta).unwrap();
        fs::write(run_dir.join(META_NAME), bytes).unwrap();
        file
    }

    #[test]
    fn recover_respects_disk_lock_and_preserves_unexpected_entries() {
        let root = tmp_root("lock-and-extra");
        let state_dir = root.join("disk");
        let common_dir = root.join("repo/.git");
        fs::create_dir_all(&common_dir).unwrap();
        let staged = write_gone_run(&state_dir, "r1", "g/a.txt", b"proven\n");
        let extra = state_dir.join(STAGE_SUBDIR).join("r1/user-extra.txt");
        fs::write(&extra, b"keep-extra\n").unwrap();

        // 持锁期间直接调用 recover_interrupted 必须让步、不触碰 prune-stage。
        let pinned = PinnedDisk::open_or_create(&state_dir).unwrap();
        let lock = pinned.try_lock().unwrap().expect("acquire disk/lock");
        let busy_notes = recover_interrupted(&state_dir, &common_dir);
        assert!(busy_notes.is_empty(), "{busy_notes:?}");
        assert!(staged.is_file());
        assert!(extra.is_file());
        drop(lock);

        // 放锁后执行恢复：因存在未登记条目 user-extra.txt，整批转入 preserved/，零删除。
        let notes = recover_interrupted(&state_dir, &common_dir);
        assert_eq!(notes.len(), 1, "{notes:?}");
        let preserved_extra = state_dir.join("preserved/recovered-r1/user-extra.txt");
        let preserved_staged = state_dir.join("preserved/recovered-r1/files/g/a.txt");
        assert_eq!(fs::read(&preserved_extra).unwrap(), b"keep-extra\n");
        assert_eq!(fs::read(&preserved_staged).unwrap(), b"proven\n");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_rolls_back_without_overwrite_when_preserved_is_symlink() {
        let root = tmp_root("rollback-symlink");
        let state_dir = root.join("disk");
        let common_dir = root.join("repo/.git");
        let outside = root.join("outside");
        fs::create_dir_all(&common_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let staged = write_gone_run(&state_dir, "r2", "g/a.txt", b"orig\n");
        symlink(&outside, state_dir.join("preserved")).unwrap();

        // 经隔离验证分支模拟：先预检捕获，再在隔离前替换文件，随后触发保全失败并无覆盖退回暂存区。
        let pinned = PinnedDisk::open_or_create(&state_dir).unwrap();
        let stage_fd = pinned.fd.open_dir(OsStr::new(STAGE_SUBDIR)).unwrap();
        let stage_path = pinned.path.join(STAGE_SUBDIR);
        let (_, stage_ids) = DirFd::open_absolute(&stage_path).unwrap();
        let stage_dev = stage_fd.stat().unwrap().dev;
        let run_fd = stage_fd.open_dir(OsStr::new("r2")).unwrap();
        let meta_bytes = run_fd.read_file(OsStr::new(META_NAME)).unwrap();
        let meta = parse_stage_meta(&meta_bytes).unwrap();
        let meta_digest = bytes_digest(&meta_bytes);
        let verified =
            capture_verified_run(run_fd, stage_dev, Some((&meta, &meta_digest))).unwrap();

        fs::remove_file(&staged).unwrap();
        fs::write(&staged, b"replaced-must-survive\n").unwrap();
        let new_id = platform::file_identity(&staged).unwrap();

        let ctx = RunCleanupCtx {
            disk: &pinned,
            stage_fd: &stage_fd,
            stage_path: &stage_path,
            stage_ids: &stage_ids,
            run_name: OsStr::new("r2"),
            run_id: "r2",
            require_absent: Some((Path::new(&meta.worktree), Path::new(&meta.git_dir))),
        };
        let mut notes = Vec::new();
        quarantine_verify_and_remove_run(&ctx, verified, &mut notes);

        assert!(!notes.is_empty(), "expected rollback note");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(fs::read(&staged).unwrap(), b"replaced-must-survive\n");
        assert_eq!(platform::file_identity(&staged), Some(new_id));

        let _ = fs::remove_dir_all(&root);
    }
}
