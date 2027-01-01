//! 仓库的文件类别声明。规则由隔离的 Git 解释，路径和规则保留原始字节。

use crate::{Error, Result, err, git};
use std::ffi::CStr;
use std::fs;
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

pub const PRIVATE: &str = ".aigit/files/private";
pub const CACHE: &str = ".aigit/files/cache";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Private,
    Cache,
    Unclassified,
}

/// 一份 gitignore 规则。先读入，供同一次检查中的多批路径共用。
#[derive(Default, Clone, PartialEq, Eq, Hash)]
pub struct Rules(Vec<u8>);

impl Rules {
    pub fn read(path: &Path) -> Result<Self> {
        let read_error = |e| Error::new("config", format!("读声明 {} 失败：{e}", path.display()));
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return err("config", format!("声明 {} 不是普通文件", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(read_error(e)),
        }
        Ok(Self(fs::read(path).map_err(read_error)?))
    }

    pub fn from_patterns(patterns: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Self {
        let mut bytes = Vec::new();
        for pattern in patterns {
            bytes.extend_from_slice(pattern.as_ref());
            bytes.push(b'\n');
        }
        Self(bytes)
    }

    /// 跳过只有空行、注释和反选的声明；保留原文，由 Git 解释模式。
    pub fn is_empty(&self) -> bool {
        let rules = self.0.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&self.0);
        !rules.split(|b| *b == b'\n').any(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            !line.starts_with(b"#") && !line.starts_with(b"!") && line.iter().any(|b| *b != b' ')
        })
    }
}

pub struct Declarations {
    pub private: Rules,
    pub cache: Rules,
}

impl Declarations {
    pub fn read(worktree: &Path) -> Result<Self> {
        Ok(Self {
            private: Rules::read(&worktree.join(PRIVATE))?,
            cache: Rules::read(&worktree.join(CACHE))?,
        })
    }

    /// 返回与输入同序的类别。目录路径以 `/` 结尾。
    pub fn classify(&self, git: &mut Matcher, paths: &[impl AsRef<[u8]>]) -> Result<Vec<Class>> {
        let private = git.matches(&self.private, paths)?;
        let cache = git.matches(&self.cache, paths)?;
        Ok(private
            .into_iter()
            .zip(cache)
            .map(|(private, cache)| match (private, cache) {
                (true, _) => Class::Private,
                (false, true) => Class::Cache,
                _ => Class::Unclassified,
            })
            .collect())
    }
}

/// 在一次插件命令中复用空的 Git 仓库。首次遇到非空规则与路径时才创建。
#[derive(Default)]
pub struct Matcher {
    sandbox: Option<TempDir>,
}

impl Matcher {
    fn sandbox(&mut self) -> Result<&Path> {
        if self.sandbox.is_none() {
            let temp = tempfile::Builder::new().prefix("aigit-files-").tempdir()?;
            let root = temp.path();
            fs::create_dir(root.join("work"))?;
            let mut cmd = git::command(root);
            isolated(&mut cmd, root).args(["init", "--quiet", "--bare", "--template=", "repo"]);
            git::output(&mut cmd, None)?.checked(|| "初始化文件分类的临时仓库".into())?;
            self.sandbox = Some(temp);
        }
        Ok(self.sandbox.as_ref().expect("已创建").path())
    }

    /// 批量询问 Git 是否匹配。同一批可同时包含文件与以 `/` 结尾的目录。
    pub fn matches(&mut self, rules: &Rules, paths: &[impl AsRef<[u8]>]) -> Result<Vec<bool>> {
        if paths.is_empty() || rules.is_empty() {
            return Ok(vec![false; paths.len()]);
        }
        let root = self.sandbox()?;
        let excludes = root.join("rules");
        fs::write(&excludes, &rules.0)?;
        let mut cmd = git::command_at(Some(&root.join("work")), &root.join("repo"));
        isolated(&mut cmd, root).args([
            "-c",
            "core.excludesFile=../rules",
            "check-ignore",
            "--no-index",
            "-z",
            "--stdin",
            "-v",
            "-n",
        ]);

        let mut input = Vec::new();
        for path in paths {
            // 避免以冒号开头的文件名被 Git 当成 pathspec 魔术。
            let path = path.as_ref();
            if path.starts_with(b":") {
                input.extend_from_slice(b"./");
            }
            input.extend_from_slice(path);
            input.push(0);
        }
        // Git 在 --stdin 模式下逐条刷新输出。用临时文件作为标准输入输出，
        // 避免大批路径在两条管道之间反复唤醒读写进程。
        let mut stdin = tempfile::tempfile_in(root)?;
        stdin.write_all(&input)?;
        stdin.rewind()?;
        let mut stdout = tempfile::tempfile_in(root)?;
        let output = cmd
            .stdin(stdin)
            .stdout(stdout.try_clone()?)
            .output()
            .map_err(|e| Error::new("git", format!("无法启动 git check-ignore：{e}")))?;
        let out = git::Out::from_output(output);
        if out.code != 1 {
            out.checked(|| "匹配文件分类规则（git check-ignore）".into())?;
        }
        stdout.rewind()?;
        let mut records = Vec::new();
        stdout.read_to_end(&mut records)?;
        parse_matches(&records, paths)
    }
}

fn isolated<'a>(cmd: &'a mut Command, root: &Path) -> &'a mut Command {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("empty-config"))
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_LITERAL_PATHSPECS")
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS")
        .env_remove("GIT_DEFAULT_HASH")
        .env_remove("GIT_DEFAULT_REF_FORMAT")
}

fn parse_matches(mut stdout: &[u8], paths: &[impl AsRef<[u8]>]) -> Result<Vec<bool>> {
    let invalid = || Error::new("git", "git check-ignore 返回了不完整或不同序的路径");
    let mut field = || {
        let value = CStr::from_bytes_until_nul(stdout).map_err(|_| invalid())?;
        stdout = &stdout[value.to_bytes_with_nul().len()..];
        Ok::<_, Error>(value.to_bytes())
    };
    let mut hits = Vec::with_capacity(paths.len());
    for path in paths {
        let _source = field()?;
        let _line = field()?;
        let pattern = field()?;
        let echoed = field()?;
        let path = path.as_ref();
        if echoed != path && !(path.starts_with(b":") && echoed.strip_prefix(b"./") == Some(path)) {
            return Err(invalid());
        }
        hits.push(!pattern.is_empty() && !pattern.starts_with(b"!"));
    }
    if !stdout.is_empty() {
        return Err(invalid());
    }
    Ok(hits)
}
