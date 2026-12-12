//! Git command wrapper for aigit-test.
//!
//! Repository discovery and config go through the shared
//! `aigit_plugin_kit::git`; here are the queries, git notes writes and
//! persistent test-directory checkouts of this plugin, all through `git`
//! without depending on `aigit-core`.

use crate::{Result, platform};
use aigit_plugin_kit::git::{Git, command, output};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};

pub use aigit_plugin_kit::git::trailers;
pub use aigit_plugin_kit::short_id;

pub const NOTES_REF: &str = "aigit";

/// The repository, the plugin's own state directory and the top of the
/// work tree it was found from.
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub state_dir: PathBuf,
    pub repo_root: PathBuf,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

struct CommitParents {
    sha: String,
    parents: Vec<String>,
}

/// One blob/file entry from `git ls-tree -r -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    pub oid: String,
    pub path: String,
}

impl Repo {
    /// Discover repository paths starting from `start` (or current directory).
    ///
    /// `repo_root` is anchored deterministically from `common_dir` (the main
    /// working tree for standard repos, or `common_dir` itself for bare repos),
    /// so relative `aigit-test.dir` resolves identically from linked worktrees,
    /// foreground `run`, and background `_worker`.
    pub fn discover(start: &Path) -> Result<Self> {
        let mut git = Git::discover(start, false)?;
        git.config_error = Some("git");
        let is_bare = git
            .config("core.bare")
            .ok()
            .flatten()
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let repo_root = if is_bare {
            git.common_dir.clone()
        } else if let Some(wt) = git
            .config("core.worktree")
            .ok()
            .flatten()
            .filter(|v| !v.is_empty())
        {
            git.common_dir.join(wt)
        } else if git.common_dir.file_name() == Some(std::ffi::OsStr::new(".git")) {
            git.common_dir
                .parent()
                .unwrap_or(&git.common_dir)
                .to_path_buf()
        } else {
            git.common_dir.clone()
        };
        let state_dir = git.data_dir.join("test");
        Ok(Self {
            git,
            state_dir,
            repo_root,
        })
    }

    /// Return the root tree OID of `commit`.
    pub fn tree_of(&self, commit: &str) -> Result<String> {
        self.ok(&["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
    }

    /// Whether `ancestor` is an ancestor of `descendant` (including `ancestor == descendant`).
    /// Returns `Ok(false)` when either commit is missing from the object store.
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let out = self.run(&["merge-base", "--is-ancestor", ancestor, descendant])?;
        match out.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => {
                if self.commit(ancestor)?.is_none() || self.commit(descendant)?.is_none() {
                    return Ok(false);
                }
                out.checked(|| format!("git merge-base --is-ancestor {ancestor} {descendant}"))
                    .map(|_| false)
            }
        }
    }

    /// Parent commit OIDs of `commit` in parent order (`[p1, p2, ...]`).
    pub fn parents(&self, commit: &str) -> Result<Vec<String>> {
        let line = self.ok(&["log", "-1", "--format=%P", commit])?;
        Ok(line.split_whitespace().map(str::to_string).collect())
    }

    /// Commits along `to`'s first-parent line in `from..to` (oldest first) with their parents.
    fn first_parent_log_with_parents(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Option<Vec<CommitParents>>> {
        let range = format!("{from}..{to}");
        let args = [
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H %P",
            &range,
        ];
        let out = self.run(&args)?;
        if out.code != 0 {
            return Ok(None);
        }
        let text = out.text();
        let rows = text
            .lines()
            .filter_map(|l| {
                let mut words = l.split_whitespace();
                let sha = words.next()?.to_string();
                let parents = words.map(str::to_string).collect();
                Some(CommitParents { sha, parents })
            })
            .collect();
        Ok(Some(rows))
    }

    /// List first-parent steps on `to` strictly after `from` (oldest first).
    ///
    /// Returns `Ok(Some(vec![]))` when `from == to`, and `Ok(None)` when `from`
    /// is not an ancestor of `to` (history was rewritten). When `from` is an
    /// ancestor of `to` via a merged side branch, the list starts at the earliest
    /// merge step on `to`'s first-parent line that absorbed `from`.
    pub fn first_parent_chain(&self, from: &str, to: &str) -> Result<Option<Vec<String>>> {
        if from == to {
            return Ok(Some(vec![]));
        }
        let Some(lines) = self.first_parent_log_with_parents(from, to)? else {
            return Ok(None);
        };
        // Fast path: `from` lies directly on `to`'s first-parent line.
        if lines
            .first()
            .and_then(|c| c.parents.first())
            .map(String::as_str)
            == Some(from)
        {
            return Ok(Some(lines.into_iter().map(|c| c.sha).collect()));
        }
        if !self.is_ancestor(from, to)? {
            return Ok(None);
        }
        if lines.is_empty() {
            return Ok(Some(vec![]));
        }
        let Some(from_oid) = self.commit(from)? else {
            return Ok(None);
        };
        if lines
            .first()
            .and_then(|c| c.parents.first())
            .map(String::as_str)
            == Some(from_oid.as_str())
        {
            return Ok(Some(lines.into_iter().map(|c| c.sha).collect()));
        }
        let merges: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (c.parents.len() > 1).then_some(i))
            .collect();
        let start = match merges.as_slice() {
            [] => return Ok(None),
            [only] => *only,
            _ if lines[merges[0]]
                .parents
                .iter()
                .skip(1)
                .any(|p| p == &from_oid) =>
            {
                merges[0]
            }
            _ => {
                let (mut lo, mut hi) = (0usize, merges.len() - 1);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if self.is_ancestor(from, &lines[merges[mid]].sha)? {
                        hi = mid;
                    } else {
                        lo = mid + 1;
                    }
                }
                merges[lo]
            }
        };
        Ok(Some(lines[start..].iter().map(|c| c.sha.clone()).collect()))
    }

    /// Walk `tip`'s own first-parent line back to its fork point with `exclude`,
    /// returning `(fork, commits)` in chronological order (oldest first).
    pub fn side_branch_chain(
        &self,
        exclude: &str,
        tip: &str,
    ) -> Result<Option<(String, Vec<String>)>> {
        let Some(lines) = self.first_parent_log_with_parents(exclude, tip)? else {
            return Ok(None);
        };
        let Some(fork) = lines.first().and_then(|c| c.parents.first()).cloned() else {
            return Ok(None);
        };
        let commits = lines.into_iter().map(|c| c.sha).collect();
        Ok(Some((fork, commits)))
    }

    /// Candidate parent/side chains `(branch_good, commits)` to bisect when `bad`
    /// is a merge commit and `good` is the prior good commit.
    pub fn merge_drill_chains(&self, good: &str, bad: &str) -> Result<Vec<(String, Vec<String>)>> {
        let parents = self.parents(bad)?;
        if parents.len() < 2 {
            return Ok(Vec::new());
        }
        let p1 = &parents[0];
        let mut out = Vec::new();
        if good == p1 {
            for p in &parents[1..] {
                if let Some(chain) = self.side_branch_chain(p1, p)? {
                    out.push(chain);
                }
            }
        } else {
            if let Some(chain) = self.side_branch_chain(good, p1)? {
                out.push(chain);
            }
            for p in &parents[1..] {
                if p == good {
                    continue;
                }
                if let Some(after) = self.first_parent_chain(good, p)? {
                    if !after.is_empty() {
                        out.push((good.to_string(), after));
                    }
                } else if let Some(chain) = self.side_branch_chain(good, p)? {
                    out.push(chain);
                }
            }
        }
        Ok(out)
    }

    /// Changed repository-relative paths between commits `from` and `to`.
    pub fn changed_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let args = ["diff", "--name-only", "-z", from, to];
        Ok(self.checked(&args)?.records())
    }

    /// Repository-relative paths changed by `commit` against its first parent
    /// (or all files in `commit` when it is a root commit), sorted and deduplicated.
    pub fn commit_paths(&self, commit: &str) -> Result<Vec<String>> {
        let mut paths = match self.commit(&format!("{commit}^1"))? {
            Some(parent) => self.changed_paths(&parent, commit)?,
            None => self.ls_tree(commit)?.into_iter().map(|e| e.path).collect(),
        };
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    /// Recursively list every tree entry (mode, oid, path) in `commit`, sorted by path.
    pub fn ls_tree(&self, commit: &str) -> Result<Vec<TreeEntry>> {
        let records = self.checked(&["ls-tree", "-r", "-z", commit])?.records();
        let mut entries: Vec<TreeEntry> = records
            .into_iter()
            .filter_map(|rec| {
                let (meta, path) = rec.split_once('\t')?;
                let mut parts = meta.split_whitespace();
                let (mode, _kind, oid) = (parts.next()?, parts.next()?, parts.next()?);
                let (mode, oid, path) = (mode.to_string(), oid.to_string(), path.to_string());
                Some(TreeEntry { mode, oid, path })
            })
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// Full raw commit message of `commit`.
    pub fn commit_message(&self, commit: &str) -> Result<String> {
        self.ok(&["log", "-1", "--format=%B", commit])
    }

    /// The note on `commit` under `refs/notes/aigit`, if it has one.
    pub fn note(&self, commit: &str) -> Result<Option<String>> {
        let out = self.run(&["notes", "--ref", NOTES_REF, "show", commit])?;
        Ok((out.code == 0).then(|| out.text()))
    }

    /// Append a note to `commit` under `refs/notes/aigit`. Should git have
    /// no identity to write it under, it is tried again under aigit-test's.
    pub fn append_note(&self, commit: &str, message: &str) -> Result<()> {
        let note = ["notes", "--ref", NOTES_REF, "append", "-m", message, commit];
        if self.run(&note)?.code == 0 {
            return Ok(());
        }
        let ident = [
            "-c",
            "user.name=aigit-test",
            "-c",
            "user.email=aigit-test@local",
        ];
        let retry = self.run(&[&ident[..], &note[..]].concat())?;
        retry.checked(|| "写入 git notes".to_string()).map(drop)
    }

    /// Check out `commit` into the persistent test directory `test_dir` while
    /// keeping untracked build caches intact.
    ///
    /// Uses an isolated `.git` inside `test_dir` with `objects/info/alternates`
    /// pointing at the main repository's object store, so it neither pollutes
    /// `git worktree list` nor conflicts with `.git/aigit/` paths.
    pub fn checkout_into(&self, test_dir: &Path, commit: &str) -> Result<()> {
        fs::create_dir_all(test_dir)?;
        let in_test_dir = |args: &[&str], what: &str| {
            let out = output(command(test_dir).args(args), None)?;
            out.checked(|| what.to_string()).map(drop)
        };
        let inner_git = test_dir.join(".git");
        if !inner_git.is_dir() {
            let format = self.config("extensions.objectFormat").ok().flatten();
            let format = format.map(|f| format!("--object-format={f}"));
            let mut init = vec!["init", "-q"];
            init.extend(format.as_deref());
            in_test_dir(&init, "初始化测试目录")?;
        }
        let info_dir = inner_git.join("objects").join("info");
        fs::create_dir_all(&info_dir)?;
        let alt_file = info_dir.join("alternates");
        let objects = platform::alternates_path(&self.common_dir.join("objects"));
        let target = format!("{objects}\n");
        if fs::read_to_string(&alt_file).unwrap_or_default() != target {
            fs::write(&alt_file, target)?;
        }
        // A checkout killed halfway (the worker was) leaves this behind.
        let _ = fs::remove_file(inner_git.join("index.lock"));
        let args = ["checkout", "-q", "--force", "--detach", commit];
        in_test_dir(&args, &format!("检出 {commit} 到测试目录"))
    }

    /// Remove all untracked and ignored build artifacts from `test_dir` while
    /// keeping its isolated `.git` directory and alternates intact.
    pub fn clean_test_dir(&self, test_dir: &Path) -> Result<()> {
        let inner_git = test_dir.join(".git");
        if !inner_git.is_dir() {
            return Ok(());
        }
        let _ = fs::remove_file(inner_git.join("index.lock"));
        let out = output(command(test_dir).args(["clean", "-fdx"]), None)?;
        out.checked(|| "清理测试目录构建缓存".to_string()).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailers_reads_last_paragraph_only() {
        let msg =
            "title\n\nAigit-Change: fake-in-body\n\nAigit-Change: real1234\nAigit-Version: v1\n";
        assert_eq!(trailers(msg, "Aigit-Change"), vec!["real1234"]);
        assert_eq!(trailers(msg, "Aigit-Version"), vec!["v1"]);
        assert!(trailers(msg, "Aigit-Revert").is_empty());
    }
}
