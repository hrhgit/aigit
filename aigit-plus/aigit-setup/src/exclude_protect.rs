//! 改 `info/exclude` 里自己的标记块前，盘点所有工作树：哪些已有文件只因要撤掉的行才被忽略，
//! 撤掉后就会突然变成未跟踪文件、被 `git add` 或 `aigit publish` 带走。这些文件逐个改成根锚定、
//! 已转义的精确行留着继续忽略（只列路径，不读内容）。盘点不了或有歧义时整块保持原样并说明原因。

use crate::{Error, Result};
use aigit_plugin_kit::git::{self, Git};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 一次最多保护这么多个文件，再多就保持原规则并报告（避免把标记块撑成清单）。
pub const MAX_PROTECT: usize = 200;

/// 盘点结果：要留下的精确行，或保持原规则的原因。
pub enum Protection {
    Lines(Vec<String>),
    Held(String),
}

/// 把相对路径写成根锚定、已转义的 `.gitignore` 行（`dir` 为真时末尾加 `/`）；含换行的路径写不出，返回 `None`。
pub fn anchored(rel: &str, dir: bool) -> Option<String> {
    let rel = rel.trim_start_matches('/').trim_end_matches('/');
    if rel.is_empty() || rel.contains(['\n', '\r']) {
        return None;
    }
    let mut out = String::from("/");
    for ch in rel.chars() {
        if matches!(ch, '*' | '?' | '[' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    let trailing = out.len() - out.trim_end_matches(' ').len();
    if trailing > 0 {
        out.truncate(out.len() - trailing);
        for _ in 0..trailing {
            out.push_str("\\ ");
        }
    }
    if dir {
        out.push('/');
    }
    Some(out)
}

/// 精确的根锚定文件行（[`anchored`] 写出的那种）还原成相对路径；带通配符或目录行给 `None`。
pub fn exact_file(line: &str) -> Option<String> {
    let body = line.strip_prefix('/')?;
    if body.ends_with('/') || body.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push(chars.next()?),
            '*' | '?' | '[' => return None,
            _ => out.push(ch),
        }
    }
    Some(out)
}

/// 盘点撤掉 `dropped`（标记块里的行，`line_nos` 为它们在文件里的 1 起行号）后会被暴露的文件。
/// `keep` 是新块里照样留着的行，被它们盖住的文件不用再保护。
pub fn protect(
    git: &Git,
    exclude_path: &Path,
    dropped: &[(usize, String)],
    keep: &[String],
) -> Result<Protection> {
    let worktrees: Vec<PathBuf> = match git.worktrees() {
        Ok(list) => list
            .into_iter()
            .map(|w| w.path)
            .filter(|p| p.is_dir())
            .collect(),
        Err(e) => return Ok(Protection::Held(format!("列不出工作树：{}", e.message))),
    };
    let mut exposed: BTreeSet<String> = BTreeSet::new();
    let (exact, broad): (Vec<_>, Vec<_>) = dropped
        .iter()
        .partition(|(_, line)| exact_file(line).is_some());
    for (_, line) in &exact {
        let rel = exact_file(line).unwrap_or_default();
        if worktrees
            .iter()
            .any(|wt| fs::symlink_metadata(wt.join(&rel)).is_ok())
        {
            exposed.insert(rel);
        }
    }
    if !broad.is_empty() {
        let nos: Vec<usize> = broad.iter().map(|(n, _)| *n).collect();
        for wt in &worktrees {
            match exposed_in(wt, exclude_path, &nos) {
                Ok(files) => exposed.extend(files),
                Err(e) => {
                    return Ok(Protection::Held(format!(
                        "盘点 {} 失败：{}",
                        wt.display(),
                        e.message
                    )));
                }
            }
        }
    }
    let kept_roots: Vec<String> = keep
        .iter()
        .map(|l| l.trim_start_matches('/').trim_end_matches('/').to_string())
        .collect();
    exposed.retain(|rel| !kept_roots.iter().any(|r| within(rel, r)));
    if exposed.len() > MAX_PROTECT {
        return Ok(Protection::Held(format!(
            "撤掉旧规则会让 {} 个已有文件变成未跟踪文件，超过 {MAX_PROTECT} 个，先保持原规则",
            exposed.len()
        )));
    }
    let mut lines = Vec::with_capacity(exposed.len());
    for rel in &exposed {
        match anchored(rel, false) {
            Some(l) => lines.push(l),
            None => {
                return Ok(Protection::Held(format!(
                    "路径 {rel:?} 含换行，写不成精确的忽略规则，先保持原规则"
                )));
            }
        }
    }
    Ok(Protection::Lines(lines))
}

/// 新加一条宿主行（`root` 是 `aigit.generated` 写法）之前，找出各工作树里这条行会盖住、
/// 现在 git 看得见、又不是本程序从零创建的已有文件（用户预先放的配置、手抄的插件文件等）。
/// 这些文件原来可见，不该被强行忽略；有一个就不加这条行。返回 `工作树:路径` 列表，盘点不了给出原因。
pub fn visible_foreign(git: &Git, root: &str) -> std::result::Result<Vec<String>, String> {
    let rel = root.trim_start_matches('/').trim_end_matches('/');
    let worktrees: Vec<PathBuf> = git
        .worktrees()
        .map_err(|e| format!("列不出工作树：{}", e.message))?
        .into_iter()
        .map(|w| w.path)
        .filter(|p| p.is_dir())
        .collect();
    let labels = crate::hosts::dir_labels(&worktrees);
    let mut out = Vec::new();
    for (wt, label) in worktrees.iter().zip(&labels) {
        if fs::symlink_metadata(wt.join(rel)).is_err() {
            continue;
        }
        let files = run_records(
            wt,
            &["ls-files", "-o", "--exclude-standard", "-z", "--", rel],
            None,
        )
        .map_err(|e| format!("盘点 {} 失败：{}", wt.display(), e.message))?;
        out.extend(
            files
                .into_iter()
                .filter(|f| !crate::owned::is_owned(wt, f))
                .map(|f| format!("{label}:{f}")),
        );
    }
    Ok(out)
}

fn within(rel: &str, root: &str) -> bool {
    rel == root || (rel.starts_with(root) && rel.as_bytes().get(root.len()) == Some(&b'/'))
}

/// 一个工作树里现在只因 `line_nos` 这几行才被忽略的未跟踪文件。
fn exposed_in(wt: &Path, exclude_path: &Path, line_nos: &[usize]) -> Result<Vec<String>> {
    let entries = run_records(
        wt,
        &[
            "ls-files",
            "-o",
            "-i",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
        None,
    )?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let input = entries.join("\0") + "\0";
    let mut cmd = git::command(wt);
    cmd.args(["check-ignore", "-v", "-z", "--stdin"]);
    let out = git::output(&mut cmd, Some(input.as_bytes()))?;
    if out.code > 1 {
        return Err(Error::new(
            "git",
            format!("git check-ignore 失败：{}", out.stderr.trim()),
        ));
    }
    let exclude_name = exclude_path.canonicalize().ok();
    let fields = out.records();
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for rec in fields.chunks(4) {
        let [source, line, _pattern, path] = rec else {
            continue;
        };
        let ours = line.parse::<usize>().is_ok_and(|n| line_nos.contains(&n))
            && same_file(wt, source, exclude_name.as_deref());
        if !ours {
            continue;
        }
        if path.ends_with('/') {
            dirs.push(path.clone());
        } else {
            files.push(path.clone());
        }
    }
    if !dirs.is_empty() {
        let mut args = vec!["ls-files", "-o", "-i", "--exclude-standard", "-z", "--"];
        args.extend(dirs.iter().map(String::as_str));
        files.extend(run_records(wt, &args, None)?);
    }
    Ok(files)
}

fn same_file(wt: &Path, source: &str, exclude: Option<&Path>) -> bool {
    let p = Path::new(source);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        wt.join(p)
    };
    match (abs.canonicalize().ok(), exclude) {
        (Some(a), Some(b)) => a == b,
        _ => source.replace('\\', "/").ends_with("info/exclude"),
    }
}

fn run_records(wt: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<String>> {
    let mut cmd = git::command(wt);
    cmd.args(args);
    let out = git::output(&mut cmd, input)?;
    if out.code != 0 {
        return Err(Error::new(
            "git",
            format!(
                "git {} 失败：{}",
                args.first().unwrap_or(&""),
                out.stderr.trim()
            ),
        ));
    }
    Ok(out.records())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchored_escapes_and_round_trips() {
        assert_eq!(
            anchored(".claude/settings.json", false).unwrap(),
            "/.claude/settings.json"
        );
        assert_eq!(
            anchored(".agents/plugins/aigit-agent/", true).unwrap(),
            "/.agents/plugins/aigit-agent/"
        );
        assert_eq!(
            anchored("a*b?[c]\\d", false).unwrap(),
            "/a\\*b\\?\\[c]\\\\d"
        );
        assert_eq!(anchored("x ", false).unwrap(), "/x\\ ");
        assert!(anchored("bad\nname", false).is_none());
        for rel in [
            "a*b?[c]\\d",
            "x ",
            ".claude/settings.local.json",
            "#x",
            "!y",
        ] {
            let line = anchored(rel, false).unwrap();
            assert_eq!(exact_file(&line).as_deref(), Some(rel), "{line}");
        }
        assert_eq!(exact_file("/.agents/"), None);
        assert_eq!(exact_file(".claude/"), None);
        assert_eq!(exact_file("/a*"), None);
    }
}
