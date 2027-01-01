//! `prune` 第 5 条：被忽略文件只能是可清缓存或有依据的生成物（预演、实跑和删前复核共用这一个判断）。

use crate::Result;
use crate::config::Config;
use crate::find::CacheProtection;
use crate::find::{self, WorktreeScan};
use crate::generated;
use crate::inuse::{
    REASON_CHANGED, REASON_DECLARATION, REASON_LINK, REASON_MOUNT, REASON_PRIVATE, REASON_WORKTREE,
};
use crate::measure;
use crate::owned::{self, GeneratedJudgement};
use crate::prune_report::{
    PruneDirEntry, REASON_GENERATED_UNPROVEN, REASON_OTHER_IGNORED, REASON_REMOVE_FAILED,
    format_ignored_list,
};
use aigit_plugin_kit::git::WorktreeInfo;
use std::path::PathBuf;

/// 通过第 5 条的工作目录：扫描结果与生成物判断。
pub struct IgnoredOk {
    pub scan: WorktreeScan,
    pub generated: GeneratedJudgement,
}

/// 扫一遍工作目录的被忽略文件：缓存不可清、或有既非缓存又非有依据生成物的文件时给出保留记录。
pub fn check_ignored_and_caches(
    wt: &WorktreeInfo,
    cfg: &Config,
    dir_str: &str,
    branch: &Option<String>,
    all_wt_norms: &[PathBuf],
) -> Result<std::result::Result<IgnoredOk, PruneDirEntry>> {
    let Some(mut scan) = find::scan_worktree(wt, cfg)? else {
        return Ok(Err(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_REMOVE_FAILED,
            "工作目录已不存在",
        )));
    };
    if let Some(error) = &scan.declaration_error {
        return Ok(Err(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            REASON_DECLARATION,
            error,
        )));
    }
    if scan.has_keep {
        return Ok(Err(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            "keep",
            "工作目录有留底声明",
        )));
    }
    for c in &mut scan.caches {
        if let Some(CacheProtection::Private(path)) = &c.protection {
            let mut entry = PruneDirEntry::keep(
                dir_str,
                branch.clone(),
                REASON_PRIVATE,
                format!("缓存含声明为私密的文件（例如 {path}）"),
            );
            entry.ignored.push(path.clone());
            return Ok(Err(entry));
        }
        c.has_worktree = find::cache_contains_worktree(&c.path, all_wt_norms);
        if c.protection == Some(CacheProtection::Changed) {
            return Ok(Err(PruneDirEntry::keep(
                dir_str,
                branch.clone(),
                REASON_CHANGED,
                format!("无法核对 {} 内的私密文件", c.path.display()),
            )));
        }
        if c.is_symlink {
            return Ok(Err(PruneDirEntry::keep(
                dir_str,
                branch.clone(),
                REASON_LINK,
                "缓存根是软链接，不动",
            )));
        }
        if c.has_worktree {
            return Ok(Err(PruneDirEntry::keep(
                dir_str,
                branch.clone(),
                REASON_WORKTREE,
                "缓存目录里包含本仓库的工作目录，不动",
            )));
        }
        let (reason, message) = match measure::cache_has_mount(&c.path) {
            Ok(false) => continue,
            Ok(true) => (REASON_MOUNT, "缓存目录里挂着别的文件系统，不动"),
            Err(_) => (REASON_CHANGED, "无法核对缓存目录的挂载情况，不动"),
        };
        return Ok(Err(PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            reason,
            message,
        )));
    }
    let judged = owned::judge(&wt.path, &scan.generated);
    let drill: Vec<PathBuf> = judged
        .unproven
        .iter()
        .map(|u| wt.path.join(&u.path))
        .collect();
    let blocking_ignored = generated::find_blocking_ignored(
        &wt.path,
        &scan.ignored_entries,
        &scan.caches,
        &judged.allowed,
        &drill,
    );
    if !blocking_ignored.is_empty() {
        let unproven: Vec<owned::Unproven> = judged
            .unproven
            .into_iter()
            .filter(|u| blocking_ignored.contains(&u.path))
            .collect();
        let reason = if unproven.len() == blocking_ignored.len() {
            REASON_GENERATED_UNPROVEN
        } else {
            REASON_OTHER_IGNORED
        };
        let mut entry = PruneDirEntry::keep(
            dir_str,
            branch.clone(),
            reason,
            format_ignored_list(&blocking_ignored, &unproven),
        );
        entry.ignored = blocking_ignored;
        entry.unproven = unproven;
        return Ok(Err(entry));
    }
    Ok(Ok(IgnoredOk {
        scan,
        generated: judged,
    }))
}
