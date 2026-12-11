//! Locate the checkout for an interrupted main-branch move under branch.lock.
use crate::{
    center::Center,
    workdir::{
        TryOpen, WorkDir, compat,
        recover_files::{MAIN_JOURNAL, WriteStep},
        worktree::{self, CheckedOut},
    },
};
use aigit_core::error::{Result, err};
use std::{fs, io::ErrorKind};

pub(crate) fn recover(center: &Center, locked: Option<&mut WorkDir>) -> Result<()> {
    let path = center.dir.join(MAIN_JOURNAL);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let entry = match serde_json::from_slice::<WriteStep>(&bytes) {
        Ok(step) => step,
        Err(_) => match compat::import_main_journal(center, &bytes)? {
            Some(step) => step,
            None => {
                eprintln!("aigit: 已清除损坏的 mainhook.json");
                return WriteStep::clear(&path);
            }
        },
    };
    let branch = entry.branch.as_deref().unwrap_or("");
    let current = center.git.ref_commit(branch)?;
    let reached = match current.as_deref() {
        Some(c) if c == entry.from || c == entry.to => true,
        Some(c) => {
            center.git.is_ancestor(&entry.to, c)?
                && !center.git.is_ancestor(&entry.to, &entry.from)?
        }
        None => false,
    };
    if !reached {
        return WriteStep::clear(&path);
    }
    match worktree::checked_out(center, branch)? {
        CheckedOut::Nowhere => {
            eprintln!("aigit: 分支已不在任何目录检出，已清理恢复日志");
            WriteStep::clear(&path)
        }
        CheckedOut::Unreachable { why, .. } => err("git", why),
        CheckedOut::Live(wt) => {
            if let Some(wd) = locked.filter(|wd| wd.gitdir == wt.gitdir) {
                return entry.finish(center, wd, &path);
            }
            let TryOpen::Free(mut wd) = WorkDir::try_open_at(center, wt.root, wt.gitdir)? else {
                return err("busy", "恢复未完成的主检出更新时目录正忙");
            };
            entry.finish(center, &mut wd, &path)
        }
    }
}
