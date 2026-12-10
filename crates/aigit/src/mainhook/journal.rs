//! Crash-recovery journal for `post-commit` branch moves (`mainhook.json`).
use crate::center::Center;
use crate::mirror::branch::{Advance, AdvanceOutcome, Who, advance};
use crate::workdir::worktree::{self, CheckedOut, Worktree};
use aigit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

const JOURNAL: &str = "mainhook.json";

#[derive(Serialize, Deserialize)]
pub(crate) struct JournalMove {
    pub branch: String,
    pub from: String,
    pub to: String,
}

fn write_synced(tmp: &Path, path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(tmp)?;
    file.write_all(body)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path)?;
    if let Some(dir) = path.parent()
        && let Ok(handle) = fs::File::open(dir)
    {
        let _ = handle.sync_all();
    }
    Ok(())
}

/// Persist `mainhook.json` durably (fsync before rename) before moving the branch.
pub(crate) fn save(center: &Center, move_: &JournalMove) -> Result<()> {
    let path = center.dir.join(JOURNAL);
    let tmp = center.dir.join(format!("{JOURNAL}.tmp"));
    let body = serde_json::to_vec(move_)?;
    if let Err(e) = write_synced(&tmp, &path, &body) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn clear(center: &Center) {
    let _ = fs::remove_file(center.dir.join(JOURNAL));
}

fn nul_paths(raw: &str) -> impl Iterator<Item = &str> {
    raw.split('\0').filter(|p| !p.is_empty())
}

/// Verify that `wt` is still checked out on `pending.branch` at `pending.from`
/// AND that every path changed between `pending.from` and `pending.to` matches
/// `pending.to` in both index and working tree (preserving unrelated dirty files).
fn worktree_matches_target(center: &Center, wt: &Worktree, entry: &JournalMove) -> Result<bool> {
    let wt_git = center.git.for_worktree(&wt.root, &wt.gitdir);
    let Ok((head, branch)) = wt_git.head_position(&wt.gitdir) else {
        return Ok(false);
    };
    if head != entry.from || branch.as_deref() != Some(entry.branch.as_str()) {
        return Ok(false);
    }
    let from_tree = center.git.tree_of(&entry.from)?;
    let to_tree = center.git.tree_of(&entry.to)?;
    let changed: HashSet<String> = center
        .git
        .changed_paths(&from_tree, &to_tree)?
        .into_iter()
        .collect();
    if changed.is_empty() {
        return Ok(true);
    }
    let cached = wt_git.exec(
        &["diff", "--cached", "--name-only", "-z", &to_tree],
        &[],
        None,
    )?;
    if cached.code != 0 || nul_paths(&cached.stdout).any(|p| changed.contains(p)) {
        return Ok(false);
    }
    let work = wt_git.exec(&["diff", "--name-only", "-z"], &[], None)?;
    if work.code != 0 || nul_paths(&work.stdout).any(|p| changed.contains(p)) {
        return Ok(false);
    }
    let refs: Vec<&str> = changed.iter().map(String::as_str).collect();
    let in_to = center.git.tree_paths_present(&to_tree, &refs)?;
    for path in &changed {
        if !in_to.contains(path.as_str()) && wt.root.join(path).symlink_metadata().is_ok() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Complete a branch-ref move left unfinished if `main-hook` crashed or hit a
/// transient ref-lock error between `read-tree -m -u` and `update-ref`.
/// Caller holds `branch.lock`.
pub(crate) fn recover(center: &Center) -> Result<()> {
    let path = center.dir.join(JOURNAL);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let Ok(entry) = serde_json::from_str::<JournalMove>(&text) else {
        clear(center);
        return Ok(());
    };
    if center.git.ref_commit(&entry.branch)?.as_deref() != Some(entry.from.as_str()) {
        clear(center);
        return Ok(());
    }
    match worktree::checked_out(center, &entry.branch)? {
        CheckedOut::Unreachable { why } => {
            return Err(Error::new(
                "git",
                format!("恢复主干分支 {} 失败：{why}", entry.branch),
            ));
        }
        CheckedOut::Nowhere => {
            eprintln!(
                "aigit: 分支 {} 已不在任何工作目录检出，无法核对工作树是否为重放结果，不再移动分支，已清理恢复日志",
                center.main_branch
            );
            clear(center);
            return Ok(());
        }
        CheckedOut::Live(wt) => {
            if !worktree_matches_target(center, &wt, &entry)? {
                eprintln!(
                    "aigit: 工作目录 {} 的内容和上次未完成的提交重放对不上，不再移动分支 {}，已清理恢复日志",
                    wt.root.display(),
                    center.main_branch
                );
                clear(center);
                return Ok(());
            }
        }
    }
    match advance(
        center,
        Advance {
            branch: &entry.branch,
            from: &entry.from,
            to: &entry.to,
            checkout: None,
            who: Who::User,
            message: "aigit: main-hook",
            sync_seen: false,
            lock_held: true,
        },
    )? {
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere | AdvanceOutcome::Moved { .. } => {
            clear(center);
            Ok(())
        }
        AdvanceOutcome::Busy { detail } | AdvanceOutcome::Blocked { why: detail, .. } => {
            Err(Error::new(
                "git",
                format!("恢复主干分支 {} 失败：{detail}", entry.branch),
            ))
        }
    }
}
