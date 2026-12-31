//! 跑 git：找仓库、读配置（共用的 `aigit_plugin_kit::git`），读树和文件、搜名字、
//! 读主干的历史和说明。

use crate::{Result, err};
use aigit_plugin_kit::git::{Git, Out};
use std::io::Write;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub use aigit_plugin_kit::git::MAIN_REF;

static NEXT_GREP_TMP: AtomicU64 = AtomicU64::new(0);

/// 这个仓库，和插件自己的目录（在 aigit 数据目录里）。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub state_dir: PathBuf,
    empty_tree: OnceLock<String>,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

/// 主干上的一个提交（含合并提交侧边带进来的提交）。
#[derive(Debug, Clone)]
pub struct MainCommit {
    pub commit: String,
    pub time: i64,
    pub change: Option<String>,
    pub note: String,
}

/// 在主干历史里查到的归因结果：对应的主干提交号与 `Aigit-Change` 改动号。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MainWho {
    pub commit: Option<String>,
    pub change: Option<String>,
}

impl Repo {
    /// 从 `start` 找仓库（忽略环境里的 `GIT_DIR` 等定位变量，避免覆盖 `-C`）。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        let state_dir = git.data_dir.join("crosscheck");
        Ok(Self {
            git,
            state_dir,
            empty_tree: OnceLock::new(),
        })
    }

    fn empty_tree(&self) -> Result<&str> {
        if let Some(oid) = self.empty_tree.get() {
            return Ok(oid.as_str());
        }
        let oid = self
            .run_input(&["hash-object", "-t", "tree", "--stdin"], Some(b""))?
            .checked(|| "计算空树对象".to_string())?
            .text();
        Ok(self.empty_tree.get_or_init(|| oid).as_str())
    }

    /// `base..tip` 的改动，不带上下文。
    pub fn diff(&self, base: &str, tip: &str) -> Result<String> {
        let out = self.checked(&[
            "diff",
            "-U0",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
            tip,
        ])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// 提交里符合路径通配的文件。
    pub fn ls_files(&self, commit: &str, specs: &[String]) -> Result<Vec<String>> {
        // `ls-tree` 不认 `:(glob)`，用“空树到这个提交的 diff”列文件。
        let empty = self.empty_tree()?;
        let mut args = vec![
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            empty,
            commit,
            "--",
        ];
        args.extend(specs.iter().map(String::as_str));
        let out = self.run(&args)?;
        Ok(out.checked(|| format!("读 {commit} 的树"))?.records())
    }

    /// `base..tip` 之间变动过且符合路径通配的文件。
    pub fn changed_files(&self, base: &str, tip: &str, specs: &[String]) -> Result<Vec<String>> {
        if base == tip {
            return Ok(vec![]);
        }
        let mut args = vec!["diff", "--name-only", "-z", "--no-renames", base, tip, "--"];
        args.extend(specs.iter().map(String::as_str));
        let out = self.run(&args)?;
        Ok(out
            .checked(|| format!("读 {base}..{tip} 变动路径"))?
            .records())
    }

    /// 一次读出提交里几个文件的内容（二进制文件跳过）。
    pub fn read_files(&self, commit: &str, paths: &[String]) -> Result<Vec<(String, String)>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let mut input = Vec::new();
        for p in paths {
            writeln!(input, "{commit}:{p}")?;
        }
        let out = self
            .run_input(&["cat-file", "--batch"], Some(&input))?
            .checked(|| format!("读 {commit} 的文件内容"))?;
        let mut res = Vec::new();
        let mut rest = &out.stdout[..];
        for p in paths {
            let Some(nl) = rest.iter().position(|b| *b == b'\n') else {
                return err("git", format!("读 {commit} 的文件内容时输出提前结束"));
            };
            let header = String::from_utf8_lossy(&rest[..nl]).into_owned();
            rest = &rest[nl + 1..];
            if header.ends_with(" missing") || header == "missing" {
                continue;
            }
            let Some(size) = header
                .rsplit(' ')
                .next()
                .and_then(|s| s.parse::<usize>().ok())
            else {
                return err("git", format!("git cat-file 输出无法解析：{header}"));
            };
            if rest.len() < size {
                return err("git", format!("读 {commit}:{p} 时内容被截断"));
            }
            let body = &rest[..size];
            rest = &rest[(size + 1).min(rest.len())..];
            if !body.contains(&0) {
                res.push((p.clone(), String::from_utf8_lossy(body).into_owned()));
            }
        }
        Ok(res)
    }

    /// 提交的整棵树里含这些名字（按整词比较，跳过二进制文件）的每一行：文件、行号和那一行。
    pub fn lines_with(&self, commit: &str, names: &[&str]) -> Result<Vec<(String, u32, String)>> {
        let out = self.grep(commit, names, &["-n", "-z"])?;
        // 每一行是 `<提交>:<文件>\0<行号>\0<那一行>\n`。
        let prefix = format!("{commit}:");
        Ok(String::from_utf8_lossy(&out)
            .split('\n')
            .filter_map(|l| {
                let mut parts = l.splitn(3, '\0');
                let name = parts.next()?;
                let no: u32 = parts.next()?.parse().ok()?;
                let text = parts.next()?;
                let path = name.strip_prefix(&prefix).unwrap_or(name);
                // 和读 diff 时一样不要行尾的 `\r`。
                let text = text.strip_suffix('\r').unwrap_or(text);
                Some((path.to_string(), no, text.to_string()))
            })
            .collect())
    }

    /// 依赖图用的仓库：和这里同一个数据目录（`<数据目录>/graph/`）。
    pub fn graph_repo(&self) -> aigit_graph::Repo {
        aigit_graph::Repo::from_git(self.git.clone())
    }

    /// `git grep -w -I -F` 在提交的整棵树里找这些名字。名字多，经临时文件交给 git（放在系统临时目录并用 Drop 清理，不污染状态目录）。
    fn grep(&self, commit: &str, names: &[&str], flags: &[&str]) -> Result<Vec<u8>> {
        if names.is_empty() {
            return Ok(vec![]);
        }
        let file = std::env::temp_dir().join(format!(
            "aigit-crosscheck-grep-{}-{}.txt",
            std::process::id(),
            NEXT_GREP_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        struct TempFile(PathBuf);
        impl Drop for TempFile {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        std::fs::write(&file, names.join("\n") + "\n")?;
        let _guard = TempFile(file.clone());
        let file_arg = file.to_string_lossy().into_owned();
        let mut args = vec!["grep"];
        args.extend(flags);
        args.extend(["-w", "-I", "-F", "-f", &file_arg, commit]);
        let out = self.run(&args)?;
        grep_output(out)
    }

    /// `from..to` 之间主干上新增路径 `path` 的提交和它的改动号（`--diff-filter=A`）。
    pub fn who_added_on_main(
        &self,
        from: &str,
        to: &str,
        path: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        self.who_on_main_filtered(from, to, None, Some(path), Some("A"))
    }

    fn who_on_main_filtered(
        &self,
        from: &str,
        to: &str,
        needle: Option<&str>,
        path: Option<&str>,
        diff_filter: Option<&str>,
    ) -> Result<Option<(String, Option<String>)>> {
        let range = format!("{from}..{to}");
        let s_arg = needle.map(|n| format!("-S{n}"));
        let f_arg = diff_filter.map(|f| format!("--diff-filter={f}"));
        let mut args = vec![
            "log",
            "--topo-order",
            "--no-patch",
            "-1",
            "--format=%H%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)",
        ];
        if let Some(f) = &f_arg {
            args.push(f);
        }
        if let Some(s) = &s_arg {
            args.push(s);
        }
        args.push(&range);
        if let Some(p) = path {
            args.extend(["--", p]);
        }
        let out = self.run(&args)?;
        if out.code != 0 {
            return err("git", format!("git log 失败：{}", out.stderr.trim()));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().next().unwrap_or("").trim();
        if line.is_empty() {
            return Ok(None);
        }
        let (commit, change) = line.split_once('\x1f').unwrap_or((line, ""));
        Ok(Some((commit.to_string(), first_change(change))))
    }

    /// 和 `who_on_main` 一样，但跳过改动 `me` 自己的落地：一个改动分几次落地，早先落地的版本
    /// 不算“别人的改动”。`from..to` 之间动过它的只有 `me` 自己时是 `Ok(None)`；
    /// 找到别人的是 `Ok(Some(MainWho { commit: Some(..), change }))`；
    /// 主干上认不出是哪次落地时返回 `Ok(Some(MainWho { commit: None, change: None }))`。
    pub fn who_on_main_except(
        &self,
        from: &str,
        to: &str,
        needle: Option<&str>,
        path: Option<&str>,
        me: &str,
    ) -> Result<Option<MainWho>> {
        self.who_on_main_except_raw(from, to, needle, false, path, me)
    }

    /// 同 `who_on_main_except`，按标识符整词匹配（`note_seen` 不算 `seen`）。
    pub fn who_on_main_ident_except(
        &self,
        from: &str,
        to: &str,
        ident: &str,
        path: Option<&str>,
        me: &str,
    ) -> Result<Option<MainWho>> {
        let pattern = format!("(^|[^A-Za-z0-9_]){ident}([^A-Za-z0-9_]|$)");
        self.who_on_main_except_raw(from, to, Some(&pattern), true, path, me)
    }

    fn who_on_main_except_raw(
        &self,
        from: &str,
        to: &str,
        needle: Option<&str>,
        pickaxe_regex: bool,
        path: Option<&str>,
        me: &str,
    ) -> Result<Option<MainWho>> {
        let range = format!("{from}..{to}");
        let s_arg = needle.map(|n| format!("-S{n}"));
        let mut args = vec![
            "log",
            "--topo-order",
            "--no-patch",
            "--format=%H%x1f%P%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)",
        ];
        if pickaxe_regex && s_arg.is_some() {
            args.push("--pickaxe-regex");
        }
        if let Some(s) = &s_arg {
            args.push(s);
        }
        args.push(&range);
        if let Some(p) = path {
            args.extend(["--", p]);
        }
        let out = self.run(&args)?;
        if out.code != 0 {
            return err("git", format!("git log 失败：{}", out.stderr.trim()));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut mine = false;
        let mut merge_fallback: Option<MainWho> = None;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let mut parts = line.splitn(3, '\x1f');
            let commit = parts.next().unwrap_or("");
            let parents = parts.next().unwrap_or("");
            let change = parts.next().unwrap_or("");
            let is_merge = parents.split_whitespace().nth(1).is_some();
            match (first_change(change), is_merge) {
                (Some(c), _) if c == me => mine = true,
                (None, true) => {
                    if merge_fallback.is_none() && !commit.is_empty() {
                        merge_fallback = Some(MainWho {
                            commit: Some(commit.to_string()),
                            change: None,
                        });
                    }
                }
                (other, _) => {
                    return Ok(Some(MainWho {
                        commit: (!commit.is_empty()).then(|| commit.to_string()),
                        change: other,
                    }));
                }
            }
        }
        if mine {
            Ok(None)
        } else {
            Ok(Some(merge_fallback.unwrap_or_default()))
        }
    }

    /// 主干最近 `limit` 步（按第一父提交线的步排先后，同一步里由合并提交带进来的侧边提交
    /// 跟在那一步下面，最新的在前），带落地的改动号和 `refs/notes/aigit` 的说明。
    pub fn main_log(&self, limit: usize) -> Result<Vec<MainCommit>> {
        if limit == 0 || self.main_commit()?.is_none() {
            return Ok(vec![]);
        }
        let n = format!("-n{limit}");
        let text = self.ok(&[
            "log",
            "--first-parent",
            &n,
            "--notes=aigit",
            MAIN_LOG_FORMAT,
            MAIN_REF,
        ])?;
        let steps = parse_main_commits(&text);
        let side_limit = limit.max(256);
        let mut sides = self.side_history(&steps, side_limit)?;
        let mut out = Vec::with_capacity(steps.len());
        for (commit, _) in steps {
            let group = sides.remove(&commit.commit);
            out.push(commit);
            if let Some(group) = group {
                out.extend(group);
            }
        }
        Ok(out)
    }

    // 最早一次合并的第一父提交之前的历史，不属于任何一步的新增提交。
    // 从旧向新认领侧边历史，已经出现过的提交在下一步就不再计入。
    fn side_history(
        &self,
        steps: &[(MainCommit, Vec<String>)],
        limit: usize,
    ) -> Result<std::collections::HashMap<String, Vec<MainCommit>>> {
        use std::collections::HashMap;
        let mut groups = HashMap::new();
        let merges: Vec<_> = steps.iter().rev().filter(|(_, p)| p.len() > 1).collect();
        let Some((_, oldest)) = merges.first() else {
            return Ok(groups);
        };
        if let [(step, parents)] = merges.as_slice() {
            let side = self.side_log(&parents[1..], &parents[0], Some(limit))?;
            groups.insert(
                step.commit.clone(),
                side.into_iter().map(|(c, _)| c).collect(),
            );
            return Ok(groups);
        }
        let mut tips = Vec::new();
        for (_, parents) in &merges {
            tips.extend_from_slice(&parents[1..]);
        }
        let mut remaining: HashMap<_, _> = self
            .side_log(&tips, &oldest[0], None)?
            .into_iter()
            .map(|(c, p)| (c.commit.clone(), (c, p)))
            .collect();
        for (step, parents) in steps.iter().rev() {
            remaining.remove(&step.commit);
            if parents.len() < 2 {
                continue;
            }
            let mut side = Vec::new();
            let mut pending = parents[1..].to_vec();
            let mut branches = false;
            while let Some(id) = pending.pop() {
                let Some((commit, previous)) = remaining.remove(&id) else {
                    continue;
                };
                // 有多条可选父链时，仍让 Git 按这一步原有的起点排序。
                branches |= pending.iter().any(|p| remaining.contains_key(p));
                pending.extend(previous);
                if side.len() < limit {
                    side.push(commit);
                }
            }
            if branches {
                side = self
                    .side_log(&parents[1..], &parents[0], Some(limit))?
                    .into_iter()
                    .map(|(c, _)| c)
                    .collect();
            }
            groups.insert(step.commit.clone(), side);
        }
        Ok(groups)
    }

    fn side_log(
        &self,
        tips: &[String],
        exclude: &str,
        limit: Option<usize>,
    ) -> Result<Vec<(MainCommit, Vec<String>)>> {
        let mut args = vec!["log", "--topo-order", "--notes=aigit", MAIN_LOG_FORMAT];
        let count;
        if let Some(n) = limit {
            count = format!("-n{n}");
            args.push(&count);
        }
        args.push("--stdin");
        let revisions = format!("{}\n^{exclude}\n", tips.join("\n"));
        let out = self
            .run_input(&args, Some(revisions.as_bytes()))?
            .checked(|| "读取合并带进来的历史".to_owned())?;
        Ok(parse_main_commits(&out.text()))
    }
}

const MAIN_LOG_FORMAT: &str =
    "--format=%H%x1f%P%x1f%ct%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)%x1f%N%x1e";

fn parse_main_commits(text: &str) -> Vec<(MainCommit, Vec<String>)> {
    aigit_plugin_kit::git::split_log_records(text)
        .filter_map(|rec| {
            let mut f = rec.splitn(5, '\x1f');
            let commit = f.next()?.trim().to_string();
            if commit.is_empty() {
                return None;
            }
            let parents = f
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_string)
                .collect();
            Some((
                MainCommit {
                    commit,
                    time: f.next()?.trim().parse().unwrap_or(0),
                    change: first_change(f.next().unwrap_or("")),
                    note: f.next().unwrap_or("").trim().to_string(),
                },
                parents,
            ))
        })
        .collect()
}

/// `git grep` 的退出码：0 有命中，1 无命中，其余（包括被信号杀死的 -1）都是失败。
fn grep_output(out: Out) -> Result<Vec<u8>> {
    if !matches!(out.code, 0 | 1) {
        return err("git", format!("git grep 失败：{}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// `%(trailers:key=Aigit-Change,valueonly,separator=%x2c)` 里的第一个改动号。
fn first_change(trailers: &str) -> Option<String> {
    let change = trailers.split(',').next().unwrap_or("").trim();
    (!change.is_empty()).then(|| change.to_string())
}

#[cfg(test)]
mod tests {
    use super::grep_output;
    use aigit_plugin_kit::git::Out;

    #[test]
    fn grep_output_rejects_signal_exit_code() {
        let matched = grep_output(Out {
            code: 0,
            stdout: b"foo\n".to_vec(),
            stderr: String::new(),
        });
        assert_eq!(matched.unwrap(), b"foo\n");

        let empty = grep_output(Out {
            code: 1,
            stdout: Vec::new(),
            stderr: String::new(),
        });
        assert!(empty.unwrap().is_empty());

        let err2 = grep_output(Out {
            code: 2,
            stdout: Vec::new(),
            stderr: "fatal: bad revision".into(),
        })
        .unwrap_err();
        assert_eq!(err2.code, "git");

        let killed = grep_output(Out {
            code: -1,
            stdout: Vec::new(),
            stderr: String::new(),
        })
        .unwrap_err();
        assert_eq!(killed.code, "git");
    }
}
