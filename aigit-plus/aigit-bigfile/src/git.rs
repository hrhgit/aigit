//! 跑 git：找仓库、读配置、比两版、成批读文件内容、再试合一次。

use crate::{Error, Result, err};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAIN_REF: &str = "refs/aigit/main";

/// 仓库的几个位置。
#[derive(Debug, Clone)]
pub struct Repo {
    /// git 的公共目录（一般是主仓库的 `.git`）。
    pub common_dir: PathBuf,
    /// 插件自己的目录：数据目录下的 `bigfile/`。
    pub state_dir: PathBuf,
}

/// 一个文件在两版之间的变化（`git diff --raw`）。
#[derive(Debug, Clone)]
pub struct Change {
    pub path: String,
    pub old_mode: String,
    pub old_oid: String,
    pub new_mode: String,
    pub new_oid: String,
}

/// 树里的一个文件（`git ls-tree -r -l`）。
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub mode: String,
    pub oid: String,
    pub size: u64,
}

pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Repo {
    /// 从 `start` 往上找仓库。
    pub fn discover(start: &Path) -> Result<Self> {
        let out = run_in(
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
        let common_dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end());
        let data_dir = match std::env::var_os("AIGIT_DIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => common_dir.join("aigit"),
        };
        Ok(Self {
            common_dir,
            state_dir: data_dir.join("bigfile"),
        })
    }

    pub fn run(&self, args: &[&str]) -> Result<Out> {
        run_in(&self.common_dir, Some(&self.common_dir), args)
    }

    /// 跑一条 git，失败就报错，输出去掉末尾的换行。
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        if out.code != 0 {
            return err(
                "git",
                format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// 一个配置项的所有值，没有就是空的。
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        let out = self.run(&["config", "--null", "--get-all", key])?;
        if out.code == 1 {
            return Ok(vec![]);
        }
        if out.code != 0 {
            return err(
                "config",
                format!("读配置 {key} 失败：{}", out.stderr.trim()),
            );
        }
        Ok(split_nul(&out.stdout))
    }

    /// 主干现在的提交；还没有主干时用 `HEAD`。
    pub fn main_or_head(&self) -> Result<Option<String>> {
        for name in [MAIN_REF, "HEAD"] {
            if let Some(c) = self.commit(name)? {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }

    /// 认得出就给完整的提交号。
    pub fn commit(&self, name: &str) -> Result<Option<String>> {
        let out = self.run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ])?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        let out = self.run(&["merge-base", a, b])?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    /// 两版之间改过的文件，不认改名（改名就是删一个、加一个）。
    pub fn diff(&self, from: &str, to: &str) -> Result<Vec<Change>> {
        let out = self.run(&[
            "-c",
            "core.quotepath=false",
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-renames",
            from,
            to,
        ])?;
        if out.code != 0 {
            return err(
                "git",
                format!("比较 {from} 和 {to} 失败：{}", out.stderr.trim()),
            );
        }
        let parts = split_nul(&out.stdout);
        let mut changes = Vec::new();
        let mut iter = parts.into_iter();
        while let (Some(meta), Some(path)) = (iter.next(), iter.next()) {
            let f: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            if f.len() < 4 {
                continue;
            }
            changes.push(Change {
                path,
                old_mode: f[0].into(),
                new_mode: f[1].into(),
                old_oid: f[2].into(),
                new_oid: f[3].into(),
            });
        }
        Ok(changes)
    }

    /// 树里的全部文件和大小。
    pub fn ls_tree(&self, commit: &str) -> Result<Vec<Entry>> {
        let out = self.run(&[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "-l",
            "-z",
            commit,
        ])?;
        if out.code != 0 {
            return err(
                "git",
                format!("列 {commit} 的文件失败：{}", out.stderr.trim()),
            );
        }
        let mut entries = Vec::new();
        for rec in split_nul(&out.stdout) {
            let Some((meta, path)) = rec.split_once('\t') else {
                continue;
            };
            let f: Vec<&str> = meta.split_whitespace().collect();
            if f.len() < 4 {
                continue;
            }
            entries.push(Entry {
                path: path.to_string(),
                mode: f[0].into(),
                oid: f[2].into(),
                size: f[3].parse().unwrap_or(0),
            });
        }
        Ok(entries)
    }

    /// 一个提交里一个文件的位置，没有就是 `None`。
    pub fn entry(&self, commit: &str, path: &str) -> Result<Option<Entry>> {
        let out = self.run(&[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-l",
            "-z",
            commit,
            "--",
            path,
        ])?;
        if out.code != 0 {
            return Ok(None);
        }
        Ok(split_nul(&out.stdout).into_iter().find_map(|rec| {
            let (meta, p) = rec.split_once('\t')?;
            let f: Vec<&str> = meta.split_whitespace().collect();
            (p == path && f.len() >= 4).then(|| Entry {
                path: p.to_string(),
                mode: f[0].into(),
                oid: f[2].into(),
                size: f[3].parse().unwrap_or(0),
            })
        }))
    }

    /// 成批读对象内容：起一个 `git cat-file --batch`，按顺序给回。读不到的是 `None`。
    pub fn blobs(&self, oids: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
        if oids.is_empty() {
            return Ok(vec![]);
        }
        let mut child = git_command(&self.common_dir, Some(&self.common_dir))
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
        let mut stdin = child.stdin.take().expect("stdin");
        let list: String = oids.iter().map(|o| format!("{o}\n")).collect();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(list.as_bytes());
        });
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        let mut result = Vec::with_capacity(oids.len());
        for _ in oids {
            let mut header = String::new();
            if reader.read_line(&mut header)? == 0 {
                break;
            }
            let f: Vec<&str> = header.split_whitespace().collect();
            if f.len() != 3 || f[1] != "blob" {
                result.push(None);
                if f.len() == 3 {
                    let size: usize = f[2].parse().unwrap_or(0);
                    let mut skip = vec![0; size + 1];
                    reader.read_exact(&mut skip)?;
                }
                continue;
            }
            let size: usize = f[2].parse().unwrap_or(0);
            let mut data = vec![0; size + 1];
            reader.read_exact(&mut data)?;
            data.pop();
            result.push(Some(data));
        }
        let _ = writer.join();
        let _ = child.wait();
        result.resize(oids.len(), None);
        Ok(result)
    }

    /// 空文件的对象号，并保证它在对象库里（再试合时缺的一边用它）。
    pub fn empty_blob(&self) -> Result<String> {
        let mut child = git_command(&self.common_dir, Some(&self.common_dir))
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
        let mut out = String::new();
        child
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut out)?;
        child.wait()?;
        Ok(out.trim().to_string())
    }

    /// 三份内容再试合一次，用 diff3 的样子留下冲突标记（`git merge-file`）。
    pub fn merge_file(&self, ours: &str, base: &str, theirs: &str) -> Result<Option<String>> {
        let out = self.run(&[
            "merge-file",
            "-p",
            "--diff3",
            "--object-id",
            ours,
            base,
            theirs,
        ])?;
        // 出错时退出码是负的（显示成 255 这类）；不然是冲突的段数，最多 127。
        if !(0..=127).contains(&out.code) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}

fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn git_command(cwd: &Path, git_dir: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd);
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        cmd.env_remove(var);
    }
    if let Some(dir) = git_dir {
        cmd.env("GIT_DIR", dir);
    }
    cmd
}

fn run_in(cwd: &Path, git_dir: Option<&Path>, args: &[&str]) -> Result<Out> {
    let out = git_command(cwd, git_dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
    Ok(Out {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}
