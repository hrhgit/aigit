//! `prune` 中断后遗留在 `<数据目录>/disk/prune-stage/` 的暂存记录恢复与只读查询。
//!
//! 规则：
//! - 独立入口先获取 `disk/lock` 非阻塞排他锁，避免与并发 `prune`/`clean`/`sweep` 竞态；
//! - 原工作目录仍完好且双向匹配：优先非覆盖放回原处（冲突项转入持久 `preserved/`）；
//! - 原工作目录与管理目录均已不存在、无未预期顶层条目且全部文件流式 SHA-256 与 `meta.json` 一致：安全删除残留；
//! - 其余任何不确定情形（元数据损坏、目录被换、软链接、摘要不符、未预期条目）：零删除并转入持久 `preserved/`。

use crate::now;
use crate::prune_guard::verify_exact_worktree_in_repo;
use crate::prune_stage::{
    FILES_SUBDIR, META_NAME, PRESERVED_SUBDIR, STAGE_SUBDIR, StageMeta, is_safe_rel, left_msg,
    move_to_preserved, read_stage_meta, try_restore_one, write_preserved_meta,
};
use crate::remove::{RemoveError, ensure_real_dir, remove_tree_nofollow, try_lock_in};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::owned::file_digest;
use aigit_plugin_kit::platform;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_WALK_DEPTH: usize = 64;
static PRESERVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 独立调用入口：获取 `disk/lock` 非阻塞排他锁后恢复 `prune-stage/` 中断记录；锁忙时直接让步返回空。
pub fn recover_interrupted(state_dir: &Path, common_dir: &Path) -> Vec<String> {
    if let Some(msg) = check_stage_present(state_dir) {
        return msg;
    }
    let _lock = match try_lock_in(state_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Vec::new(),
        Err(e) => {
            return vec![format!(
                "无法获取 disk/lock 排他锁，跳过中断恢复：{}",
                format_remove_err(&e)
            )];
        }
    };
    recover_interrupted_locked(state_dir, common_dir)
}

fn check_stage_present(state_dir: &Path) -> Option<Vec<String>> {
    for (path, label) in [
        (state_dir.to_path_buf(), state_dir.display().to_string()),
        (state_dir.join(STAGE_SUBDIR), "prune-stage".to_string()),
    ] {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Some(vec![format!("{label} 不是真实目录，跳过中断恢复")]),
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(Vec::new()),
            Err(e) => return Some(vec![format!("无法检查 {label}，跳过中断恢复：{e}")]),
        }
    }
    None
}

/// 在调用方已持有 `disk/lock` 排他锁的上下文内执行 `prune-stage/` 中断恢复。
pub(crate) fn recover_interrupted_locked(state_dir: &Path, common_dir: &Path) -> Vec<String> {
    let stage_root = state_dir.join(STAGE_SUBDIR);
    match fs::symlink_metadata(&stage_root) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return vec!["prune-stage 不是真实目录，跳过中断恢复".to_string()],
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![format!("无法读取 prune-stage，跳过中断恢复：{e}")],
    }
    let Ok(rd) = fs::read_dir(&stage_root) else {
        return Vec::new();
    };
    let mut run_dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    run_dirs.sort();
    let mut notes = Vec::new();
    for run_dir in run_dirs {
        let Ok(meta) = fs::symlink_metadata(&run_dir) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let run_id = run_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".to_string());
        recover_one_run(state_dir, common_dir, &run_dir, &run_id, &mut notes);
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
        match collect_staged_items(&run_dir.join(FILES_SUBDIR)) {
            Ok(v) if v.is_empty() => continue,
            Ok(_) => {}
            Err(()) => return true,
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

struct StagedItem {
    rel: String,
    abs: PathBuf,
    is_regular_file: bool,
}

fn recover_one_run(
    state_dir: &Path,
    common_dir: &Path,
    run_dir: &Path,
    run_id: &str,
    notes: &mut Vec<String>,
) {
    let Ok(top_names) = read_entry_names(run_dir) else {
        preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        return;
    };
    let has_unexpected_top = top_names
        .iter()
        .any(|n| n != META_NAME && n != FILES_SUBDIR);
    let has_files_dir = top_names.iter().any(|n| n == FILES_SUBDIR);

    if !has_files_dir {
        if has_unexpected_top || remove_tree_nofollow(run_dir).is_err() {
            preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        }
        return;
    }

    let staged_res = collect_staged_items(&run_dir.join(FILES_SUBDIR));
    let Ok(meta) = read_stage_meta(run_dir) else {
        if !has_unexpected_top
            && staged_res.as_ref().is_ok_and(Vec::is_empty)
            && remove_tree_nofollow(run_dir).is_ok()
        {
            return;
        }
        preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        return;
    };
    let wt_path = PathBuf::from(&meta.worktree);
    let git_dir = PathBuf::from(&meta.git_dir);

    let Ok(staged_items) = staged_res else {
        preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        return;
    };
    if staged_items.is_empty() {
        if has_unexpected_top || remove_tree_nofollow(run_dir).is_err() {
            preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        }
        return;
    }

    if verify_exact_worktree_in_repo(common_dir, &wt_path, &git_dir) {
        drain_and_finish_run(
            state_dir,
            run_dir,
            run_id,
            &wt_path,
            &git_dir,
            &staged_items,
            has_unexpected_top,
            true,
            notes,
        );
        return;
    }

    if !has_unexpected_top
        && is_not_found(&wt_path)
        && is_not_found(&git_dir)
        && all_match_proven_meta(&staged_items, &meta)
    {
        if remove_tree_nofollow(run_dir).is_err() {
            preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        }
        return;
    }

    if has_unexpected_top {
        preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
        return;
    }
    drain_and_finish_run(
        state_dir,
        run_dir,
        run_id,
        &wt_path,
        &git_dir,
        &staged_items,
        false,
        false,
        notes,
    );
}

#[allow(clippy::too_many_arguments)]
fn drain_and_finish_run(
    state_dir: &Path,
    run_dir: &Path,
    run_id: &str,
    wt_path: &Path,
    git_dir: &Path,
    items: &[StagedItem],
    has_unexpected_top: bool,
    try_restore: bool,
    notes: &mut Vec<String>,
) {
    let mut left = Vec::new();
    let mut left_rels = Vec::new();
    let mut drained = true;

    for item in items {
        if try_restore
            && item.is_regular_file
            && is_safe_rel(&item.rel)
            && try_restore_one(wt_path, &item.rel, &item.abs, &wt_path.join(&item.rel))
        {
            continue;
        }
        match move_to_preserved(state_dir, run_id, wt_path, &item.rel, &item.abs) {
            Ok(dst) => {
                left.push(dst);
                left_rels.push(item.rel.clone());
            }
            Err(_) => {
                drained = false;
                left.push(item.abs.clone());
            }
        }
    }

    if !left_rels.is_empty() {
        let reason = if try_restore {
            "中断恢复时原处已有新文件或上层目录变更，保留暂存副本供找回"
        } else {
            "上次回收中断且无法核实原工作目录或文件摘要，保守保留供找回"
        };
        write_preserved_meta(state_dir, run_id, wt_path, git_dir, reason, &left_rels);
    }
    if try_restore {
        if !left_rels.is_empty() {
            notes.push(format!("上次回收中断：{}", left_msg(&left)));
        }
    } else if !left.is_empty() {
        let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
        notes.push(format!(
            "发现上次回收中断遗留的暂存文件，已移至 {} 供找回",
            list.join("、")
        ));
    }

    if drained && (has_unexpected_top || remove_tree_nofollow(run_dir).is_err()) {
        preserve_whole_run_with_note(state_dir, run_id, run_dir, notes);
    }
}

fn all_match_proven_meta(items: &[StagedItem], meta: &StageMeta) -> bool {
    let expected: HashMap<&str, &str> = meta
        .files
        .iter()
        .map(|f| (f.rel.as_str(), f.digest.as_str()))
        .collect();
    items.iter().all(|item| {
        if !item.is_regular_file || !is_safe_rel(&item.rel) {
            return false;
        }
        let Some(&digest) = expected.get(item.rel.as_str()) else {
            return false;
        };
        fs::symlink_metadata(&item.abs).is_ok_and(|m| m.file_type().is_file())
            && file_digest(&item.abs).ok().as_deref() == Some(digest)
    })
}

fn preserve_whole_run_with_note(
    state_dir: &Path,
    run_id: &str,
    run_dir: &Path,
    notes: &mut Vec<String>,
) {
    let parent = state_dir.join(PRESERVED_SUBDIR);
    if ensure_real_dir(&parent, "disk/preserved").is_err() {
        notes.push(format!(
            "发现上次回收中断的未识别暂存目录 {run_id} 且 preserved 目录不可安全写入，已原样保留在暂存区"
        ));
        return;
    }
    let mut dst = parent.join(format!("recovered-{run_id}"));
    if fs::symlink_metadata(&dst).is_ok() {
        let seq = PRESERVE_SEQ.fetch_add(1, Ordering::Relaxed);
        dst = parent.join(format!(
            "recovered-{run_id}-{}-{}-{seq}",
            now(),
            std::process::id()
        ));
    }
    if fs::rename(run_dir, &dst).is_ok() {
        notes.push(format!(
            "发现上次回收中断的未识别暂存目录，已移至 {} 供找回",
            dst.display()
        ));
    }
}

fn collect_staged_items(files_root: &Path) -> Result<Vec<StagedItem>, ()> {
    let meta = match fs::symlink_metadata(files_root) {
        Ok(m) if m.file_type().is_dir() => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(()),
    };
    let root_fs = platform::file_disk_info(&meta).fs_id;
    let mut out = Vec::new();
    collect_walk(files_root, "", root_fs, 0, &mut out)?;
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

fn collect_walk(
    dir: &Path,
    prefix: &str,
    root_fs: Option<u64>,
    depth: usize,
    out: &mut Vec<StagedItem>,
) -> Result<(), ()> {
    if depth > MAX_WALK_DEPTH {
        return Err(());
    }
    let rd = fs::read_dir(dir).map_err(|_| ())?;
    let mut entries: Vec<_> = rd.collect::<Result<_, _>>().map_err(|_| ())?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(()),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if meta.file_type().is_dir() {
            if root_fs.is_some() && platform::file_disk_info(&meta).fs_id != root_fs {
                return Err(());
            }
            collect_walk(&path, &rel, root_fs, depth + 1, out)?;
        } else {
            out.push(StagedItem {
                rel,
                abs: path,
                is_regular_file: meta.file_type().is_file(),
            });
        }
    }
    Ok(())
}

fn read_entry_names(dir: &Path) -> Result<Vec<String>, ()> {
    let rd = fs::read_dir(dir).map_err(|_| ())?;
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|_| ())?;
        out.push(entry.file_name().to_string_lossy().into_owned());
    }
    out.sort();
    Ok(out)
}

fn is_not_found(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

fn format_remove_err(err: &RemoveError) -> String {
    match err {
        RemoveError::UnsafePath(msg) => msg.clone(),
        RemoveError::Io(e) => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prune_stage::{StageFileMeta, StageMeta};
    use aigit_plugin_kit::owned::bytes_digest;

    fn tmp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-disk-recover-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn write_gone_run(state_dir: &Path, run_id: &str, items: &[(&str, &[u8])]) -> PathBuf {
        let run_dir = state_dir.join(STAGE_SUBDIR).join(run_id);
        let mut files_meta = Vec::with_capacity(items.len());
        for (rel, body) in items {
            let file = run_dir.join(FILES_SUBDIR).join(rel);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, body).unwrap();
            files_meta.push(StageFileMeta {
                rel: (*rel).to_string(),
                digest: bytes_digest(body),
            });
        }
        let meta = StageMeta {
            format: 1,
            worktree: state_dir.join("gone-wt").to_string_lossy().into_owned(),
            git_dir: state_dir.join("gone-git").to_string_lossy().into_owned(),
            files: files_meta,
        };
        fs::write(
            run_dir.join(META_NAME),
            serde_json::to_vec_pretty(&meta).unwrap(),
        )
        .unwrap();
        run_dir
    }

    #[test]
    fn recover_respects_disk_lock_and_preserves_unexpected_entries() {
        let root = tmp_root("lock-extra");
        let state_dir = root.join("disk");
        let common_dir = root.join("repo/.git");
        fs::create_dir_all(&common_dir).unwrap();
        let run_dir = write_gone_run(&state_dir, "r1", &[("g/a.txt", b"proven\n")]);
        let extra = run_dir.join("user-extra.txt");
        fs::write(&extra, b"keep-extra\n").unwrap();

        let lock = try_lock_in(&state_dir).unwrap().expect("lock");
        assert!(recover_interrupted(&state_dir, &common_dir).is_empty());
        assert!(extra.is_file());
        drop(lock);

        let notes = recover_interrupted(&state_dir, &common_dir);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(
            fs::read(state_dir.join("preserved/recovered-r1/user-extra.txt")).unwrap(),
            b"keep-extra\n"
        );
        assert_eq!(
            fs::read(state_dir.join("preserved/recovered-r1/files/g/a.txt")).unwrap(),
            b"proven\n"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_streams_large_blob_and_preserves_modified_run() {
        let root = tmp_root("large-stream");
        let state_dir = root.join("disk");
        let common_dir = root.join("repo/.git");
        fs::create_dir_all(&common_dir).unwrap();

        let ok_blob = vec![0x5au8; 2 * 1024 * 1024];
        write_gone_run(&state_dir, "r-ok", &[("ok.bin", &ok_blob)]);
        assert!(recover_interrupted(&state_dir, &common_dir).is_empty());
        assert!(!state_dir.join(STAGE_SUBDIR).join("r-ok").exists());

        let mut bad_blob = vec![0xa5u8; 2 * 1024 * 1024];
        let bad_run = write_gone_run(&state_dir, "r-bad", &[("bad.bin", &bad_blob)]);
        bad_blob[1024 * 1024] ^= 0x01;
        fs::write(bad_run.join(FILES_SUBDIR).join("bad.bin"), &bad_blob).unwrap();

        let notes = recover_interrupted(&state_dir, &common_dir);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(
            fs::read(state_dir.join("preserved/r-bad/gone-wt/bad.bin")).unwrap(),
            bad_blob
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn recover_never_follows_symlinked_preserved_or_staged_entry() {
        use std::os::unix::fs::symlink;

        let root = tmp_root("symlinks");
        let state_dir = root.join("disk");
        let common_dir = root.join("repo/.git");
        let outside = root.join("outside");
        fs::create_dir_all(&common_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"keep\n").unwrap();

        // 1. Symlink inside files/ is preserved as symlink, outside target untouched.
        let run1 = write_gone_run(&state_dir, "r-sym", &[("g/a.txt", b"orig\n")]);
        symlink(&outside, run1.join(FILES_SUBDIR).join("g/link")).unwrap();
        let notes = recover_interrupted(&state_dir, &common_dir);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            fs::symlink_metadata(state_dir.join("preserved/r-sym/gone-wt/g/link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"keep\n");

        // 2. Symlinked preserved/ refuses write-through and leaves run intact.
        let state2 = root.join("disk2");
        let run2 = write_gone_run(&state2, "r-pres", &[("g/a.txt", b"orig\n")]);
        fs::write(run2.join(FILES_SUBDIR).join("g/a.txt"), b"edited\n").unwrap();
        symlink(&outside, state2.join("preserved")).unwrap();
        let notes2 = recover_interrupted(&state2, &common_dir);
        assert!(!notes2.is_empty());
        assert_eq!(
            fs::read(run2.join(FILES_SUBDIR).join("g/a.txt")).unwrap(),
            b"edited\n"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
