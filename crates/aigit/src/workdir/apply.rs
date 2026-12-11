//! Applying merged trees to worktree files, guarding ignored files, and running
//! real-worktree `git read-tree` with unified `index.lock` retry.
use super::WorkDir;
use super::scan::{files_below, test_edit};
use super::snapshot::INDEX;
use aigit_core::error::{Error, Result, err};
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

/// Reason for moving a worktree's index together with its HEAD.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexMove {
    Follow,
    Abandon,
}

/// Result of one real-worktree `git read-tree` invocation run through
/// [`WorkDir::read_tree_with_retry`].
pub(crate) enum ReadTreeOutcome {
    Done,
    /// Caller's `abort_if` callback observed that HEAD or the branch moved.
    Aborted,
    /// `<gitdir>/index.lock` stayed held past `INDEX_LOCK_BACKOFF_MS`.
    LockBusy {
        stderr: String,
    },
    /// `git read-tree` failed without `index.lock` contention.
    Failed {
        stderr: String,
    },
}

/// Ignored and/or non-UTF-8 files lying where an incoming tree adds a file.
pub(crate) struct IgnoredInWay {
    /// All blocking paths (ignored paths followed by lossy non-UTF-8 paths).
    pub paths: Vec<String>,
    /// Count of non-UTF-8 paths that cannot be queried with `git check-ignore`.
    pub non_utf8: usize,
}

impl IgnoredInWay {
    pub fn named(&self) -> Vec<&str> {
        self.paths.iter().take(20).map(String::as_str).collect()
    }

    /// Unified listing shared by `apply`, `abandon`, `followCommand`, and
    /// `mirror::branch`: at most 20 paths, `，还有 N 个` when truncated, and an
    /// explicit note when any filename is non-UTF-8.
    pub fn summary(&self) -> String {
        let named = self.named();
        let mut text = named.join("、");
        if self.paths.len() > named.len() {
            text.push_str(&format!("，还有 {} 个", self.paths.len() - named.len()));
        }
        if self.non_utf8 > 0 {
            text.push_str(&format!(
                "（其中 {} 个文件名不是 UTF-8，无法向 git 确认是否被忽略）",
                self.non_utf8
            ));
        }
        text
    }

    /// Build the structured `changed` error returned by `apply` / `abandon`.
    pub fn into_error(self) -> Error {
        let named = self.named();
        let text = format!(
            "没有动文件：这些位置上有被 git 忽略的文件（或者名字不是 UTF-8、没法向 git 问清的文件），而要放进来的内容在同样的位置有文件，git 会不声不响地盖掉它们：{}。把它们挪走或者删掉之后再运行",
            self.summary()
        );
        let data = json!({"ignored": named, "ignored_count": self.paths.len()});
        Error::new("changed", text).with(data)
    }
}

impl WorkDir {
    /// Change the files from tree `from` (what `snapshot` just saw) to tree `to`.
    /// If any file to be changed was touched in between, nothing is changed.
    pub(crate) fn apply(&self, from: &str, to: &str) -> Result<()> {
        self.ensure_worktree()?;
        if from == to {
            return Ok(());
        }
        test_edit(&self.root);
        if let Some(lost) = self.ignored_in_the_way(from, to)? {
            return Err(lost.into_error());
        }
        let index = self.gitdir.join(INDEX).to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index.as_str())];
        let read = ["read-tree", "-m", "-u", from, to];
        let out = self.git.exec(&read, &env, None)?;
        if out.code != 0 {
            let text = "没能把新内容并进文件：要改的文件在这期间被动过，或者有 git 不管的文件挡着。这次并入整体放弃，一个文件都没改";
            let data = json!({"detail": out.stderr.trim()});
            return Err(Error::new("changed", text).with(data));
        }
        Ok(())
    }

    /// What git ignores here and does not track (using the real worktree index
    /// `<gitdir>/index` uniformly across all callers), lying where `to` puts a
    /// file that `from` has not.
    pub(crate) fn ignored_in_the_way(&self, from: &str, to: &str) -> Result<Option<IgnoredInWay>> {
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
        let non_utf8 = odd.len();
        let paths: Vec<String> = if there.is_empty() {
            odd
        } else {
            let real_index = self.gitdir.join("index").to_string_lossy().into_owned();
            let asked: String = there.iter().map(|path| format!("{path}\0")).collect();
            let ask = ["check-ignore", "--stdin", "-z"];
            let env = [("GIT_INDEX_FILE", real_index.as_str())];
            let out = self.git.exec(&ask, &env, Some(&asked))?;
            let named = || out.stdout.split('\0').filter(|path| !path.is_empty());
            match out.code {
                0 => named().map(str::to_string).chain(odd).collect(),
                1 => odd,
                _ => {
                    return err(
                        "git",
                        format!("git check-ignore 失败：{}", out.stderr.trim()),
                    );
                }
            }
        };
        Ok((!paths.is_empty()).then_some(IgnoredInWay { paths, non_utf8 }))
    }

    /// Single helper for every real-worktree `git read-tree` call (forward,
    /// reset, and rollback): retries transiently on `<gitdir>/index.lock` using
    /// `INDEX_LOCK_BACKOFF_MS` plus at most one immediate retry when a transient
    /// lock vanished right before the on-disk check.
    pub(crate) fn read_tree_with_retry(
        &self,
        args: &[&str],
        mut abort_if: impl FnMut() -> Result<bool>,
    ) -> Result<ReadTreeOutcome> {
        let lock = self.gitdir.join("index.lock");
        let mut lock_tries = 0usize;
        let mut vanished_retried = false;
        loop {
            let out = self.git.exec(args, &[], None)?;
            if out.code == 0 {
                return Ok(ReadTreeOutcome::Done);
            }
            if abort_if()? {
                return Ok(ReadTreeOutcome::Aborted);
            }
            if lock.exists() {
                if let Some(&ms) = INDEX_LOCK_BACKOFF_MS.get(lock_tries) {
                    lock_tries += 1;
                    std::thread::sleep(Duration::from_millis(ms));
                    continue;
                }
                return Ok(ReadTreeOutcome::LockBusy {
                    stderr: out.stderr.trim().to_string(),
                });
            }
            if !vanished_retried {
                vanished_retried = true;
                continue;
            }
            return Ok(ReadTreeOutcome::Failed {
                stderr: out.stderr.trim().to_string(),
            });
        }
    }

    /// Advance the real worktree index from `from_tree` to `to_tree` while
    /// preserving non-conflicting staged index edits (`git read-tree -m -i`, F39),
    /// resetting only incoming paths when a staged path conflicts.
    pub(crate) fn merge_index(&self, from_tree: &str, to_tree: &str) -> Result<IndexReset> {
        self.ensure_worktree()?;
        match self
            .read_tree_with_retry(&["read-tree", "-m", "-i", from_tree, to_tree], || Ok(false))?
        {
            ReadTreeOutcome::Done => Ok(IndexReset::Done),
            ReadTreeOutcome::LockBusy { .. } => Ok(IndexReset::LockBusy),
            ReadTreeOutcome::Failed { stderr } => {
                // Git refused one staged path. Move only the paths changed by
                // the incoming commit, leaving unrelated staged entries intact.
                let paths = self.git.changed_paths(from_tree, to_tree)?;
                let pathspec = paths.iter().map(|p| format!("{p}\0")).collect::<String>();
                let args = [
                    "--literal-pathspecs",
                    "reset",
                    "-q",
                    to_tree,
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ];
                let out = self.git.exec(&args, &[], Some(&pathspec))?;
                if out.code == 0 {
                    Ok(IndexReset::Done)
                } else if self.gitdir.join("index.lock").exists() {
                    Ok(IndexReset::LockBusy)
                } else {
                    err(
                        "git",
                        format!("无法更新暂存区：{stderr}；{}", out.stderr.trim()),
                    )
                }
            }
            ReadTreeOutcome::Aborted => unreachable!("abort_if always returns false"),
        }
    }

    /// Reset the real worktree index to `tree`, retrying transiently on
    /// `index.lock` via [`Self::read_tree_with_retry`].
    pub(crate) fn reset_index(&self, tree: &str) -> Result<IndexReset> {
        self.ensure_worktree()?;
        match self.read_tree_with_retry(&["read-tree", "--reset", tree], || Ok(false))? {
            ReadTreeOutcome::Done => Ok(IndexReset::Done),
            ReadTreeOutcome::LockBusy { .. } => Ok(IndexReset::LockBusy),
            ReadTreeOutcome::Failed { stderr } => {
                err("git", format!("git read-tree 失败：{stderr}"))
            }
            ReadTreeOutcome::Aborted => unreachable!("abort_if always returns false"),
        }
    }

    /// Snapshot the real worktree index as a tree, retrying transiently on
    /// `index.lock` via `INDEX_LOCK_BACKOFF_MS`. Returns `Ok(None)` when
    /// `index.lock` stays held (giving `"busy"` in both gix and no-lib modes).
    pub(crate) fn write_real_index_tree(&self) -> Result<Option<String>> {
        let index = self.gitdir.join("index").to_string_lossy().into_owned();
        let lock = self.gitdir.join("index.lock");
        let mut lock_tries = 0usize;
        loop {
            match self.git.write_tree(&index) {
                Ok(tree) => return Ok(Some(tree)),
                Err(_) if lock.exists() => {
                    if let Some(&ms) = INDEX_LOCK_BACKOFF_MS.get(lock_tries) {
                        lock_tries += 1;
                        std::thread::sleep(Duration::from_millis(ms));
                        continue;
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Paths whose real-index entry differs from `commit`.
    pub(crate) fn staged_paths(&self, commit: &str) -> Result<Vec<String>> {
        let out = self
            .git
            .run(&["diff-index", "--cached", "--name-only", "-z", commit])?;
        Ok(out
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Reset only `paths` in the real worktree index to `tree`, leaving other
    /// staged paths untouched.
    pub(crate) fn reset_index_paths(&self, tree: &str, paths: &[String]) -> Result<IndexReset> {
        if paths.is_empty() {
            return Ok(IndexReset::Done);
        }
        self.ensure_worktree()?;
        let pathspec = paths.iter().map(|p| format!("{p}\0")).collect::<String>();
        let args = [
            "--literal-pathspecs",
            "reset",
            "-q",
            tree,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let lock = self.gitdir.join("index.lock");
        let mut lock_tries = 0usize;
        loop {
            let out = self.git.exec(&args, &[], Some(&pathspec))?;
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
            return err("git", format!("无法重置暂存区：{}", out.stderr.trim()));
        }
    }
}
