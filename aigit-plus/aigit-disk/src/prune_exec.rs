//! `prune` 动手前的复核与实际删除流程（生成物暂存、重扫、清缓存、`git worktree remove` 与失败放回）。

use crate::config::Config;
use crate::inuse::{self, REASON_LINK, REASON_WORKTREE};
use crate::prune::{LivePruneState, check_active_signals};
use crate::prune_guard::{VerifiedWorktree, is_symlink_path, verify_same_worktree};
use crate::prune_ignored::{IgnoredOk, check_ignored_and_caches};
use crate::prune_report::{
    PruneDirEntry, REASON_DIRTY, REASON_GENERATED_UNPROVEN, REASON_NOT_IN_TRUNK,
};
use crate::prune_stage;
use crate::remove;
use crate::testhook;
use crate::trunk;
use crate::{Repo, Result};
use aigit_plugin_kit::git::{self, WorktreeInfo};
use aigit_plugin_kit::owned::parents_real;
use std::path::{Path, PathBuf};

/// 条件 3：无进行中的 git 操作（rebase/merge/bisect 等）且工作区干净（含索引暂存与跳过标记）。
pub(crate) fn check_clean_and_not_busy(
    wt_path: &Path,
    admin_dir: &Path,
    dir_str: &str,
    branch: &Option<String>,
) -> Result<Option<PruneDirEntry>> {
    if let Some(what) = git::git_busy(admin_dir) {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_DIRTY,
            format!("工作目录正在进行 git {what} 操作，不动"),
        )));
    }
    if !trunk::is_worktree_clean(wt_path)? {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_DIRTY,
            "工作区不干净，有未提交修改或未跟踪文件",
        )));
    }
    Ok(None)
}

pub(crate) fn not_in_trunk_entry(
    dir_str: &str,
    branch: &Option<String>,
    main_commit: Option<&str>,
) -> PruneDirEntry {
    let msg = if main_commit.is_none() {
        "仓库尚未建立主干（refs/aigit/main），无法确认内容已进主干"
    } else {
        "目录里有尚未进入主干的提交或内容"
    };
    PruneDirEntry::keep(dir_str, branch.clone(), REASON_NOT_IN_TRUNK, msg)
}

/// 真实动手前当场复核身份、锁定、改动、占位、干净度与 HEAD 变化。
#[allow(clippy::too_many_arguments)]
pub(crate) fn recheck_before_remove(
    repo: &Repo,
    cfg: &Config,
    wt: &WorktreeInfo,
    verified: &VerifiedWorktree,
    head_oid: &mut Option<String>,
    ignored: &mut IgnoredOk,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
    main_commit: Option<&str>,
    start_norm: &Path,
    live: &mut LivePruneState,
) -> Result<Option<PruneDirEntry>> {
    testhook::pause("before_stage");
    let dir_str = wt.path.to_string_lossy().into_owned();
    if let Err((reason, msg)) = verify_same_worktree(&repo.common_dir, &wt.path, verified) {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            reason,
            msg,
        )));
    }
    live.invalidate();
    if let Some(entry) = check_active_signals(repo, wt, branch.as_deref(), start_norm, live)? {
        return Ok(Some(entry));
    }
    if let Some(entry) = check_clean_and_not_busy(&wt.path, &verified.admin_dir, &dir_str, branch)?
    {
        return Ok(Some(entry));
    }
    let cur_head = git::resolve_ref_fast(&verified.admin_dir, &repo.common_dir, "HEAD");
    if cur_head != *head_oid {
        if !trunk::is_content_in_trunk(repo, &wt.path, main_commit)? {
            return Ok(Some(not_in_trunk_entry(&dir_str, branch, main_commit)));
        }
        match check_ignored_and_caches(wt, cfg, &dir_str, branch, all_wt_norms)? {
            Ok(fresh) => *ignored = fresh,
            Err(keep) => return Ok(Some(keep)),
        }
        *head_oid = cur_head;
    }
    Ok(None)
}

/// 动手删一个已判定可删的工作目录：有依据的生成物先挪到独立暂存区并前后核对摘要，
/// 再复核身份/干净度/被忽略文件；缓存核实后改名进 trash 删除，最后 `git worktree remove`（不加 --force）。
/// 任一步不成就把生成物非覆盖放回（放不回的转入持久 `preserved/`）并给出保留或失败记录。
#[allow(clippy::too_many_arguments)]
pub(crate) fn remove_worktree(
    repo: &Repo,
    cfg: &Config,
    wt: &WorktreeInfo,
    verified: &VerifiedWorktree,
    expected_head: Option<&str>,
    main_commit: Option<&str>,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
    ignored: IgnoredOk,
    disk: &remove::DiskWorkspace,
) -> Result<std::result::Result<(), PruneDirEntry>> {
    let dir_str = wt.path.to_string_lossy().into_owned();
    // 占位可以在锁外复查期间到达。只有拿到同一把锁且目录空闲才允许暂存和删除。
    let work_lock = inuse::try_worktree_lock(&verified.admin_dir)?;
    let reason = if work_lock.is_none() {
        Some(inuse::REASON_WORKTREE_BUSY)
    } else if inuse::is_worktree_held(&wt.path)? {
        Some(inuse::REASON_HELD)
    } else {
        None
    };
    if let Some(reason) = reason {
        return Ok(Err(PruneDirEntry::keep(
            &dir_str,
            branch.clone(),
            reason,
            inuse::describe_reason(Some(reason)),
        )));
    }
    let staged = match prune_stage::stage(
        &repo.state_dir,
        &wt.path,
        &verified.admin_dir,
        &ignored.generated.proven,
    ) {
        Ok(s) => s,
        Err(msg) => {
            let keep =
                PruneDirEntry::keep(&dir_str, branch.clone(), REASON_GENERATED_UNPROVEN, msg);
            return Ok(Err(keep));
        }
    };
    testhook::failpoint("after_stage");
    testhook::pause("after_stage");

    if let Some(keep) = match recheck_after_stage(
        repo,
        wt,
        verified,
        expected_head,
        main_commit,
        &dir_str,
        branch,
    ) {
        Ok(k) => k,
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    } {
        return Ok(Err(with_restore(keep, staged)));
    }

    let rescan = match check_ignored_and_caches(wt, cfg, &dir_str, branch, all_wt_norms) {
        Ok(Ok(rescan)) => rescan,
        Ok(Err(keep)) => return Ok(Err(with_restore(keep, staged))),
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    };
    if let Some(entry) = match remove_worktree_caches(
        repo,
        wt,
        verified,
        &rescan.scan.caches,
        &dir_str,
        branch,
        disk,
    ) {
        Ok(entry) => entry,
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    } {
        return Ok(Err(with_restore(entry, staged)));
    }
    let rm_out = match run_git_worktree_remove(repo, &dir_str) {
        Ok(out) => out,
        Err(e) => {
            restore_quietly(staged);
            return Err(e);
        }
    };
    if let Some(failed) = check_remove_output(&dir_str, branch, &rm_out) {
        return Ok(Err(with_restore(failed, staged)));
    }
    testhook::failpoint("after_worktree_remove");
    staged.discard();
    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
fn remove_worktree_caches(
    repo: &Repo,
    wt: &WorktreeInfo,
    verified: &VerifiedWorktree,
    caches: &[crate::find::CacheCandidate],
    dir_str: &str,
    branch: &Option<String>,
    disk: &remove::DiskWorkspace,
) -> Result<Option<PruneDirEntry>> {
    for cache in caches {
        if let Err((reason, msg)) = verify_cache_before_remove(repo, wt, verified, &cache.path) {
            return Ok(Some(PruneDirEntry::keep(
                dir_str,
                branch.clone(),
                reason,
                msg,
            )));
        }
        // 整轮 prune 结束后统一清空回收目录，避免在工作目录锁里逐个删除缓存文件。
        let rm_res = remove::remove_cache_in_scope(
            disk.state_dir(),
            &cache.path,
            Some(&wt.path),
            false,
            |_| Ok(()),
        );
        match rm_res {
            Ok(remove::RemoveMethod::Changed) => {
                return Ok(Some(PruneDirEntry::keep(
                    dir_str,
                    branch.clone(),
                    REASON_LINK,
                    "缓存或上层目录在删除前已变化，不动",
                )));
            }
            Ok(_) => {}
            Err(e @ remove::RemoveError::UnsafePath(_)) => return Err(remove::map_error(e)),
            Err(remove::RemoveError::Io(e)) => {
                let msg = format!("清理缓存 {} 失败：{e}", cache.path.display());
                return Ok(Some(PruneDirEntry::failed(
                    dir_str,
                    branch.clone(),
                    None,
                    msg,
                )));
            }
        }
    }
    Ok(None)
}

fn run_git_worktree_remove(repo: &Repo, dir_str: &str) -> Result<git::Out> {
    repo.run(&[
        "-c",
        "status.showUntrackedFiles=normal",
        "-c",
        "diff.ignoreSubmodules=none",
        "worktree",
        "remove",
        "--",
        dir_str,
    ])
}

fn check_remove_output(
    dir_str: &str,
    branch: &Option<String>,
    rm_out: &git::Out,
) -> Option<PruneDirEntry> {
    if rm_out.code == 0 {
        return None;
    }
    let detail = rm_out.stderr.trim();
    let msg = if detail.is_empty() {
        format!("git worktree remove 拒绝（退出码 {}）", rm_out.code)
    } else {
        format!("git worktree remove 拒绝：{detail}")
    };
    Some(PruneDirEntry::failed(dir_str, branch.clone(), None, msg))
}

fn recheck_after_stage(
    repo: &Repo,
    wt: &WorktreeInfo,
    verified: &VerifiedWorktree,
    expected_head: Option<&str>,
    main_commit: Option<&str>,
    dir_str: &str,
    branch: &Option<String>,
) -> Result<Option<PruneDirEntry>> {
    if let Err((reason, msg)) = verify_same_worktree(&repo.common_dir, &wt.path, verified) {
        return Ok(Some(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            reason,
            msg,
        )));
    }
    if let Some(entry) = check_clean_and_not_busy(&wt.path, &verified.admin_dir, dir_str, branch)? {
        return Ok(Some(entry));
    }
    let cur_head = git::resolve_ref_fast(&verified.admin_dir, &repo.common_dir, "HEAD");
    if cur_head.as_deref() != expected_head
        && !trunk::is_content_in_trunk(repo, &wt.path, main_commit)?
    {
        return Ok(Some(not_in_trunk_entry(dir_str, branch, main_commit)));
    }
    Ok(None)
}

fn verify_cache_before_remove(
    repo: &Repo,
    wt: &WorktreeInfo,
    verified: &VerifiedWorktree,
    cache_path: &Path,
) -> std::result::Result<(), (&'static str, String)> {
    verify_same_worktree(&repo.common_dir, &wt.path, verified)?;
    if is_symlink_path(cache_path) {
        return Err((REASON_LINK, "缓存根在删除前已换成软链接，不动".to_string()));
    }
    let Ok(rel) = cache_path.strip_prefix(&wt.path) else {
        return Err((
            REASON_WORKTREE,
            "缓存路径不在目标工作目录内，不动".to_string(),
        ));
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if !parents_real(&wt.path, &rel_str) {
        return Err((REASON_LINK, "缓存的上层目录已换成软链接，不动".to_string()));
    }
    Ok(())
}

/// 把挪走的生成物放回原处；放不回的（原处已有新文件或目录变更）已转入持久 `preserved/` 并在说明里写出路径。
fn with_restore(mut entry: PruneDirEntry, staged: prune_stage::Staged) -> PruneDirEntry {
    let left = staged.restore();
    if !left.is_empty() {
        let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
        entry.message = format!(
            "{}；原处已有新文件或目录已变更，生成物已保留在 {} 供找回",
            entry.message,
            list.join("、")
        );
    }
    entry
}

fn restore_quietly(staged: prune_stage::Staged) {
    let _ = staged.restore();
}
