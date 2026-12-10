//! Applying merged trees to worktree files, guarding ignored files, and resetting the git index.
use super::WorkDir;
use super::scan::{files_below, test_edit};
use super::snapshot::INDEX;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform::failpoint;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

/// Backoff delays (ms) when a real-worktree `git read-tree` hits a transient
/// `index.lock` (e.g. concurrent `git status` refreshing the stat cache).
/// Total ~255ms: outlasts brief git readers under load without stalling long
/// if a lock stays held.
pub(crate) const INDEX_LOCK_BACKOFF_MS: &[u64] = &[5, 10, 20, 40, 80, 100];

/// Result of resetting the worktree's real git index (`read-tree --reset`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexReset {
    Done,
    LockBusy,
}

impl WorkDir {
    /// Change the files from tree `from` (what `snapshot` just saw) to tree `to`.
    /// If any file to be changed was touched in between, nothing is changed.
    pub(super) fn apply(&self, from: &str, to: &str) -> Result<()> {
        self.ensure_worktree()?;
        if from == to {
            return Ok(());
        }
        test_edit(&self.root);
        let index = self.gitdir.join(INDEX).to_string_lossy().into_owned();
        let lost = self.ignored_in_the_way(from, to, &index)?;
        if !lost.is_empty() {
            let named: Vec<&str> = lost.iter().take(20).map(String::as_str).collect();
            let more = match lost.len() - named.len() {
                0 => String::new(),
                more => format!("，还有 {more} 个"),
            };
            let text = format!(
                "没有动文件：这些位置上有被 git 忽略的文件（或者名字不是 UTF-8、没法向 git 问清的文件），而要放进来的内容在同样的位置有文件，git 会不声不响地盖掉它们：{}{more}。把它们挪走或者删掉之后再运行",
                named.join("、")
            );
            let data = json!({"ignored": named, "ignored_count": lost.len()});
            return Err(Error::new("changed", text).with(data));
        }
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let read = ["read-tree", "-m", "-u", from, to];
        let out = self.git.exec(&read, &env, None)?;
        if out.code != 0 {
            let text = "没能把新内容并进文件：要改的文件在这期间被动过，或者有 git 不管的文件挡着。这次并入整体放弃，一个文件都没改";
            let data = json!({"detail": out.stderr.trim()});
            return Err(Error::new("changed", text).with(data));
        }
        failpoint("merge_files");
        Ok(())
    }

    /// What git ignores here and does not track, lying where `to` puts a file
    /// that `from` has not.
    pub(crate) fn ignored_in_the_way(
        &self,
        from: &str,
        to: &str,
        index: &str,
    ) -> Result<Vec<String>> {
        let mut there = BTreeSet::new();
        let mut odd = vec![];
        for path in self.git.added(from, to)? {
            let mut at = String::new();
            for part in path.split('/') {
                if !at.is_empty() {
                    at.push('/');
                }
                at.push_str(part);
                match fs::symlink_metadata(self.root.join(&at)) {
                    Ok(found) if !found.is_dir() => {
                        there.insert(at);
                        break;
                    }
                    Ok(_) if at.len() == path.len() => {
                        files_below(&self.root, &at, &mut there, &mut odd)
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
        if there.is_empty() {
            return Ok(odd);
        }
        let asked: String = there.iter().map(|path| format!("{path}\0")).collect();
        let ask = ["check-ignore", "--stdin", "-z"];
        let env = [("GIT_INDEX_FILE", index)];
        let out = self.git.exec(&ask, &env, Some(&asked))?;
        let named = || out.stdout.split('\0').filter(|path| !path.is_empty());
        match out.code {
            0 => Ok(named().map(str::to_string).chain(odd).collect()),
            1 => Ok(odd),
            _ => err(
                "git",
                format!("git check-ignore 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Reset the real worktree index to `tree`. Retries briefly on transient
    /// `index.lock` contention (e.g. concurrent `git status` refreshing the
    /// stat cache), detecting contention by checking `index.lock` on disk
    /// (plus immediate retry when a transient lock vanished right before the
    /// check) rather than parsing localized stderr text.
    pub(crate) fn reset_index(&self, tree: &str) -> Result<IndexReset> {
        self.ensure_worktree()?;
        let lock = self.gitdir.join("index.lock");
        let mut lock_tries = 0usize;
        let mut vanished_tries = 0usize;
        loop {
            let out = self.git.exec(&["read-tree", "--reset", tree], &[], None)?;
            if out.code == 0 {
                return Ok(IndexReset::Done);
            }
            if lock.exists() {
                if let Some(&ms) = INDEX_LOCK_BACKOFF_MS.get(lock_tries) {
                    lock_tries += 1;
                    std::thread::sleep(Duration::from_millis(ms));
                    continue;
                }
                return Ok(IndexReset::LockBusy);
            }
            if vanished_tries < 2 {
                vanished_tries += 1;
                continue;
            }
            return err("git", format!("git read-tree 失败：{}", out.stderr.trim()));
        }
    }
}
