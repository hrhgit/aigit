//! 仓库的文件类别声明。规则由隔离的 Git 解释，路径和规则保留原始字节。

use crate::{Error, Result, err, git};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Seek, Write};
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

pub const KEEP: &str = "aigit-keep.dir";

/// 本机配置只接受根目录下的字面目录。空目录也要保护其上层缓存。
pub fn keep_dirs(git: &git::Git) -> Result<Vec<std::path::PathBuf>> {
    git.config_local_all(KEEP)?
        .into_iter()
        .map(|value| {
            let Some(dir) = value.strip_prefix('/').and_then(|v| v.strip_suffix('/')) else {
                return err("config", "留底目录须以 / 开头和结尾");
            };
            if dir.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || part.eq_ignore_ascii_case(".git")
                    || part.contains(['\\', '*', '?', '[', ']', ':'])
                    || part.chars().any(char::is_control)
            }) {
                return err("config", "留底目录须为仓库内的字面路径");
            }
            Ok(dir.into())
        })
        .collect()
}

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
        let mut input = BufWriter::new(tempfile::tempfile_in(self.sandbox()?)?);
        for path in paths {
            write_path(&mut input, path.as_ref())?;
        }
        let mut replies = self.query(rules, input.into_inner().map_err(|e| e.into_error())?)?;
        let mut hits = Vec::with_capacity(paths.len());
        for path in paths {
            hits.push(replies.hit(path.as_ref())?);
        }
        replies.finish()?;
        Ok(hits)
    }

    /// 标准输入输出用临时文件，让 Git 和调用方都能按批读写。
    fn query(&mut self, rules: &Rules, mut stdin: File) -> Result<Replies<BufReader<File>>> {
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
        Ok(Replies::new(BufReader::new(stdout)))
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

/// 避免冒号开头的文件名被 Git 当成 pathspec 魔术。
fn write_path(input: &mut impl Write, path: &[u8]) -> Result<()> {
    if path.starts_with(b":") {
        input.write_all(b"./")?;
    }
    input.write_all(path)?;
    input.write_all(&[0])?;
    Ok(())
}

fn invalid() -> Error {
    Error::new("git", "git check-ignore 返回了不完整或不同序的路径")
}

fn field(reader: &mut impl BufRead, buffer: &mut Vec<u8>) -> Result<()> {
    buffer.clear();
    reader.read_until(0, buffer)?;
    if buffer.pop() != Some(0) {
        return Err(invalid());
    }
    Ok(())
}

struct Replies<R> {
    output: R,
    buffer: Vec<u8>,
}

impl<R: BufRead> Replies<R> {
    fn new(output: R) -> Self {
        Self {
            output,
            buffer: Vec::new(),
        }
    }

    fn hit(&mut self, path: &[u8]) -> Result<bool> {
        field(&mut self.output, &mut self.buffer)?; // 规则文件
        field(&mut self.output, &mut self.buffer)?; // 行号
        field(&mut self.output, &mut self.buffer)?;
        let matched = !self.buffer.is_empty() && !self.buffer.starts_with(b"!");
        field(&mut self.output, &mut self.buffer)?;
        if self.buffer != path
            && !(path.starts_with(b":") && self.buffer.strip_prefix(b"./") == Some(path))
        {
            return Err(invalid());
        }
        Ok(matched)
    }

    fn finish(mut self) -> Result<()> {
        if !self.output.fill_buf()?.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
}

/// 同一套规则下分组收集路径。复用交给 Git 的输入文件核实回包，
/// 只记每组的路径数和需要还原前缀的位置。
#[derive(Default)]
pub struct PathGroups {
    input: Option<BufWriter<File>>,
    lengths: Vec<usize>,
    escaped: VecDeque<(usize, usize)>,
}

/// 一组路径的写入端。前一组写完才能开始下一组。
pub struct PathGroup<'a>(&'a mut PathGroups);

impl PathGroup<'_> {
    pub fn push(&mut self, path: &[u8]) -> Result<()> {
        let groups = &mut self.0;
        if groups.input.is_none() {
            groups.input = Some(BufWriter::new(tempfile::tempfile()?));
        }
        let input = groups.input.as_mut().expect("已有输入文件");
        write_path(input, path)?;
        let group = groups.lengths.len() - 1;
        if path.starts_with(b":") {
            groups.escaped.push_back((group, groups.lengths[group]));
        }
        groups.lengths[group] += 1;
        Ok(())
    }
}

impl PathGroups {
    /// 空组也保留位置，直到写入第一条路径才创建输入文件。
    pub fn group(&mut self) -> PathGroup<'_> {
        self.lengths.push(0);
        PathGroup(self)
    }

    /// 每组取首个命中的原始路径。即使已命中也要核完这组的其余回包。
    pub fn first_matches(
        mut self,
        matcher: &mut Matcher,
        rules: &Rules,
    ) -> Result<Vec<Option<Vec<u8>>>> {
        let mut first = vec![None; self.lengths.len()];
        let Some(input) = self.input.filter(|_| !rules.is_empty()) else {
            return Ok(first);
        };
        let mut file = input.into_inner().map_err(|e| e.into_error())?;
        let mut replies = matcher.query(rules, file.try_clone()?)?;
        file.rewind()?;
        let mut input = BufReader::new(file);
        let mut path = Vec::new();
        for (group, length) in self.lengths.into_iter().enumerate() {
            for i in 0..length {
                field(&mut input, &mut path)?;
                let raw = if self.escaped.front() == Some(&(group, i)) {
                    self.escaped.pop_front();
                    path.strip_prefix(b"./").ok_or_else(invalid)?
                } else {
                    &path[..]
                };
                if replies.hit(raw)? && first[group].is_none() {
                    first[group] = Some(raw.to_vec());
                }
            }
        }
        replies.finish()?;
        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_matches_keep_empty_groups_raw_names_and_negation() {
        let rules = Rules::from_patterns(["*.key", "!example.key"]);
        let mut matcher = Matcher::default();
        let mut groups = PathGroups::default();
        let mut block = groups.group();
        block.push(b"example.key").unwrap();
        block.push(b":new\nline.key").unwrap();
        block.push(b"later.key").unwrap();
        groups.group();
        let mut block = groups.group();
        for i in 0..2048 {
            block.push(format!("cache/part-{i}").as_bytes()).unwrap();
        }
        block.push(b"cache/a b.key").unwrap();
        groups.group().push(b"example.key").unwrap();
        groups.group().push(b":new\nline.key").unwrap();
        let paths: &[&[u8]] = &[b"example.key", b":new\nline.key", b"cache/a b.key"];
        assert_eq!(matcher.matches(&rules, paths).unwrap(), [false, true, true]);
        assert_eq!(
            groups.first_matches(&mut matcher, &rules).unwrap(),
            [
                Some(paths[1].to_vec()),
                None,
                Some(paths[2].to_vec()),
                None,
                Some(paths[1].to_vec())
            ],
        );
    }

    #[test]
    #[cfg(unix)]
    fn non_utf8_names_retain_their_original_bytes_in_each_group() {
        let rules = Rules::from_patterns(["*.key"]);
        let mut matcher = Matcher::default();
        let mut groups = PathGroups::default();
        let paths = [b"dir/\xff.key", b"dir/\xfe.key"];
        for path in paths {
            groups.group().push(path).unwrap();
        }
        assert_eq!(
            groups.first_matches(&mut matcher, &rules).unwrap(),
            paths.map(|name| Some(name.to_vec())),
        );
    }

    #[test]
    fn empty_groups_need_no_git_and_replies_must_cover_each_path() {
        let mut matcher = Matcher::default();
        let mut groups = PathGroups::default();
        groups.group();
        let rules = Rules::from_patterns(["*"]);
        assert_eq!(groups.first_matches(&mut matcher, &rules).unwrap(), [None]);
        assert!(matcher.sandbox.is_none());

        let mut replies = Replies::new(&b"\0\0\0a\0\0\0\0b\0"[..]);
        assert!(!replies.hit(b"a").unwrap());
        assert!(replies.finish().is_err());
        for invalid in [&b"\0\0\0a"[..], &b"\0\0\0b\0"[..], &b"\0\0\0"[..]] {
            assert!(Replies::new(invalid).hit(b"a").is_err());
        }
    }
}
