//! 统一的 `git diff`（固定带 `--no-ext-diff --no-relative -c core.quotePath=false -z`，
//! 按 `-z` 解析、零八进制转义解码）、批量读对象（`cat-file --batch`）以及带来源的配置读取。

use super::{Git, Out, RepoDirs, command, command_for, output};
use crate::{Result, err};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 单个文件的改动块（新旧两侧 1-based 行号与行数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
}

/// `diff_raw_hunks` 对单个文件的结构化结果：路径来自 `--raw -z`（无转义），附新旧对象号与改动块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEntry {
    pub path: String,
    pub status: char,
    pub old_mode: String,
    pub new_mode: String,
    pub old_oid: String,
    pub new_oid: String,
    pub hunks: Vec<DiffHunk>,
}

/// 全 kit 唯一的 `git diff` 入口：始终固定加上 `--no-ext-diff --no-relative --no-renames -z`
/// （连同 `command` / `command_for` 固定的 `-c core.quotePath=false`），不受用户 `diff.relative`、
/// `diff.external`、`core.quotePath` 影响。
fn run_diff_z(
    mut cmd: Command,
    extra_args: &[&str],
    from: &str,
    to: &str,
    paths: &[&str],
) -> Result<Out> {
    cmd.args([
        "diff",
        "--no-ext-diff",
        "--no-relative",
        "--no-renames",
        "-z",
    ]);
    cmd.args(extra_args);
    cmd.args([from, to, "--"]);
    cmd.args(paths);
    output(&mut cmd, None)?.checked(|| format!("git diff {from} {to}"))
}

/// 两个提交（或树）之间变动过的文件路径（不探测重命名、不受 `diff.relative`/`diff.external` 影响，
/// NUL 分隔原样不转义）。
pub fn diff_names(dir: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    if from == to {
        return Ok(Vec::new());
    }
    let out = run_diff_z(command(dir), &["--name-only"], from, to, &[])?;
    Ok(out.records())
}

/// 同 [`diff_names`]，显式绑定到已发现的 [`RepoDirs`]（支持 `GIT_DIR`/`GIT_WORK_TREE` 布局）。
pub fn diff_names_at(dirs: &RepoDirs, from: &str, to: &str) -> Result<Vec<String>> {
    if from == to {
        return Ok(Vec::new());
    }
    let out = run_diff_z(command_for(dirs), &["--name-only"], from, to, &[])?;
    Ok(out.records())
}

impl Git {
    /// 一次读取多对（版本提交号，基线提交号）的文件变化，均传完整提交号。
    /// 结果按输入顺序返回，每项是（文件名列表，文件总数）。limit 只限制每项保留的名字数。
    pub fn diff_names_batch(
        &self,
        versions: &[(&str, &str)],
        limit: Option<usize>,
    ) -> Result<Vec<(Vec<String>, usize)>> {
        if versions.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = String::new();
        for (commit, base) in versions {
            input.push_str(commit);
            input.push(' ');
            input.push_str(base);
            input.push('\n');
        }
        let out = self
            .run_input(
                &[
                    "diff-tree",
                    "--stdin",
                    "--always",
                    "--format=%x00%H",
                    "--name-only",
                    "--no-ext-diff",
                    "--no-relative",
                    "--no-renames",
                    "-r",
                    "-z",
                ],
                Some(input.as_bytes()),
            )?
            .checked(|| "读取版本差异".into())?;

        // --always 让空差异也有记录。提交头多写的 NUL 与前一项的结尾合成双 NUL，
        // 和文件同名的提交也能按边界分开。首个文件名前只去掉 Git 添加的一个换行。
        let text = String::from_utf8_lossy(&out.stdout);
        let mut records = text.trim_start_matches('\0').split("\0\0");
        let mut results = Vec::with_capacity(versions.len());
        for &(commit, _) in versions {
            let mut fields = records.next().unwrap_or_default().split_terminator('\0');
            if fields.next() != Some(commit) {
                return err("git", format!("版本 {commit} 的文件差异缺失或顺序错误"));
            }
            let mut names = Vec::new();
            let mut total = 0;
            for path in fields {
                if limit.is_none_or(|n| total < n) {
                    let path = if total == 0 {
                        path.strip_prefix('\n').unwrap_or(path)
                    } else {
                        path
                    };
                    names.push(path.to_owned());
                }
                total += 1;
            }
            results.push((names, total));
        }
        Ok(results)
    }
}

/// 一次 `git diff --raw -p -U0 --no-abbrev --no-color --no-renames -z` 同时拿到：
/// - 未转义的仓库相对路径（来自 `--raw -z`）；
/// - 状态码（`A`/`M`/`D`/`T`）与完整新旧 blob 对象号；
/// - 逐文件对应的所有 `@@` 改动块（无需解析 `---`/`+++` 中的路径或八进制转义）。
pub fn diff_raw_hunks(dir: &Path, from: &str, to: &str, paths: &[&str]) -> Result<Vec<DiffEntry>> {
    if from == to {
        return Ok(Vec::new());
    }
    let out = run_diff_z(
        command(dir),
        &[
            "--raw",
            "-p",
            "-U0",
            "--no-abbrev",
            "--no-color",
            "--submodule=short",
        ],
        from,
        to,
        paths,
    )?;
    parse_raw_and_patch(&out.stdout)
}

/// 同 [`diff_raw_hunks`]，显式绑定到已发现的 [`RepoDirs`]。
pub fn diff_raw_hunks_at(
    dirs: &RepoDirs,
    from: &str,
    to: &str,
    paths: &[&str],
) -> Result<Vec<DiffEntry>> {
    if from == to {
        return Ok(Vec::new());
    }
    let out = run_diff_z(
        command_for(dirs),
        &[
            "--raw",
            "-p",
            "-U0",
            "--no-abbrev",
            "--no-color",
            "--submodule=short",
        ],
        from,
        to,
        paths,
    )?;
    parse_raw_and_patch(&out.stdout)
}

fn parse_raw_and_patch(stdout: &[u8]) -> Result<Vec<DiffEntry>> {
    if stdout.is_empty() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos < stdout.len() {
        if stdout[pos] == 0 {
            pos += 1;
            break;
        }
        if stdout[pos] != b':' {
            break;
        }
        let Some(meta_end) = stdout[pos..].iter().position(|&b| b == 0) else {
            return err("git", "git diff --raw -z 输出不完整（缺少元信息分隔符）");
        };
        let meta = std::str::from_utf8(&stdout[pos + 1..pos + meta_end])
            .map_err(|e| crate::Error::new("git", format!("git diff --raw 元信息非 UTF-8：{e}")))?;
        pos += meta_end + 1;

        let Some(path_end) = stdout[pos..].iter().position(|&b| b == 0) else {
            return err("git", "git diff --raw -z 输出不完整（缺少路径分隔符）");
        };
        let path = String::from_utf8_lossy(&stdout[pos..pos + path_end]).into_owned();
        pos += path_end + 1;

        let mut parts = meta.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(status_str)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return err("git", format!("无法解析 git diff --raw 行：{meta}"));
        };
        let status = status_str.chars().next().unwrap_or('M');
        entries.push(DiffEntry {
            path,
            status,
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            hunks: Vec::new(),
        });
    }

    let patch_text = String::from_utf8_lossy(&stdout[pos..]);
    let blocks = parse_patch_blocks(&patch_text);
    let mut block_idx = 0usize;
    for entry in &mut entries {
        // 类型变更（`T`，如普通文件 ↔ 符号链接）在 `-p` 中会输出删旧、建新两段 `diff --git`。
        let take = if entry.status == 'T' { 2 } else { 1 };
        for _ in 0..take {
            if let Some(block) = blocks.get(block_idx) {
                entry.hunks.extend_from_slice(block);
                block_idx += 1;
            }
        }
    }
    Ok(entries)
}

fn parse_patch_blocks(text: &str) -> Vec<Vec<DiffHunk>> {
    let mut blocks: Vec<Vec<DiffHunk>> = Vec::new();
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            blocks.push(Vec::new());
            continue;
        }
        if let Some(hunk) = parse_hunk_header(line)
            && let Some(cur) = blocks.last_mut()
        {
            cur.push(hunk);
        }
    }
    blocks
}

fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, after_old) = rest.split_once(" +")?;
    let (new_part, _) = after_old.split_once(" @@")?;
    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Some(DiffHunk {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

fn parse_range(text: &str) -> Option<(usize, usize)> {
    match text.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    }
}

/// 一次 `git cat-file --batch` 批量读取多个对象内容；结果与 `specs` 一一对应，
/// 对象缺失或歧义时对应位置为 `None`。
pub fn cat_file_batch(dir: &Path, specs: &[&str]) -> Result<Vec<Option<Vec<u8>>>> {
    if specs.iter().all(|name| super::objects::fixed(name)) {
        let dirs = super::discover_dirs(dir, false)?;
        return cat_file_batch_at(&dirs, specs);
    }
    if super::read::IN_PROCESS.get().is_some()
        && let Ok(dirs) = super::discover_dirs(dir, false)
        && let Some(objects) = cat_file_in_process(&dirs, specs)
    {
        return Ok(objects);
    }
    cat_file_batch_cmd(command(dir), specs)
}

/// 同 [`cat_file_batch`]，显式绑定到已发现的 [`RepoDirs`]。
pub fn cat_file_batch_at(dirs: &RepoDirs, specs: &[&str]) -> Result<Vec<Option<Vec<u8>>>> {
    if specs.iter().all(|name| super::objects::fixed(name))
        && (dirs.common_dir == dirs.git_dir || dirs.git_dir.join("commondir").is_file())
    {
        return super::objects::bodies(&dirs.common_dir, specs, false);
    }
    if let Some(objects) = cat_file_in_process(dirs, specs) {
        return Ok(objects);
    }
    cat_file_batch_cmd(command_for(dirs), specs)
}

fn cat_file_in_process(dirs: &RepoDirs, specs: &[&str]) -> Option<Vec<Option<Vec<u8>>>> {
    let backend = super::read::IN_PROCESS.get()?;
    if dirs.common_dir != dirs.git_dir && !dirs.git_dir.join("commondir").is_file() {
        return None;
    }
    (backend.objects)(&dirs.git_dir, specs, false)
}

/// 用调用方的 Git 环境读一批对象（如接收钩子的临时对象目录）。
pub fn cat_file_batch_cmd(cmd: Command, specs: &[&str]) -> Result<Vec<Option<Vec<u8>>>> {
    cat_file_batch_filtered(cmd, specs, None)
}

pub(super) fn cat_file_batch_filtered(
    mut cmd: Command,
    specs: &[&str],
    kind: Option<&str>,
) -> Result<Vec<Option<Vec<u8>>>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for spec in specs {
        input.extend_from_slice(spec.as_bytes());
        input.push(b'\n');
    }
    cmd.args(["cat-file", "--batch"]);
    let out = output(&mut cmd, Some(&input))?.checked(|| "git cat-file --batch".into())?;
    parse_cat_file_batch(&out.stdout, specs.len(), kind)
}

fn parse_cat_file_batch(
    stdout: &[u8],
    expected: usize,
    kind: Option<&str>,
) -> Result<Vec<Option<Vec<u8>>>> {
    let mut results = Vec::with_capacity(expected);
    let mut pos = 0usize;
    while pos < stdout.len() && results.len() < expected {
        let Some(nl) = stdout[pos..].iter().position(|&b| b == b'\n') else {
            return err("git", "git cat-file --batch 输出不完整（缺少头部换行）");
        };
        let header = std::str::from_utf8(&stdout[pos..pos + nl])
            .map_err(|e| crate::Error::new("git", format!("cat-file 头部非 UTF-8：{e}")))?;
        pos += nl + 1;

        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            results.push(None);
            continue;
        }
        let mut parts = header.split_whitespace();
        let (Some(_oid), Some(object_kind), Some(size_str)) =
            (parts.next(), parts.next(), parts.next())
        else {
            results.push(None);
            continue;
        };
        let Ok(size) = size_str.parse::<usize>() else {
            results.push(None);
            continue;
        };
        if pos + size > stdout.len() {
            return err("git", "git cat-file --batch 对象体截断");
        }
        results.push(
            kind.is_none_or(|kind| kind == object_kind)
                .then(|| stdout[pos..pos + size].to_vec()),
        );
        pos += size;
        if stdout.get(pos) == Some(&b'\n') {
            pos += 1;
        }
    }
    while results.len() < expected {
        results.push(None);
    }
    Ok(results)
}

/// 一条带作用域与来源的 git 配置项（来自 `git config --includes --show-scope --show-origin --null --list`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOriginEntry {
    /// 作用域标签：`system` / `global` / `local` / `worktree` / `command` / `submodule` 等。
    pub scope: String,
    /// 来源标签：通常为 `file:<path>`、`command line:`、`blob:<oid>` 等。
    pub origin: String,
    /// 完整键名（节名与变量名小写，子节名保持原大小写，如 `aigit-agent.host.demo.path`）。
    pub key: String,
    /// 配置值（UTF-8 有损视图，无值布尔键为空字符串，保留多行值）。
    pub value: String,
    /// 配置值的原始字节（供需要严格校验 UTF-8 路径的调用方使用）。
    pub raw_value: Vec<u8>,
}

impl ConfigOriginEntry {
    /// 若来源是磁盘文件（`file:<path>`），返回该文件路径。
    pub fn file_path(&self) -> Option<PathBuf> {
        self.origin.strip_prefix("file:").map(PathBuf::from)
    }

    /// 若配置值原始字节本身是有效 UTF-8，返回其切片；非 UTF-8 返回 `None`。
    pub fn value_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.raw_value).ok()
    }
}

/// 一次 `git config --includes --show-scope --show-origin --null --list` 读取全部生效配置、
/// 作用域与来源文件，供配置缓存校验、按前缀筛选与本地宿主登记共用。配置文件语法损坏时返回
/// `Err("config", …)`。不注入 `-c core.quotePath=false`，避免在 `--show-origin` 中混入伪
/// `command line:` 条目。
pub fn config_list_with_origin_at(dirs: &RepoDirs) -> Result<Vec<ConfigOriginEntry>> {
    Ok(super::config::read(dirs)?
        .entries
        .iter()
        .map(|(entry, _)| entry.clone())
        .collect())
}

#[cfg(test)]
fn parse_config_origin_records(stdout: &[u8]) -> Result<Vec<ConfigOriginEntry>> {
    Ok(parse_config_entries(stdout)
        .into_iter()
        .map(|(entry, _)| entry)
        .collect())
}

pub(super) fn parse_config_entries(stdout: &[u8]) -> Vec<(ConfigOriginEntry, bool)> {
    if stdout.is_empty() {
        return Vec::new();
    }
    let mut parts = stdout.split(|&b| b == 0).peekable();
    let mut entries = Vec::new();
    while let Some(scope_bytes) = parts.next() {
        if scope_bytes.is_empty() && parts.peek().is_none() {
            break;
        }
        let Some(origin_bytes) = parts.next() else {
            break;
        };
        let Some(kv_bytes) = parts.next() else {
            break;
        };
        let scope = String::from_utf8_lossy(scope_bytes).into_owned();
        let origin = String::from_utf8_lossy(origin_bytes).into_owned();
        let (key, raw_value) = match kv_bytes.iter().position(|&b| b == b'\n') {
            Some(pos) => (
                String::from_utf8_lossy(&kv_bytes[..pos]).into_owned(),
                kv_bytes[pos + 1..].to_vec(),
            ),
            None => (String::from_utf8_lossy(kv_bytes).into_owned(), Vec::new()),
        };
        let value = String::from_utf8_lossy(&raw_value).into_owned();
        entries.push((
            ConfigOriginEntry {
                scope,
                origin,
                key,
                value,
                raw_value,
            },
            kv_bytes.contains(&b'\n'),
        ));
    }
    entries
}

#[cfg(test)]
mod config_origin_tests {
    use super::*;

    #[test]
    fn parse_config_origin_records_preserves_scope_origin_and_raw_bytes() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"global\0file:/home/u/.gitconfig\0aigit-agent.host.out.path\n/nope\0",
        );
        raw.extend_from_slice(b"local\0file:.git/config\0aigit-agent.host.Bad.path\n/bin/x\xff\0");
        raw.extend_from_slice(b"local\0file:.git/config\0aigit-agent.wake\0");
        raw.extend_from_slice(
            b"worktree\0file:.git/worktrees/a/config.worktree\0aigit-agent.check\na\nb\0",
        );

        let entries = parse_config_origin_records(&raw).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].scope, "global");
        assert_eq!(
            entries[0].file_path(),
            Some(PathBuf::from("/home/u/.gitconfig"))
        );
        assert_eq!(entries[0].value_utf8(), Some("/nope"));

        assert_eq!(entries[1].scope, "local");
        assert_eq!(entries[1].key, "aigit-agent.host.Bad.path");
        assert_eq!(entries[1].raw_value, b"/bin/x\xff");
        assert_eq!(entries[1].value_utf8(), None);

        assert_eq!(entries[2].key, "aigit-agent.wake");
        assert!(entries[2].raw_value.is_empty());
        assert_eq!(entries[2].value_utf8(), Some(""));

        assert_eq!(entries[3].scope, "worktree");
        assert_eq!(entries[3].value, "a\nb");
    }
}
