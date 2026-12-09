//! 收集下层引用根集（主干 + 主/链接工作树 + 显式 `--layer`）。
//!
//! 原则（S4、M5）：
//! - 根集采不全时一律返回 `Err` 中止清理，绝不静默跳过工作树或吞错；
//! - 直接解析 `config.worktree` 和松散引用 `refs/aigit/main`，避免 O(W) 次 `git` 子进程，
//!   仅在遇到 `[include]`/`[includeIf]`、续行或打包引用时回退 `git`。

use super::is_commit_hex;
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::git;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 收集当前下层库 `store` 里不能删除的主干提交和工作树/层引用集合。
pub(super) fn collect_refs(
    store: &Path,
    repo: Option<&git::Git>,
    extra_layers: &[PathBuf],
) -> Result<(Option<String>, HashSet<String>)> {
    let mut main_commit = None;
    let mut refs = HashSet::new();
    let mut record_layer = |layer: &Path| -> Result<()> {
        if let Some(lower) = crate::read_lower(layer)? {
            let lower = std::fs::canonicalize(&lower).unwrap_or(lower);
            if lower.parent() == Some(store)
                && let Some(name) = lower.file_name().and_then(|n| n.to_str())
                && is_commit_hex(name)
            {
                refs.insert(name.to_string());
            }
        }
        Ok(())
    };
    for layer in extra_layers {
        if !layer.is_dir() {
            return Err(Error::new(
                "usage",
                format!("--layer 指定的层目录不存在：{}", layer.display()),
            ));
        }
        record_layer(layer)?;
    }
    if let Some(g) = repo {
        main_commit = read_main_commit(g)?;
        for layer in discover_worktree_layers(&g.common_dir)? {
            record_layer(&layer)?;
        }
    }
    Ok((main_commit, refs))
}

/// 读 `refs/aigit/main`：优先直接读松散引用文件（0 子进程），缺失或为符号引用时回退 `git`。
fn read_main_commit(g: &git::Git) -> Result<Option<String>> {
    let loose = g.common_dir.join("refs").join("aigit").join("main");
    match std::fs::read_to_string(&loose) {
        Ok(text) => {
            let trimmed = text.trim();
            if is_commit_hex(trimmed) {
                return Ok(Some(trimmed.to_string()));
            }
            g.main_commit()
        }
        Err(e) if e.kind() == ErrorKind::NotFound => g.main_commit(),
        Err(e) => Err(io_error(&loose, e)),
    }
}

/// 扫描主工作树和 `<common_dir>/worktrees/*/`，找出每个写时复制工作树对应的层目录（无论是否挂着）。
pub(super) fn discover_worktree_layers(common_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut layers = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            layers.push(p);
        }
    };

    // 主工作树本身的 `config.worktree` 和默认层目录也要检查。
    collect_dir_layers(common_dir, &mut push)?;

    let wt_root = common_dir.join("worktrees");
    let entries = match std::fs::read_dir(&wt_root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(layers),
        Err(e) => return Err(io_error(&wt_root, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| io_error(&wt_root, e))?;
        let wt_gitdir = entry.path();
        let meta = match std::fs::symlink_metadata(&wt_gitdir) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(io_error(&wt_gitdir, e)),
        };
        if !meta.is_dir() {
            continue;
        }
        collect_dir_layers(&wt_gitdir, &mut push)?;
    }
    Ok(layers)
}

fn collect_dir_layers(gitdir: &Path, push: &mut impl FnMut(PathBuf)) -> Result<()> {
    let default_layer = gitdir.join("aigit-cow");
    match std::fs::symlink_metadata(&default_layer) {
        Ok(m) if m.is_dir() => push(default_layer),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&default_layer, e)),
    }

    let cfg = gitdir.join("config.worktree");
    let text = match std::fs::read_to_string(&cfg) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error(&cfg, e)),
    };
    let (cow_layer, follow_cmd) = match parse_aigit_worktree_config(&text) {
        Some(parsed) => parsed,
        None => (
            read_config_file_key(&cfg, "aigit.cowLayer")?,
            read_config_file_key(&cfg, "aigit.followCommand")?,
        ),
    };
    if let Some(layer) = cow_layer {
        push(PathBuf::from(layer));
    } else if let Some(cmd) = follow_cmd
        && let Some(layer) = parse_layer_from_follow_cmd(&cmd)
    {
        push(PathBuf::from(layer));
    }
    Ok(())
}

/// 零子进程解析简单 `config.worktree` 里的 `[aigit]` 段 `cowLayer` 和 `followCommand`；
/// 遇到 `[include]`/`[includeIf]`、行尾续行或复杂引号时返回 `None` 交给 `git config --file`。
pub(super) fn parse_aigit_worktree_config(text: &str) -> Option<(Option<String>, Option<String>)> {
    let mut in_aigit = false;
    let mut cow_layer: Option<String> = None;
    let mut follow_cmd: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let end = rest.find(']')?;
            let header = rest[..end].trim();
            let lower = header.to_ascii_lowercase();
            if lower == "include" || lower.starts_with("include ") || lower.starts_with("includeif")
            {
                return None;
            }
            in_aigit = lower == "aigit";
            continue;
        }
        if !in_aigit {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        if key != "cowlayer" && key != "followcommand" {
            continue;
        }
        let val = unquote_git_value(v)?;
        if val.is_empty() {
            continue;
        }
        if key == "cowlayer" {
            cow_layer = Some(val);
        } else {
            follow_cmd = Some(val);
        }
    }
    Some((cow_layer, follow_cmd))
}

fn unquote_git_value(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut chars = raw.trim_start().chars();
    let mut pending_space = String::new();
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' => in_quotes = false,
                '\\' => match chars.next()? {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\x08'),
                    _ => return None,
                },
                other => out.push(other),
            }
        } else {
            match c {
                '#' | ';' => break,
                '"' => {
                    out.push_str(&pending_space);
                    pending_space.clear();
                    in_quotes = true;
                }
                '\\' => {
                    out.push_str(&pending_space);
                    pending_space.clear();
                    match chars.next()? {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'b' => out.push('\x08'),
                        _ => return None,
                    }
                }
                ch if ch.is_ascii_whitespace() => pending_space.push(ch),
                other => {
                    out.push_str(&pending_space);
                    pending_space.clear();
                    out.push(other);
                }
            }
        }
    }
    if in_quotes {
        return None;
    }
    Some(out)
}

fn read_config_file_key(cfg: &Path, key: &str) -> Result<Option<String>> {
    let dir = cfg.parent().unwrap_or_else(|| Path::new("."));
    let out = git::output(
        git::command(dir)
            .args(["config", "--file"])
            .arg(cfg)
            .args(["--get", key]),
        None,
    )?;
    match out.code {
        0 => Ok(Some(out.text()).filter(|s| !s.is_empty())),
        1 => Ok(None),
        _ => Err(Error::new(
            "config",
            format!(
                "读 {} 里的 {key} 失败：{}",
                cfg.display(),
                out.stderr.trim()
            ),
        )),
    }
}

/// 兼容旧版 `cow init` 只写 `aigit.followCommand` 未写 `aigit.cowLayer` 的工作树：
/// 解析 `--layer <路径>` 或 `--layer=<路径>`（支持单引号、双引号和无引号）。
pub(super) fn parse_layer_from_follow_cmd(cmd: &str) -> Option<String> {
    let rest = if let Some(idx) = cmd.find("--layer=") {
        &cmd[idx + "--layer=".len()..]
    } else {
        let idx = cmd.find("--layer ")?;
        cmd[idx + "--layer ".len()..].trim_start()
    };
    if let Some(after_quote) = rest.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = after_quote.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if rest_starts_with_escaped_quote(&mut chars) {
                    out.push('\'');
                } else {
                    return (!out.is_empty()).then_some(out);
                }
            } else {
                out.push(c);
            }
        }
        None
    } else if let Some(after_quote) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_quote.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return (!out.is_empty()).then_some(out),
                '\\' => out.push(chars.next()?),
                other => out.push(other),
            }
        }
        None
    } else {
        let token = rest.split_whitespace().next()?;
        (!token.is_empty()).then(|| token.to_string())
    }
}

fn rest_starts_with_escaped_quote(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut clone = chars.clone();
    if clone.next() == Some('\\') && clone.next() == Some('\'') && clone.next() == Some('\'') {
        chars.next();
        chars.next();
        chars.next();
        true
    } else {
        false
    }
}
