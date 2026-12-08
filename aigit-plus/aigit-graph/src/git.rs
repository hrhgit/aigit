//! 跑 git：找仓库和 `<AIGIT_DIR>/graph/`，列树、比树、批量读 blob 内容。

use crate::cache::{CachePolicy, DEFAULT_MAX_AGE, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_SNAPSHOTS};
use crate::{Error, Result, err};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use std::io::{BufRead, BufReader, Read, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// 仓库以及依赖图的缓存目录（`<AIGIT_DIR>/graph`）。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub cache_dir: PathBuf,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

/// `git ls-tree` 里的一项普通文件（非子模块、非树）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: String,
    pub blob: String,
}

/// `git diff-tree` 里一项变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDelta {
    pub path: String,
    /// 新 blob；删掉或变成子模块时为 `None`。
    pub new_blob: Option<String>,
}

/// 判断 `s` 是否是规范化的完整 git 对象号（小写 40 位 SHA-1 或 64 位 SHA-256 十六进制串）。
pub fn is_full_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 解析 `git cat-file --batch-check=%(objectname) %(objecttype)` 输出中的单行，
/// 类型与 `expected_kind` 一致且对象号有效时返回对象号。
fn parse_batch_check_line(line: &str, expected_kind: &str) -> Option<String> {
    let mut parts = line.split_whitespace();
    let oid = parts.next()?;
    let kind = parts.next()?;
    if parts.next().is_some() || kind != expected_kind || !is_full_oid(oid) {
        return None;
    }
    Some(oid.to_string())
}

impl Repo {
    /// 从 `start` 找仓库；数据目录优先取环境变量 `AIGIT_DIR`。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        Ok(Self::from_git(git))
    }

    /// 从 `start` 找仓库，数据目录用明确给出的 `data_dir`，不读环境变量 `AIGIT_DIR`。
    /// 在进程里建图的测试和别的插件用它，免得被外面的 `AIGIT_DIR` 带到别的仓库的缓存上
    /// （正式的命令照 git 认 `GIT_DIR` 的做法，仍用 `discover` 认 `AIGIT_DIR`）。
    pub fn open(start: &Path, data_dir: &Path) -> Result<Self> {
        let mut git = Git::discover(start, false)?;
        git.data_dir = data_dir.to_path_buf();
        Ok(Self::from_git(git))
    }

    /// 从 `start` 找仓库，数据目录用默认的 `<git 公共目录>/aigit`，不读环境变量 `AIGIT_DIR`。
    pub fn open_default(start: &Path) -> Result<Self> {
        let mut git = Git::discover(start, false)?;
        git.data_dir = git.common_dir.join("aigit");
        Ok(Self::from_git(git))
    }

    /// 从已经打开的 `aigit_plugin_kit::git::Git` 构造。
    pub fn from_git(git: Git) -> Self {
        let cache_dir = git.data_dir.join("graph");
        Self { git, cache_dir }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// 从 git 配置读取缓存淘汰策略（`aigit-graph.cacheMaxAgeDays` 默认 30，`aigit-graph.cacheMaxEntries` 默认 50000，
    /// `aigit-graph.snapshotMaxEntries` 默认 32；写 0 关闭对应项；非数字显式报 `config` 错）。
    pub fn cache_policy(&self) -> Result<CachePolicy> {
        let max_age = match self.config("aigit-graph.cacheMaxAgeDays")? {
            None => Some(DEFAULT_MAX_AGE),
            Some(raw) => {
                let days: u64 = raw.trim().parse().map_err(|_| {
                    Error::new(
                        "config",
                        format!("aigit-graph.cacheMaxAgeDays 需要非负整数，不是 {raw:?}"),
                    )
                })?;
                (days > 0).then(|| Duration::from_secs(days.saturating_mul(86_400)))
            }
        };
        let max_entries = match self.config("aigit-graph.cacheMaxEntries")? {
            None => Some(DEFAULT_MAX_ENTRIES),
            Some(raw) => {
                let n: usize = raw.trim().parse().map_err(|_| {
                    Error::new(
                        "config",
                        format!("aigit-graph.cacheMaxEntries 需要非负整数，不是 {raw:?}"),
                    )
                })?;
                (n > 0).then_some(n)
            }
        };
        let max_snapshots = match self.config("aigit-graph.snapshotMaxEntries")? {
            None => Some(DEFAULT_MAX_SNAPSHOTS),
            Some(raw) => {
                let n: usize = raw.trim().parse().map_err(|_| {
                    Error::new(
                        "config",
                        format!("aigit-graph.snapshotMaxEntries 需要非负整数，不是 {raw:?}"),
                    )
                })?;
                (n > 0).then_some(n)
            }
        };
        Ok(CachePolicy {
            max_age,
            max_entries,
            max_snapshots,
        })
    }

    /// 把给定的修订号解析成完整提交号；不给时默认主干（`refs/aigit/main`），还没有主干时退到 `HEAD`。
    pub fn resolve_commit(&self, rev: Option<&str>) -> Result<String> {
        self.resolve_commit_and_tree(rev).map(|(c, _)| c)
    }

    /// 一次 git 调用同时解析修订号的完整提交号与对应的树对象号。
    /// 不给 `rev` 时在同一次调用里优先取主干（`refs/aigit/main`），没有主干时退到 `HEAD`。
    pub fn resolve_commit_and_tree(&self, rev: Option<&str>) -> Result<(String, String)> {
        let input = match rev {
            Some(r) => {
                if r.is_empty() || r.contains(['\n', '\r', '\0']) {
                    return err("no_commit", format!("找不到提交：{r}"));
                }
                format!("{r}^{{commit}}\n{r}^{{tree}}\n")
            }
            None => format!(
                "{MAIN_REF}^{{commit}}\n{MAIN_REF}^{{tree}}\nHEAD^{{commit}}\nHEAD^{{tree}}\n"
            ),
        };
        let out = self
            .run_input(
                &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
                Some(input.as_bytes()),
            )?
            .checked(|| "git cat-file --batch-check".to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        match rev {
            Some(r) => {
                if lines.len() >= 2
                    && let (Some(c), Some(t)) = (
                        parse_batch_check_line(lines[0], "commit"),
                        parse_batch_check_line(lines[1], "tree"),
                    )
                {
                    return Ok((c, t));
                }
                err("no_commit", format!("找不到提交：{r}"))
            }
            None => {
                if lines.len() >= 2
                    && let (Some(c), Some(t)) = (
                        parse_batch_check_line(lines[0], "commit"),
                        parse_batch_check_line(lines[1], "tree"),
                    )
                {
                    return Ok((c, t));
                }
                if lines.len() >= 4
                    && let (Some(c), Some(t)) = (
                        parse_batch_check_line(lines[2], "commit"),
                        parse_batch_check_line(lines[3], "tree"),
                    )
                {
                    return Ok((c, t));
                }
                err(
                    "no_commit",
                    "仓库里既没有主干（refs/aigit/main）也没有 HEAD",
                )
            }
        }
    }

    /// 列出提交树里的所有普通 blob 文件（跳过 gitlink/子模块）。
    pub fn ls_tree(&self, commit: &str) -> Result<Vec<TreeEntry>> {
        let out = self.checked(&["ls-tree", "-r", "-z", commit])?;
        let entries = out
            .records()
            .into_iter()
            .filter_map(|rec| {
                let (meta, path) = rec.split_once('\t')?;
                let mut parts = meta.split_whitespace();
                let mode = parts.next()?;
                let kind = parts.next()?;
                let oid = parts.next()?;
                // 只看普通文件（100644/100755）；跳过符号链接 120000 和子模块 160000。
                if kind != "blob" || (mode != "100644" && mode != "100755") {
                    return None;
                }
                Some(TreeEntry {
                    path: path.to_string(),
                    blob: oid.to_string(),
                })
            })
            .collect();
        Ok(entries)
    }

    /// 比较两个提交的树，给出增删改的文件清单（不做重命名检测）。
    pub fn diff_tree(&self, from: &str, to: &str) -> Result<Vec<TreeDelta>> {
        let out = self.checked(&["diff-tree", "-r", "-z", "--raw", "--no-renames", from, to])?;
        let mut deltas = Vec::new();
        let mut iter = out.records().into_iter();
        while let (Some(meta), Some(path)) = (iter.next(), iter.next()) {
            let fields: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            let [_old_mode, new_mode, _old_oid, new_oid, ..] = fields[..] else {
                continue;
            };
            let is_file = new_mode == "100644" || new_mode == "100755";
            let is_zero = new_oid.bytes().all(|b| b == b'0');
            let new_blob = (is_file && !is_zero).then(|| new_oid.to_string());
            deltas.push(TreeDelta { path, new_blob });
        }
        Ok(deltas)
    }

    /// 一次 `git cat-file --batch` 按顺序读出多个 blob 的原始字节。
    /// 任何一个指定的 blob 读不到或 git 异常退出时返回错误，不静默吞成空内容。
    pub fn read_blobs(&self, oids: &[String]) -> Result<Vec<Vec<u8>>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let mut child = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;

        let mut stdin = child.stdin.take().expect("piped stdin");
        let input: String = oids.iter().map(|o| format!("{o}\n")).collect();
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));

        let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut results = Vec::with_capacity(oids.len());
        let mut read_err: Option<Error> = None;

        for oid in oids {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => {
                    read_err = Some(Error::new(
                        "git",
                        format!("git cat-file 输出提前结束，缺少对象 {oid}"),
                    ));
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    read_err = Some(Error::from(e));
                    break;
                }
            }
            let fields: Vec<&str> = header.split_whitespace().collect();
            let [_, kind, size_str] = fields[..] else {
                read_err = Some(Error::new(
                    "git",
                    format!("读对象 {oid} 失败：{}", header.trim()),
                ));
                break;
            };
            if kind != "blob" {
                read_err = Some(Error::new(
                    "git",
                    format!("对象 {oid} 不是 blob，而是 {kind}"),
                ));
                break;
            }
            let Ok(size) = size_str.parse::<usize>() else {
                read_err = Some(Error::new(
                    "git",
                    format!("对象 {oid} 的大小无法解析：{size_str}"),
                ));
                break;
            };
            let mut data = vec![0u8; size + 1];
            if let Err(e) = reader.read_exact(&mut data) {
                read_err = Some(Error::from(e));
                break;
            }
            data.pop();
            results.push(data);
        }

        drop(reader);
        let _ = writer.join();
        let status = child.wait()?;
        if let Some(e) = read_err {
            return Err(e);
        }
        if !status.success() {
            let mut stderr = String::new();
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut stderr);
            }
            return err(
                "git",
                format!("git cat-file --batch 失败：{}", stderr.trim()),
            );
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::{is_full_oid, parse_batch_check_line};

    #[test]
    fn full_oid_recognizes_canonical_sha1_and_sha256_only() {
        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        let sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(is_full_oid(sha1));
        assert!(is_full_oid(sha256));
        assert!(!is_full_oid(&sha1.to_ascii_uppercase()));
        assert!(!is_full_oid(&sha1[..39]));
        assert!(!is_full_oid("HEAD"));
        assert!(!is_full_oid("refs/aigit/main"));
        assert!(!is_full_oid("0123456789abcdef0123456789abcdef0123456g"));
    }

    #[test]
    fn batch_check_line_validates_kind_and_oid() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse_batch_check_line(&format!("{oid} commit"), "commit").as_deref(),
            Some(oid)
        );
        assert_eq!(
            parse_batch_check_line(&format!("{oid} tree"), "commit"),
            None
        );
        assert_eq!(
            parse_batch_check_line("HEAD^{commit} missing", "commit"),
            None
        );
        assert_eq!(parse_batch_check_line("bad commit", "commit"), None);
        assert_eq!(
            parse_batch_check_line(&format!("{oid} commit extra"), "commit"),
            None
        );
    }
}
