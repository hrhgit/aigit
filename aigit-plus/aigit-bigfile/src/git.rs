//! 跑 git：找仓库、读配置（共用的 `aigit_plugin_kit::git`），比两版、成批读文件内容、
//! 再试合一次。

use crate::{Error, Result};
pub use aigit_plugin_kit::git::MAIN_REF;
use aigit_plugin_kit::git::{Git, Out};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MERGE_DIR: AtomicU64 = AtomicU64::new(0);

/// 仓库，和插件自己的目录：数据目录下的 `bigfile/`。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub state_dir: PathBuf,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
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

/// 树里的一个文件（`git ls-tree -l`）。
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub mode: String,
    pub oid: String,
    pub size: u64,
}

impl Repo {
    /// 从 `start` 往上找仓库。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        let state_dir = git.data_dir.join("bigfile");
        Ok(Self { git, state_dir })
    }

    /// 主干现在的提交；还没有主干时用 `HEAD`。
    pub fn main_or_head(&self) -> Result<Option<String>> {
        Ok(match self.commit(MAIN_REF)? {
            Some(c) => Some(c),
            None => self.commit("HEAD")?,
        })
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        let out = self.run(&["merge-base", a, b])?;
        let id = out.text();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    /// 两版之间改过的文件，不认改名（改名就是删一个、加一个）。
    pub fn diff(&self, from: &str, to: &str) -> Result<Vec<Change>> {
        let args = ["diff-tree", "-r", "-z", "--raw", "--no-renames", from, to];
        let mut changes = Vec::new();
        let mut iter = self.checked(&args)?.records().into_iter();
        while let (Some(meta), Some(path)) = (iter.next(), iter.next()) {
            let f: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            if let [old_mode, new_mode, old_oid, new_oid, ..] = f[..] {
                changes.push(Change {
                    path,
                    old_mode: old_mode.into(),
                    new_mode: new_mode.into(),
                    old_oid: old_oid.into(),
                    new_oid: new_oid.into(),
                });
            }
        }
        Ok(changes)
    }

    /// `git ls-tree -l -z` 的输出读成一个个文件和大小。
    fn tree(out: &Out) -> Vec<Entry> {
        let entries = out.records().into_iter().filter_map(|rec| {
            let (meta, path) = rec.split_once('\t')?;
            let f: Vec<&str> = meta.split_whitespace().collect();
            let [mode, _, oid, size, ..] = f[..] else {
                return None;
            };
            let (path, mode, oid) = (path.to_string(), mode.to_string(), oid.to_string());
            let size = size.parse().unwrap_or(0);
            Some(Entry {
                path,
                mode,
                oid,
                size,
            })
        });
        entries.collect()
    }

    /// 树里的全部文件和大小。
    pub fn ls_tree(&self, commit: &str) -> Result<Vec<Entry>> {
        Ok(Self::tree(
            &self.checked(&["ls-tree", "-r", "-l", "-z", commit])?,
        ))
    }

    /// 一个提交里一个文件的位置，没有就是 `None`。git 起不来照样报错；
    /// 起来了却读不出（退出码不是 0）当作没有。
    pub fn entry(&self, commit: &str, path: &str) -> Result<Option<Entry>> {
        let out = self.run(&["ls-tree", "-l", "-z", commit, "--", path])?;
        if out.code != 0 {
            return Ok(None);
        }
        Ok(Self::tree(&out).into_iter().find(|e| e.path == path))
    }

    /// 成批读对象内容：起一个 `git cat-file --batch`，按顺序给回。读不到的是 `None`。
    pub fn blobs(&self, oids: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
        if oids.is_empty() {
            return Ok(vec![]);
        }
        let mut child = self
            .command()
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
            // `<oid> <类型> <大小>`，内容后面跟一个换行；缺的对象只有一行 `missing`。
            let f: Vec<&str> = header.split_whitespace().collect();
            let mut data = Vec::new();
            if let [_, _, size] = f[..] {
                data = vec![0; size.parse::<usize>().unwrap_or(0) + 1];
                reader.read_exact(&mut data)?;
                data.pop();
            }
            result.push((f.len() == 3 && f[1] == "blob").then_some(data));
        }
        let _ = writer.join();
        let _ = child.wait();
        result.resize(oids.len(), None);
        Ok(result)
    }

    /// 三份内容再试合一次，用 diff3 的样子留下冲突标记（`git merge-file`），不写对象库。
    pub fn merge_bytes(
        &self,
        ours: &[u8],
        base: &[u8],
        theirs: &[u8],
        marker_size: usize,
    ) -> Result<Option<String>> {
        let dir = std::env::temp_dir().join(format!(
            "aigit-bigfile-merge-{}-{}",
            std::process::id(),
            NEXT_MERGE_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir)?;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Cleanup(dir.clone());
        let p_ours = dir.join("ours");
        let p_base = dir.join("base");
        let p_theirs = dir.join("theirs");
        fs::write(&p_ours, ours)?;
        fs::write(&p_base, base)?;
        fs::write(&p_theirs, theirs)?;
        let marker = format!("--marker-size={marker_size}");
        let out = self
            .command()
            .args(["merge-file", "-p", "--diff3", &marker])
            .arg(&p_ours)
            .arg(&p_base)
            .arg(&p_theirs)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
        let code = out.status.code().unwrap_or(-1);
        // 出错时退出码是负的（显示成 255 这类）；不然是冲突的段数，最多 127。
        let merged = (0..=127).contains(&code);
        Ok(merged.then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}
