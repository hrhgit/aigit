//! Git command wrapper for aigit-test.
//!
//! All repository queries, config reads, git notes writes, and persistent
//! test-directory checkouts go through `git` without depending on `aigit-core`.

use crate::{Result, TestError, err, platform};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAIN_REF: &str = "refs/aigit/main";
pub const NOTES_REF: &str = "aigit";

/// Discovered paths for the current repository and aigit-test plugin state.
#[derive(Debug, Clone)]
pub struct Repo {
    pub common_dir: PathBuf,
    pub aigit_dir: PathBuf,
    pub state_dir: PathBuf,
    pub repo_root: PathBuf,
}

/// One blob/file entry from `git ls-tree -r -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    pub oid: String,
    pub path: String,
}

/// Raw stdout/stderr/exit-code of a git command.
pub struct GitOut {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Repo {
    /// Discover repository paths starting from `start` (or current directory).
    pub fn discover(start: &Path) -> Result<Self> {
        let out = run_raw(
            start,
            None,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if out.code != 0 {
            return err(
                "not_a_repo",
                format!("{} 不在 git 仓库里：{}", start.display(), out.stderr.trim()),
            );
        }
        let common_str = String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\n', '\r'])
            .to_string();
        let common_dir = PathBuf::from(&common_str);

        let aigit_dir = match std::env::var_os("AIGIT_DIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => common_dir.join("aigit"),
        };
        let state_dir = aigit_dir.join("test");

        let repo_root = match run_raw(start, None, &["rev-parse", "--show-toplevel"]) {
            Ok(top) if top.code == 0 => {
                PathBuf::from(String::from_utf8_lossy(&top.stdout).trim_end_matches(['\n', '\r']))
            }
            _ => common_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| common_dir.clone()),
        };

        Ok(Self {
            common_dir,
            aigit_dir,
            state_dir,
            repo_root,
        })
    }

    pub fn ensure_state_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        Ok(())
    }

    pub fn run(&self, args: &[&str]) -> Result<GitOut> {
        run_raw(&self.common_dir, Some(&self.common_dir), args)
    }

    pub fn run_ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        if out.code != 0 {
            return err(
                "git",
                format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\n', '\r'])
            .to_string())
    }

    /// Resolve `refs/aigit/main` to a full commit SHA, or `None` if it does not exist.
    pub fn main_commit(&self) -> Result<Option<String>> {
        let out = self.run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{MAIN_REF}^{{commit}}"),
        ])?;
        if out.code != 0 {
            return Ok(None);
        }
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((!sha.is_empty()).then_some(sha))
    }

    /// Return the root tree OID of `commit`.
    pub fn tree_of(&self, commit: &str) -> Result<String> {
        self.run_ok(&["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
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
        let out = self.run(&[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H %P",
            &range,
        ])?;
        if out.code != 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut commits = Vec::new();
        let mut first_parent_of_oldest: Option<String> = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(sha) = parts.next() else {
                continue;
            };
            if first_parent_of_oldest.is_none() {
                first_parent_of_oldest = parts.next().map(str::to_string);
            }
            commits.push(sha.to_string());
        }
        if commits.is_empty() || first_parent_of_oldest.as_deref() != Some(from) {
            return Ok(None);
        }
        Ok(Some(commits))
    }

    /// Changed repository-relative paths between commits `from` and `to`.
    pub fn changed_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let out = self.run(&[
            "-c",
            "core.quotepath=false",
            "diff",
            "--name-only",
            "-z",
            from,
            to,
        ])?;
        if out.code != 0 {
            return err("git", format!("git diff 失败：{}", out.stderr.trim()));
        }
        let paths = out
            .stdout
            .split(|&b| b == 0)
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
            .collect();
        Ok(paths)
    }

    /// Recursively list every tree entry (mode, oid, path) in `commit`, sorted by path.
    pub fn ls_tree(&self, commit: &str) -> Result<Vec<TreeEntry>> {
        let out = self.run(&["-c", "core.quotepath=false", "ls-tree", "-r", "-z", commit])?;
        if out.code != 0 {
            return err(
                "git",
                format!("git ls-tree {commit} 失败：{}", out.stderr.trim()),
            );
        }
        let mut entries = Vec::new();
        for rec in out.stdout.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let line = String::from_utf8_lossy(rec);
            let Some((meta, path)) = line.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(_kind), Some(oid)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            entries.push(TreeEntry {
                mode: mode.to_string(),
                oid: oid.to_string(),
                path: path.to_string(),
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// Full raw commit message of `commit`.
    pub fn commit_message(&self, commit: &str) -> Result<String> {
        self.run_ok(&["log", "-1", "--format=%B", commit])
    }

    /// Append a note to `commit` under `refs/notes/aigit`.
    pub fn append_note(&self, commit: &str, message: &str) -> Result<()> {
        let out = self.run(&["notes", "--ref", NOTES_REF, "append", "-m", message, commit])?;
        if out.code == 0 {
            return Ok(());
        }
        // Retry with a fallback committer identity if git has none configured.
        let retry = self.run(&[
            "-c",
            "user.name=aigit-test",
            "-c",
            "user.email=aigit-test@local",
            "notes",
            "--ref",
            NOTES_REF,
            "append",
            "-m",
            message,
            commit,
        ])?;
        if retry.code != 0 {
            return err(
                "git",
                format!("写入 git notes 失败：{}", retry.stderr.trim()),
            );
        }
        Ok(())
    }

    /// Read all `(key, value)` git config pairs matching `regex` (`--null --get-regexp`).
    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let out = self.run(&["config", "--null", "--get-regexp", regex])?;
        if out.code == 1 && out.stdout.is_empty() {
            return Ok(vec![]);
        }
        if out.code != 0 {
            return err("git", format!("读取 git 配置失败：{}", out.stderr.trim()));
        }
        let mut pairs = Vec::new();
        for rec in out.stdout.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let text = String::from_utf8_lossy(rec);
            let (key, val) = match text.split_once('\n') {
                Some((k, v)) => (k, v),
                None => (text.as_ref(), ""),
            };
            pairs.push((key.to_string(), val.to_string()));
        }
        Ok(pairs)
    }

    /// Read all values of a single git config key.
    pub fn config_get_all(&self, key: &str) -> Result<Vec<String>> {
        let out = self.run(&["config", "--null", "--get-all", key])?;
        if out.code == 1 && out.stdout.is_empty() {
            return Ok(vec![]);
        }
        if out.code != 0 {
            return err("git", format!("读取配置 {key} 失败：{}", out.stderr.trim()));
        }
        let values = out
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        Ok(values)
    }

    pub fn config_add(&self, key: &str, value: &str) -> Result<()> {
        let out = self.run(&["config", "--add", key, value])?;
        if out.code != 0 {
            return err("git", format!("写入配置 {key} 失败：{}", out.stderr.trim()));
        }
        Ok(())
    }

    pub fn config_unset_all(&self, key: &str, value_regex: &str) -> Result<()> {
        let out = self.run(&["config", "--unset-all", key, value_regex])?;
        // git config --unset-all returns exit code 5 when the key/value is already absent.
        if out.code != 0 && out.code != 5 {
            return err("git", format!("删除配置 {key} 失败：{}", out.stderr.trim()));
        }
        Ok(())
    }

    /// Check out `commit` into the persistent test directory `test_dir` while
    /// keeping untracked build caches intact.
    ///
    /// Uses an isolated `.git` inside `test_dir` with `objects/info/alternates`
    /// pointing at the main repository's object store, so it neither pollutes
    /// `git worktree list` nor conflicts with `.git/aigit/` paths.
    pub fn checkout_into(&self, test_dir: &Path, commit: &str) -> Result<()> {
        fs::create_dir_all(test_dir)?;
        let inner_git = test_dir.join(".git");
        if !inner_git.is_dir() {
            let obj_fmt = self
                .config_get_all("extensions.objectFormat")
                .ok()
                .and_then(|mut v| v.pop());
            let mut init_args = vec!["init", "-q"];
            let fmt_arg;
            if let Some(fmt) = obj_fmt {
                fmt_arg = format!("--object-format={fmt}");
                init_args.push(&fmt_arg);
            }
            let out = run_raw(test_dir, None, &init_args)?;
            if out.code != 0 {
                return err("git", format!("初始化测试目录失败：{}", out.stderr.trim()));
            }
        }
        let info_dir = inner_git.join("objects").join("info");
        fs::create_dir_all(&info_dir)?;
        let alt_file = info_dir.join("alternates");
        let target = format!(
            "{}\n",
            platform::alternates_path(&self.common_dir.join("objects"))
        );
        let current = fs::read_to_string(&alt_file).unwrap_or_default();
        if current != target {
            fs::write(&alt_file, target)?;
        }
        let index_lock = inner_git.join("index.lock");
        if index_lock.exists() {
            let _ = fs::remove_file(&index_lock);
        }
        let out = run_raw(
            test_dir,
            None,
            &["checkout", "-q", "--force", "--detach", commit],
        )?;
        if out.code != 0 {
            return err(
                "git",
                format!("检出 {commit} 到测试目录失败：{}", out.stderr.trim()),
            );
        }
        Ok(())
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

/// Shorten a git commit or change ID for display.
pub fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}

fn run_raw(cwd: &Path, git_dir: Option<&Path>, args: &[&str]) -> Result<GitOut> {
    let mut cmd = Command::new(platform::git_program());
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    if let Some(dir) = git_dir {
        cmd.env("GIT_DIR", dir);
    }
    let out = cmd
        .output()
        .map_err(|e| TestError::new("git", format!("无法启动 git：{e}")))?;
    Ok(GitOut {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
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
