//! `prune` 中断后遗留在 `<数据目录>/disk/prune-stage/` 的暂存记录恢复与只读查询。

use crate::now;
use crate::prune_guard::verify_exact_worktree_in_repo;
use crate::prune_stage::{
    FILES_SUBDIR, STAGE_SUBDIR, StageMeta, is_safe_rel, left_msg, move_to_preserved,
    read_stage_meta, try_restore_one, write_preserved_meta,
};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::owned::file_digest;
use std::fs;
use std::path::{Path, PathBuf};

/// 实跑 `prune` 持锁开头先处理上次中断遗留在 `prune-stage/` 的记录：
/// - 原工作目录仍完好且双向匹配：优先非覆盖放回原处（冲突项转入 `preserved/`）；
/// - 原工作目录与管理目录均已不存在、且暂存文件全部与已作证摘要一致：清理残留；
/// - 其余任何不确定情形（元数据坏、目录被换、摘要不符）：整批转入 `preserved/`，绝不删用户文件。
pub fn recover_interrupted(state_dir: &Path, common_dir: &Path) -> Vec<String> {
    let root = state_dir.join(STAGE_SUBDIR);
    let Ok(rd) = fs::read_dir(&root) else {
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
    let Ok(rd) = fs::read_dir(&root) else {
        return false;
    };
    for entry in rd.flatten() {
        let run_dir = entry.path();
        if !fs::symlink_metadata(&run_dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        if collect_staged_files(&run_dir.join(FILES_SUBDIR)).is_empty() {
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

fn recover_one_run(
    state_dir: &Path,
    common_dir: &Path,
    run_dir: &Path,
    run_id: &str,
    notes: &mut Vec<String>,
) {
    let staged_files = collect_staged_files(&run_dir.join(FILES_SUBDIR));
    if staged_files.is_empty() {
        let _ = fs::remove_dir_all(run_dir);
        return;
    }
    let Ok(meta) = read_stage_meta(run_dir) else {
        if let Some(dst) = preserve_whole_run(state_dir, run_id, run_dir) {
            notes.push(format!(
                "发现上次回收中断的未识别暂存目录，已移至 {} 供找回",
                dst.display()
            ));
        }
        return;
    };
    let wt_path = PathBuf::from(&meta.worktree);
    let git_dir = PathBuf::from(&meta.git_dir);

    if verify_exact_worktree_in_repo(common_dir, &wt_path, &git_dir) {
        let (left, left_rels, drained) =
            restore_or_preserve_batch(state_dir, run_id, &wt_path, &staged_files);
        if !left_rels.is_empty() {
            write_preserved_meta(
                state_dir,
                run_id,
                &wt_path,
                &git_dir,
                "中断恢复时原处已有新文件或上层目录变更，保留暂存副本供找回",
                &left_rels,
            );
            notes.push(format!("上次回收中断：{}", left_msg(&left)));
        }
        if drained {
            let _ = fs::remove_dir_all(run_dir);
        }
        return;
    }

    if fs::symlink_metadata(&wt_path).is_err()
        && fs::symlink_metadata(&git_dir).is_err()
        && all_match_proven_meta(&staged_files, &meta)
    {
        let _ = fs::remove_dir_all(run_dir);
        return;
    }

    let (left, left_rels, drained) =
        preserve_only_batch(state_dir, run_id, &wt_path, &staged_files);
    if !left_rels.is_empty() {
        write_preserved_meta(
            state_dir,
            run_id,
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
    if drained {
        let _ = fs::remove_dir_all(run_dir);
    }
}

fn restore_or_preserve_batch(
    state_dir: &Path,
    run_id: &str,
    wt_path: &Path,
    staged_files: &[(String, PathBuf)],
) -> (Vec<PathBuf>, Vec<String>, bool) {
    let mut left = Vec::new();
    let mut left_rels = Vec::new();
    let mut drained = true;
    for (rel, staged) in staged_files {
        let orig = wt_path.join(rel);
        if is_safe_rel(rel) && try_restore_one(wt_path, rel, staged, &orig) {
            continue;
        }
        match move_to_preserved(state_dir, run_id, wt_path, rel, staged) {
            Ok(dst) => {
                left.push(dst);
                left_rels.push(rel.clone());
            }
            Err(_) => {
                drained = false;
                left.push(staged.clone());
            }
        }
    }
    (left, left_rels, drained)
}

fn preserve_only_batch(
    state_dir: &Path,
    run_id: &str,
    wt_path: &Path,
    staged_files: &[(String, PathBuf)],
) -> (Vec<PathBuf>, Vec<String>, bool) {
    let mut left = Vec::new();
    let mut left_rels = Vec::new();
    let mut drained = true;
    for (rel, staged) in staged_files {
        match move_to_preserved(state_dir, run_id, wt_path, rel, staged) {
            Ok(dst) => {
                left.push(dst);
                left_rels.push(rel.clone());
            }
            Err(_) => {
                drained = false;
                left.push(staged.clone());
            }
        }
    }
    (left, left_rels, drained)
}

fn all_match_proven_meta(staged_files: &[(String, PathBuf)], meta: &StageMeta) -> bool {
    staged_files.iter().all(|(rel, abs)| {
        let Some(rec) = meta.files.iter().find(|f| f.rel == *rel) else {
            return false;
        };
        fs::symlink_metadata(abs).is_ok_and(|m| m.file_type().is_file())
            && file_digest(abs).ok().as_deref() == Some(rec.digest.as_str())
    })
}

fn preserve_whole_run(state_dir: &Path, run_id: &str, run_dir: &Path) -> Option<PathBuf> {
    let parent = state_dir.join(crate::prune_stage::PRESERVED_SUBDIR);
    fs::create_dir_all(&parent).ok()?;
    let mut dst = parent.join(format!("recovered-{run_id}"));
    if fs::symlink_metadata(&dst).is_ok() {
        dst = parent.join(format!(
            "recovered-{run_id}-{}-{}",
            now(),
            std::process::id()
        ));
    }
    fs::rename(run_dir, &dst).ok()?;
    Some(dst)
}

fn collect_staged_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    collect_walk(root, "", &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn collect_walk(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if meta.file_type().is_dir() {
            collect_walk(&p, &rel, out);
        } else {
            out.push((rel, p));
        }
    }
}
