//! Locate the checkout for an interrupted main-branch move under `branch.lock`
//! and recover it via `WriteStep::finish`.
//!
//! Uses `entry.git_dir` directly so switching branches or detaching `HEAD`
//! after a crash still locates and rolls back that exact worktree (never
//! deleting `mainhook.json` just because `main` is no longer checked out).
use crate::{
    center::Center,
    workdir::{
        TryOpen, WorkDir,
        worktree::{self, Location},
        write::{MAIN_JOURNAL, WriteStep},
    },
};
use aigit_core::error::{Result, err};
use std::{fs, io::ErrorKind, path::Path};

fn run_on_worktree(
    center: &Center,
    entry: &WriteStep,
    path: &Path,
    root: std::path::PathBuf,
    gitdir: std::path::PathBuf,
    locked: Option<&mut WorkDir>,
) -> Result<()> {
    if let Some(wd) = locked.filter(|wd| worktree::same_gitdir(&wd.gitdir, &gitdir)) {
        return entry.finish(center, wd, path);
    }
    let TryOpen::Free(mut wd) = WorkDir::try_open_at(center, root, gitdir)? else {
        return err("busy", "恢复未完成的主检出更新时目录正忙");
    };
    entry.finish(center, &mut wd, path)
}

pub(crate) fn recover(center: &Center, locked: Option<&mut WorkDir>) -> Result<()> {
    let path = center.dir.join(MAIN_JOURNAL);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let entry = WriteStep::parse(&path, &bytes)?;
    let git_dir = entry.git_dir();
    let wt_gitdir = worktree::resolve_gitdir(&center.git.common, git_dir);
    match worktree::locate_gitdir(center, git_dir, None) {
        Location::Live { root } => run_on_worktree(center, &entry, &path, root, wt_gitdir, locked),
        Location::Unreachable { why } => err("busy", why),
        Location::Gone => {
            eprintln!("aigit: 写入未完成的工作目录已不在，已清理恢复日志");
            WriteStep::clear(&path)
        }
    }
}
