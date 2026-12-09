//! `aigit-readfs` 的统一配置与路径解析（M7、M12、M16）。
//!
//! 规则：
//! - 插件自己的配置统一放在 `aigit-readfs.*` 命名空间，不再占用内核 `aigit.*`：
//!   `aigit-readfs.store`、`aigit-readfs.layer`、`aigit-readfs.layerId`、
//!   `aigit-readfs.pruneExpire`、`aigit-readfs.autoPrune`；
//! - `aigit.followCommand` 是内核约定的接口键，保持不变；
//! - 过渡兼容：读取时若新键未设，回退读取旧键 `aigit.cowStore` / `aigit.cowLayer` /
//!   `aigit.cowPruneExpire` / `aigit.cowAutoPrune`；该过渡逻辑集中在本文件一处，
//!   待所有旧版工作树迁移完毕并发布下一个次版本后整体删除。

use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::git;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// 新版插件配置键。
pub const KEY_STORE: &str = "aigit-readfs.store";
pub const KEY_LAYER: &str = "aigit-readfs.layer";
pub const KEY_LAYER_ID: &str = "aigit-readfs.layerId";
pub const KEY_PRUNE_EXPIRE: &str = "aigit-readfs.pruneExpire";
pub const KEY_AUTO_PRUNE: &str = "aigit-readfs.autoPrune";

// 过渡兼容：旧版 `aigit.cow*` 配置键集中在本文件一处；
// 删除条件：所有旧版工作树迁移到 `aigit-readfs.*`（重新 `cow connect` 或更新配置）并发布下一版本后整体删除。
const LEGACY_STORE: &str = "aigit.cowStore";
const LEGACY_LAYER: &str = "aigit.cowLayer";
const PRUNE_CONFIG_REGEX: &str =
    r"^(aigit-readfs\.(autoprune|pruneexpire)|aigit\.cow(autoprune|pruneexpire))$";

/// 工作树 `config.worktree` 里与写时复制有关的几项配置。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WorktreeCowConfig {
    pub layer: Option<String>,
    pub layer_id: Option<String>,
    pub store: Option<String>,
    pub follow_cmd: Option<String>,
}

/// 展开路径开头的 `~` 或 `~/`；未设 `HOME`（Windows 为 `USERPROFILE`）时显式报错，不建字面 `~` 目录。
pub fn expand_tilde(raw: &str) -> Result<PathBuf> {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                Error::new(
                    "config",
                    format!("配置路径 {raw:?} 包含 ~，但环境变量 HOME 未设置"),
                )
            })?;
        let base = PathBuf::from(home);
        if raw.len() <= 2 {
            return Ok(base);
        }
        return Ok(base.join(&raw[2..]));
    }
    Ok(PathBuf::from(raw))
}

/// 仓库是否为 bare 仓库。
pub fn is_bare_repo(g: &git::Git) -> Result<bool> {
    Ok(g.ok(&["rev-parse", "--is-bare-repository"])? == "true")
}

/// 找默认的下层库：优先显式 `--store`，其次读当前工作树/仓库配置 `aigit-readfs.store`
/// （兼容旧键 `aigit.cowStore`），默认 `<data_dir>/cow/lowers`。
///
/// 在链接工作树里调用时会读取该工作树的 `config.worktree`（不因 `GIT_DIR=common_dir` 漏读），
/// 支持 `~` 展开；bare 仓库的相对路径落在仓库 `common_dir` 内而不落到仓外。
pub fn resolve_store(repo: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(store) = explicit {
        return match store.to_str() {
            Some(s) => expand_tilde(s),
            None => Ok(store.to_path_buf()),
        };
    }
    let g = git::Git::discover(repo, false)?;
    let pairs = git::config_regexp_in(repo, r"^(aigit-readfs\.store|aigit\.cowstore)$")?;
    let configured = pick_with_legacy(&pairs, "aigit-readfs.store", "aigit.cowstore");
    if let Some(raw) = configured {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = expand_tilde(trimmed)?;
            if p.is_absolute() {
                return Ok(p);
            }
            let base = if is_bare_repo(&g)? {
                g.common_dir.as_path()
            } else {
                g.common_dir.parent().unwrap_or(&g.common_dir)
            };
            return Ok(base.join(p));
        }
    }
    Ok(g.data_dir.join("cow").join("lowers"))
}

/// 从 `git config --get-regexp` 的有序结果里按“新键优先、旧键兜底”选值（同键取最后一条）。
pub(crate) fn pick_with_legacy(
    pairs: &[(String, String)],
    new_key_lower: &str,
    legacy_key_lower: &str,
) -> Option<String> {
    let mut new_val = None;
    let mut old_val = None;
    for (k, v) in pairs {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            continue;
        }
        let kl = k.to_ascii_lowercase();
        if kl == new_key_lower {
            new_val = Some(trimmed.to_string());
        } else if kl == legacy_key_lower {
            old_val = Some(trimmed.to_string());
        }
    }
    new_val.or(old_val)
}

/// 读 `aigit-readfs.autoPrune` 和 `aigit-readfs.pruneExpire` 的原始字符串（兼容旧 `aigit.cow*`）。
pub(crate) fn read_prune_raw_config(g: &git::Git) -> Result<(Option<String>, Option<String>)> {
    let pairs = g.config_regexp(PRUNE_CONFIG_REGEX)?;
    Ok((
        pick_with_legacy(&pairs, "aigit-readfs.autoprune", "aigit.cowautoprune"),
        pick_with_legacy(&pairs, "aigit-readfs.pruneexpire", "aigit.cowpruneexpire"),
    ))
}

/// 在指定工作目录/仓库里读清理配置（尊重 `config.worktree` 覆盖，兼容旧 `aigit.cow*`）。
pub(crate) fn read_prune_raw_config_in(dir: &Path) -> Result<(Option<String>, Option<String>)> {
    let pairs = git::config_regexp_in(dir, PRUNE_CONFIG_REGEX)?;
    Ok((
        pick_with_legacy(&pairs, "aigit-readfs.autoprune", "aigit.cowautoprune"),
        pick_with_legacy(&pairs, "aigit-readfs.pruneexpire", "aigit.cowpruneexpire"),
    ))
}

/// 在已挂载的工作目录里读 `aigit-readfs.layer`（兼容 `aigit.cowLayer`）和 `aigit-readfs.layerId`；
/// 目录不是工作树或 FUSE 断连导致 `git` 启动/退出失败时返回 `Ok(None)` 交给仓库扫描兜底（M16）。
pub fn read_mounted_workdir_layer(dir: &Path) -> Option<(PathBuf, Option<String>)> {
    if !dir.is_dir() {
        return None;
    }
    let pairs =
        git::config_regexp_in(dir, r"^(aigit-readfs\.(layer|layerid)|aigit\.cowlayer)$").ok()?;
    let layer = pick_with_legacy(&pairs, "aigit-readfs.layer", "aigit.cowlayer")?;
    let layer_id = pick_with_legacy(&pairs, "aigit-readfs.layerid", "");
    Some((PathBuf::from(layer), layer_id))
}

/// 读取 `<gitdir>/config.worktree` 的写时复制配置：优先零子进程解析，
/// 遇到 `[include]`/`[includeIf]` 或续行时回退 `git config --file`。
pub fn read_worktree_cow_config(gitdir: &Path) -> Result<WorktreeCowConfig> {
    let cfg = gitdir.join("config.worktree");
    let text = match std::fs::read_to_string(&cfg) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(WorktreeCowConfig::default()),
        Err(e) => return Err(io_error(&cfg, e)),
    };
    if let Some(parsed) = parse_worktree_config_text(&text) {
        return Ok(parsed);
    }
    let layer =
        read_config_file_key(&cfg, KEY_LAYER)?.or(read_config_file_key(&cfg, LEGACY_LAYER)?);
    let layer_id = read_config_file_key(&cfg, KEY_LAYER_ID)?;
    let store =
        read_config_file_key(&cfg, KEY_STORE)?.or(read_config_file_key(&cfg, LEGACY_STORE)?);
    let follow_cmd = read_config_file_key(&cfg, "aigit.followCommand")?;
    Ok(WorktreeCowConfig {
        layer,
        layer_id,
        store,
        follow_cmd,
    })
}

/// 零子进程解析简单 `config.worktree` 里的 `[aigit-readfs]` 与旧 `[aigit]` 段；
/// 遇到 `[include]`/`[includeIf]`、行尾续行或复杂引号时返回 `None` 交给 `git config --file`。
pub fn parse_worktree_config_text(text: &str) -> Option<WorktreeCowConfig> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Other,
        Readfs,
        Aigit,
    }
    let mut section = Section::Other;
    let mut new_layer: Option<String> = None;
    let mut old_layer: Option<String> = None;
    let mut layer_id: Option<String> = None;
    let mut new_store: Option<String> = None;
    let mut old_store: Option<String> = None;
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
            let header = rest[..end].trim().to_ascii_lowercase();
            if header == "include"
                || header.starts_with("include ")
                || header.starts_with("includeif")
            {
                return None;
            }
            section = match header.as_str() {
                "aigit-readfs" => Section::Readfs,
                "aigit" => Section::Aigit,
                _ => Section::Other,
            };
            continue;
        }
        if section == Section::Other {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = unquote_git_value(v)?;
        if val.is_empty() {
            continue;
        }
        match (section, key.as_str()) {
            (Section::Readfs, "layer") => new_layer = Some(val),
            (Section::Readfs, "layerid") => layer_id = Some(val),
            (Section::Readfs, "store") => new_store = Some(val),
            (Section::Aigit, "cowlayer") => old_layer = Some(val),
            (Section::Aigit, "cowstore") => old_store = Some(val),
            (Section::Aigit, "followcommand") => follow_cmd = Some(val),
            _ => {}
        }
    }
    Some(WorktreeCowConfig {
        layer: new_layer.or(old_layer),
        layer_id,
        store: new_store.or(old_store),
        follow_cmd,
    })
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

/// 解析 `.git` 文件或 `<wt_gitdir>/gitdir` 里的路径（兼容 `worktree.useRelativePaths = true`，M16）。
/// `base_dir` 是指针文件所在的目录（对于 `<workdir>/.git` 是 `workdir`，对于 `<wt_gitdir>/gitdir` 是 `wt_gitdir`）。
pub fn resolve_gitdir_pointer(base_dir: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_start_matches("gitdir:").trim();
    let p = Path::new(trimmed);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    };
    normalize_path_best_effort(&joined)
}

/// 尽力规范化路径：对不存在或断连 FUSE（`ENOTCONN`）的末段不报错，先规范化最长现存祖先目录再拼回尾段。
pub fn normalize_path_best_effort(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let lex = lexical_clean(&abs);
    if let Ok(canon) = std::fs::canonicalize(&lex) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = lex.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    lex
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_and_legacy_worktree_config_with_new_precedence() {
        let mixed = "\
[aigit]
\tcowLayer = /old/layer
\tcowStore = /old/store
\tfollowCommand = '/bin/r' cow follow --layer '/old/cmd'
[aigit-readfs]
\tlayer = \"/new/with space/layer\"
\tlayerId = 0123456789abcdef0123456789abcdef
\tstore = /new/store # comment
";
        let cfg = parse_worktree_config_text(mixed).unwrap();
        assert_eq!(cfg.layer.as_deref(), Some("/new/with space/layer"));
        assert_eq!(
            cfg.layer_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(cfg.store.as_deref(), Some("/new/store"));
        assert!(cfg.follow_cmd.as_deref().unwrap().contains("/old/cmd"));

        let legacy_only = "[aigit]\n\tcowLayer = /legacy/layer\n\tcowStore = /legacy/store\n";
        let legacy = parse_worktree_config_text(legacy_only).unwrap();
        assert_eq!(legacy.layer.as_deref(), Some("/legacy/layer"));
        assert_eq!(legacy.store.as_deref(), Some("/legacy/store"));
    }

    #[test]
    fn resolves_relative_gitdir_pointer() {
        let base = Path::new("/tmp/repo/.git/worktrees/w2");
        let got = resolve_gitdir_pointer(base, "../../../../w2/.git\n");
        assert_eq!(got, PathBuf::from("/tmp/w2/.git"));
        let from_dotgit =
            resolve_gitdir_pointer(Path::new("/tmp/w2"), "gitdir: ../repo/.git/worktrees/w2\n");
        assert_eq!(from_dotgit, PathBuf::from("/tmp/repo/.git/worktrees/w2"));
    }

    #[test]
    fn expands_tilde_paths() {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(h) = home {
            assert_eq!(expand_tilde("~").unwrap(), h);
            assert_eq!(expand_tilde("~/cow/store").unwrap(), h.join("cow/store"));
        }
        assert_eq!(
            expand_tilde("/abs/path").unwrap(),
            PathBuf::from("/abs/path")
        );
        assert_eq!(expand_tilde("rel/path").unwrap(), PathBuf::from("rel/path"));
    }
}
