//! git 叫的那个入口：`aigit-mergedriver driver %O %A %B %L %P [%S %X %Y]`。
//!
//! git 对两边都改了的文件叫驱动，不管合不合得上。所以先照 git 平常那样按行合：合得上
//! 就是它，什么都不记。有冲突时，配置了外部工具先交给它；它没合好、找不到或没配，用内置
//! 规则：基础那一段为空、两边各插了几行的冲突块两边都留，别的冲突块照原样留着。还有
//! 冲突块就返回 1，交回作者。结果都写进 `%A`。

use crate::git::{self, Repo};
use crate::hunks::{self, ConflictStyle, EofNewlines, Style};
use crate::record::{self, Record};
use crate::tool::{self, Args};
use crate::{NAME, Result};
use std::fs;
use std::path::Path;

/// 配置：外部工具的命令；冲突块风格。
#[derive(Debug, Default)]
struct Config {
    tool: Option<String>,
    conflict_style: ConflictStyle,
}

fn config(repo: Option<&Repo>) -> Config {
    let Some(repo) = repo else {
        return Config::default();
    };
    let pattern = format!("^({}|merge\\.conflictstyle)$", tool::config_key_pattern());
    let pairs = repo.config_regexp(&pattern).unwrap_or_default();
    let mut c = Config {
        tool: tool::resolve_from_pairs(&pairs).map(|t| t.command),
        conflict_style: ConflictStyle::Merge,
    };
    for (k, v) in &pairs {
        if k == "merge.conflictstyle" {
            c.conflict_style = match v.trim().to_ascii_lowercase().as_str() {
                "zdiff3" => ConflictStyle::Zdiff3,
                "diff3" => ConflictStyle::Diff3,
                _ => ConflictStyle::Merge,
            };
        }
    }
    c
}

/// 读参数，合并，返回给 git 的退出码。
pub fn main(raw: &[String]) -> i32 {
    let Some(args) = parse_args(raw) else {
        aigit_plugin_kit::warn!(
            "{NAME} driver：参数应当是 %O %A %B %L %P [%S %X %Y]，收到 {raw:?}"
        );
        return 2;
    };
    match merge(&args) {
        Ok(clean) => i32::from(!clean),
        Err(e) => {
            aigit_plugin_kit::warn!(code = e.code, "{NAME} driver：{}：{}", args.path, e.message);
            1
        }
    }
}

fn parse_args(raw: &[String]) -> Option<Args> {
    if raw.len() < 5 {
        return None;
    }
    let label = |i: usize, placeholder: &str, default: &str| {
        raw.get(i)
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != placeholder)
            .unwrap_or(default)
            .to_string()
    };
    Some(Args {
        base: raw[0].clone(),
        ours: raw[1].clone(),
        theirs: raw[2].clone(),
        marker: raw[3].parse().ok().filter(|n| *n > 0).unwrap_or(7),
        path: raw[4].clone(),
        labels: [
            label(5, "%S", "base"),
            label(6, "%X", "ours"),
            label(7, "%Y", "theirs"),
        ],
    })
}

/// 合并完成后写遥测记录：失败只往 stderr 发警告，不影响合并结果和退出码。
fn warn_log(repo: Option<&Repo>, rec: &Record) {
    if let Some(repo) = repo
        && let Err(e) = record::append(repo, rec)
    {
        aigit_plugin_kit::warn!(
            code = e.code,
            "{NAME} driver：警告：写记录失败（{}）：{}",
            rec.path,
            e.message
        );
    }
}

/// 合一个文件。合好了是 `true`。
fn merge(a: &Args) -> Result<bool> {
    let cwd = std::env::current_dir()?;
    let (base, ours, theirs) = (Path::new(&a.base), Path::new(&a.ours), Path::new(&a.theirs));
    let (base_text, ours_text, theirs_text) = (fs::read(base)?, fs::read(ours)?, fs::read(theirs)?);
    // 记下的一行。只在要记时才按内容算键：合得上的文件什么都不记。
    let new_record = || Record {
        path: a.path.clone(),
        key: record::key(&a.path, &base_text, &ours_text, &theirs_text),
        ..Record::default()
    };
    if [&base_text, &ours_text, &theirs_text]
        .iter()
        .any(|t| t.contains(&0))
    {
        // 二进制文件和 git 一样不合：留着我方，算冲突。
        if let Ok(repo) = Repo::discover(&cwd, true) {
            let rec = Record {
                binary: true,
                ..new_record()
            };
            warn_log(Some(&repo), &rec);
        }
        return Ok(false);
    }
    // 动态挑一个不在三份输入缓冲里出现的标记长度，避免 39 字符分隔线等撞上标记。
    let wide = hunks::safe_marker_size(a.marker, &[&base_text, &ours_text, &theirs_text]);
    let (code, merged) = git::merge_file(
        &cwd,
        ours,
        base,
        theirs,
        wide,
        ConflictStyle::Diff3,
        ["ours", "base", "theirs"],
    )?;
    if code == 0 {
        fs::write(ours, &merged)?;
        return Ok(true);
    }
    let repo = Repo::discover(&cwd, true).ok();
    let cfg = config(repo.as_ref());
    let merge_labels = [
        a.labels[1].as_str(),
        a.labels[0].as_str(),
        a.labels[2].as_str(),
    ];
    let Some(parts) = hunks::parse(&merged, wide) else {
        // 标记对不上时不解，照 git 平常的样子留下冲突标记并保留 %X/%S/%Y 标签。
        let (_, plain) = git::merge_file(
            &cwd,
            ours,
            base,
            theirs,
            a.marker,
            cfg.conflict_style,
            merge_labels,
        )?;
        fs::write(ours, plain)?;
        return Ok(false);
    };
    if !parts.iter().any(|p| matches!(p, hunks::Part::Hunk { .. })) {
        fs::write(ours, &merged)?;
        return Ok(true);
    }
    let mut rec = new_record();
    if let Some(template) = &cfg.tool {
        let (result, said) = tool::run(template, a, &cwd);
        rec.tool = Some((tool::name(template), result, said));
        if result == "merged" {
            rec.by = Some("tool");
            warn_log(repo.as_ref(), &rec);
            return Ok(true);
        }
        // 工具可能在 `%A` 里留了半截结果：放回原样，再用内置规则。
        fs::write(ours, &ours_text)?;
    }
    let (output, solved) = solve_builtin(
        &cwd,
        a,
        &parts,
        &base_text,
        &ours_text,
        &theirs_text,
        cfg.conflict_style,
        merge_labels,
    )?;
    fs::write(ours, &output)?;
    rec.solved = solved.solved;
    rec.left = solved.left;
    if solved.left == 0 {
        rec.by = Some("inserts");
    }
    warn_log(repo.as_ref(), &rec);
    Ok(solved.left == 0)
}

#[allow(clippy::too_many_arguments)]
fn solve_builtin(
    cwd: &Path,
    a: &Args,
    parts: &[hunks::Part],
    base_text: &[u8],
    ours_text: &[u8],
    theirs_text: &[u8],
    conflict_style: ConflictStyle,
    merge_labels: [&str; 3],
) -> Result<(Vec<u8>, hunks::Solved)> {
    let style = Style {
        marker: a.marker,
        conflict_style,
        labels: merge_labels.map(str::to_string),
    };
    // 基础文件为空（如 add/add 冲突）或整个结果没有上下文正文时，不走内置插入规则，
    // 避免把两份独立新建的文件静默拼在一起。
    let has_context = parts.iter().any(|p| matches!(p, hunks::Part::Text(_)));
    let eof = EofNewlines::from_inputs(ours_text, theirs_text);
    let solved = if !base_text.is_empty() && has_context {
        hunks::solve_with_eof(parts, &style, eof)
    } else {
        hunks::keep_conflicts_with_eof(parts, &style, eof)
    };
    let output = if solved.solved == 0 && conflict_style == ConflictStyle::Zdiff3 {
        // 没有内置规则解掉的块时，直接委托原生 git merge-file --zdiff3，确保末尾换行等语义完全一致。
        let (_, native) = git::merge_file(
            cwd,
            Path::new(&a.ours),
            Path::new(&a.base),
            Path::new(&a.theirs),
            a.marker,
            ConflictStyle::Zdiff3,
            merge_labels,
        )?;
        native
    } else {
        solved.content.clone()
    };
    Ok((output, solved))
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_args_treats_raw_placeholders_as_default_labels() {
        let old_git = parse_args(&strings(&["o", "a", "b", "7", "f.txt", "%S", "%X", "%Y"]))
            .expect("valid args");
        assert_eq!(old_git.labels, ["base", "ours", "theirs"]);

        let missing = parse_args(&strings(&["o", "a", "b", "7", "f.txt"])).expect("valid args");
        assert_eq!(missing.labels, ["base", "ours", "theirs"]);

        let new_git = parse_args(&strings(&[
            "o", "a", "b", "7", "f.txt", "BASE", "HEAD", "main",
        ]))
        .expect("valid args");
        assert_eq!(new_git.labels, ["BASE", "HEAD", "main"]);
    }
}
