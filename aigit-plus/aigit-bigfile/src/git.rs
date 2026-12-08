//! 跑 git：找仓库、读配置（共用的 `aigit_plugin_kit::git`），比两版、成批读文件内容、
//! 再试合一次。

use crate::{Error, Result};
pub use aigit_plugin_kit::git::MAIN_REF;
use aigit_plugin_kit::git::{Git, Out};
use std::fs;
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

    /// 一个提交里一个文件的位置，路径不存在时是 `None`；git 读取失败（提交损坏等）报错不吞。
    pub fn entry(&self, commit: &str, path: &str) -> Result<Option<Entry>> {
        let out = self.run(&["ls-tree", "-l", "-z", commit, "--", path])?;
        if out.code != 0 {
            return crate::err(
                "git",
                format!("读 {commit}:{path} 失败：{}", out.stderr.trim()),
            );
        }
        Ok(Self::tree(&out).into_iter().find(|e| e.path == path))
    }

    /// 一次查提交里多个路径的目录项（供缓存命中时批量补查热点文件）。
    pub fn entries_for(&self, commit: &str, paths: &[String]) -> Result<Vec<Entry>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let mut args = vec!["ls-tree", "-r", "-l", "-z", commit, "--"];
        args.extend(paths.iter().map(String::as_str));
        let out = self.run(&args)?;
        if out.code != 0 {
            return crate::err(
                "git",
                format!("读 {commit} 路径列表失败：{}", out.stderr.trim()),
            );
        }
        Ok(Self::tree(&out))
    }

    /// 成批读对象内容：起一个 `git cat-file --batch`，按顺序给回。缺对象是 `None`；进程失败或输出截断报错。
    pub fn blobs(&self, oids: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
        if oids.is_empty() {
            return Ok(vec![]);
        }
        let list: String = oids.iter().map(|o| format!("{o}\n")).collect();
        let out = self
            .run_input(&["cat-file", "--batch"], Some(list.as_bytes()))?
            .checked(|| "git cat-file --batch".to_string())?;
        let mut rest = &out.stdout[..];
        let mut result = Vec::with_capacity(oids.len());
        for oid in oids {
            let Some(nl) = rest.iter().position(|&b| b == b'\n') else {
                return crate::err("git", format!("git cat-file 输出提前结束（{oid}）"));
            };
            let header = std::str::from_utf8(&rest[..nl])
                .map_err(|e| Error::new("git", format!("git cat-file 头无效：{e}")))?;
            rest = &rest[nl + 1..];
            // `<oid> <类型> <大小>`，内容后面跟一个换行；缺的对象只有一行 `missing`。
            let f: Vec<&str> = header.split_whitespace().collect();
            if f.last() == Some(&"missing") {
                result.push(None);
                continue;
            }
            let [_, kind, size_str] = f[..] else {
                return crate::err("git", format!("git cat-file 头无法解析：{header}"));
            };
            let size: usize = size_str
                .parse()
                .map_err(|_| Error::new("git", format!("git cat-file 大小无效：{header}")))?;
            if rest.len() < size {
                return crate::err("git", format!("git cat-file 对象 {oid} 内容被截断"));
            }
            let data = rest[..size].to_vec();
            rest = &rest[(size + 1).min(rest.len())..];
            result.push((kind == "blob").then_some(data));
        }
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
