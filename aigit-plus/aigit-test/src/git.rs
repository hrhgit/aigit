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

    /// List commits strictly after `from` up to and including `to` along `to`'s
    /// first-parent line, in chronological order (oldest first).
    ///
    /// Returns `Ok(Some(vec![]))` when `from == to`, and `Ok(None)` when `from`
    /// is not on `to`'s first-parent line (e.g., history was rewritten).
    pub fn first_parent_chain(&self, from: &str, to: &str) -> Result<Option<Vec<String>>> {
        if from == to {
            return Ok(Some(vec![]));
        }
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
        let lines: Vec<Vec<&str>> = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .filter(|words| !words.is_empty())
            .collect();
        // `from` is on the line only if it is the first parent of the oldest.
        if lines.first().and_then(|words| words.get(1)) != Some(&from) {
            return Ok(None);
        }
        Ok(Some(
            lines.iter().map(|words| words[0].to_string()).collect(),
        ))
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

/// Extract trailer values (`Key: value`) from the last paragraph of a commit message.
pub fn trailers(message: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}: ");
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    lines[start..]
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
        .collect()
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
