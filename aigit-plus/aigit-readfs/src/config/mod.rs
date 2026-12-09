//! `aigit-readfs` 的统一配置读取、仓库上下文与工作树→层发现（C4 / C6 / C7 / C11）。
//!
//! 规则：
//! - 读工作树配置只用一次 `git --git-dir=<wt_gitdir> config --includes --null --get-regexp ...`：
//!   天然认 `config.worktree`、`[include]`/`[includeIf]`，工作树没挂着也能读，按 git 出现顺序后值覆盖前值；
//! - 旧 `aigit.cow*` 键名与旧 `followCommand --layer` 兼容集中在 `compat.rs`；
//! - 枚举工作树（含主工作树）、工作树→层发现与仓库查找集中在 `config/worktrees.rs`。

mod worktrees;

pub use worktrees::{
    WorktreeInfo, WorktreeLayer, find_repo, find_worktree_layer_by_path, layer_from_config,
    layer_of, list_worktrees, read_layer_tree_gitdir, resolve_gitdir_pointer,
};

use crate::compat;
use crate::slots::io_error;
use crate::{Error, Result};
use aigit_plugin_kit::{fsutil, git};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 新版插件配置键。
pub const KEY_STORE: &str = "aigit-readfs.store";
pub const KEY_LAYER: &str = "aigit-readfs.layer";
pub const KEY_LAYER_ID: &str = "aigit-readfs.layerId";
pub const KEY_PRUNE_EXPIRE: &str = "aigit-readfs.pruneExpire";
pub const KEY_AUTO_PRUNE: &str = "aigit-readfs.autoPrune";
/// 内核约定键与写入的统一值（不再写死可执行路径或 `--layer`/`--store`）。
pub const KEY_FOLLOW_CMD: &str = "aigit.followCommand";
pub const FOLLOW_COMMAND_VALUE: &str = "aigit readfs cow follow";

const COW_CONFIG_REGEX: &str =
    r"^(aigit-readfs\.|aigit\.(cow|followcommand$)|extensions\.worktreeconfig$|core\.bare$)";

/// 一次 `git --git-dir=<gitdir> config --includes` 读出来的全部写时复制配置。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CowConfig {
    pub store: Option<String>,
    pub layer: Option<String>,
    pub layer_id: Option<String>,
    pub prune_expire: Option<String>,
    pub auto_prune: Option<String>,
    pub follow_cmd: Option<String>,
    pub worktree_config_enabled: bool,
    /// 仓库级（第一个出现的）`core.bare` 是否为 `true`。
    pub repo_is_bare: bool,
}

/// 单条命令共享一次的仓库上下文：discover、是否 bare、common_dir、配置与 store 各算一次（C6）。
#[derive(Debug, Clone)]
pub struct RepoCtx {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub data_dir: PathBuf,
    pub is_bare: bool,
    pub config: CowConfig,
}

impl RepoCtx {
    /// 从任意目录（仓根、链接工作树、`<wt_gitdir>` 或 bare 仓）建立一次仓库上下文。
    pub fn discover(dir: &Path) -> Result<Self> {
        if let Some((git_dir, common_dir)) = fast_discover_gitdir(dir)? {
            let data_dir = common_dir.join("aigit");
            let config = read_cow_config(&git_dir)?;
            let is_bare = config.repo_is_bare;
            return Ok(Self {
                git_dir,
                common_dir,
                data_dir,
                is_bare,
                config,
            });
        }
        let mut cmd = git::command(dir);
        cmd.args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--is-bare-repository",
        ]);
        let out = git::output(&mut cmd, None)?;
        if out.code != 0 {
            return Err(Error::new(
                "not_a_repo",
                format!("{} 不在 git 仓库里：{}", dir.display(), out.stderr.trim()),
            ));
        }
        let text = out.text();
        let mut lines = text.lines();
        let git_dir_raw = lines
            .next()
            .ok_or_else(|| Error::new("git", "git rev-parse 输出不完整（缺 git-dir）"))?;
        let common_dir_raw = lines
            .next()
            .ok_or_else(|| Error::new("git", "git rev-parse 输出不完整（缺 git-common-dir）"))?;
        let wt_is_bare = lines.next().is_some_and(|s| s.trim() == "true");

        let git_dir = fsutil::normalize_path(Path::new(git_dir_raw));
        let common_dir = fsutil::normalize_path(Path::new(common_dir_raw));
        let data_dir = common_dir.join("aigit");
        let config = read_cow_config(&git_dir)?;
        let is_bare = wt_is_bare || config.repo_is_bare;
        Ok(Self {
            git_dir,
            common_dir,
            data_dir,
            is_bare,
            config,
        })
    }

    /// 已知 `<wt_gitdir>` 时零 `rev-parse` 建立上下文（供 `cow follow` 等已知 `git_dir` 的入口用）。
    pub fn from_gitdir(gitdir: &Path) -> Result<Self> {
        let git_dir = fsutil::normalize_path(gitdir);
        if !git_dir.join("HEAD").is_file() {
            return Self::discover(&git_dir);
        }
        let common_dir = resolve_common_dir_from_gitdir(&git_dir)?;
        let data_dir = common_dir.join("aigit");
        let config = read_cow_config(&git_dir)?;
        let is_bare = config.repo_is_bare;
        Ok(Self {
            git_dir,
            common_dir,
            data_dir,
            is_bare,
            config,
        })
    }

    /// 零子进程解析下层库路径：优先显式 `--store`，其次读 `self.config.store`，默认 `<data_dir>/cow/lowers`。
    pub fn resolve_store(&self, explicit: Option<&Path>) -> Result<PathBuf> {
        if let Some(store) = explicit {
            return expand_store_arg(store);
        }
        if let Some(raw) = &self.config.store {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let p = expand_tilde(trimmed)?;
                if p.is_absolute() {
                    return Ok(p);
                }
                let base = if self.is_bare {
                    self.common_dir.as_path()
                } else {
                    self.common_dir.parent().unwrap_or(&self.common_dir)
                };
                return Ok(base.join(p));
            }
        }
        Ok(self.data_dir.join("cow").join("lowers"))
    }

    /// 零子进程构造供 `aigit_plugin_kit` 辅助函数使用的 `git::Git` 句柄。
    pub fn as_git(&self) -> git::Git {
        git::Git {
            common_dir: self.common_dir.clone(),
            data_dir: self.data_dir.clone(),
            config_error: Some("config"),
        }
    }
}

fn has_git_env_override() -> bool {
    const KEYS: [&str; 5] = [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_CEILING_DIRECTORIES",
    ];
    KEYS.iter().any(|k| std::env::var_os(k).is_some())
}

/// 零子进程快路识别仓根、链接工作树根、bare 仓与 `<wt_gitdir>`；
/// 遇到子目录或设置 `GIT_*` 指路环境变量时返回 `Ok(None)`，由调用方回退 `git rev-parse`。
fn fast_discover_gitdir(dir: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    if has_git_env_override() || !dir.is_dir() {
        return Ok(None);
    }
    let root = fsutil::normalize_path(dir);
    let dot_git = root.join(".git");
    let candidate = if dot_git.is_dir() {
        Some(dot_git)
    } else if dot_git.is_file() {
        std::fs::read_to_string(&dot_git)
            .ok()
            .map(|raw| resolve_gitdir_pointer(&root, &raw))
    } else if root.join("HEAD").is_file() {
        Some(root)
    } else {
        None
    };
    let Some(git_dir) = candidate else {
        return Ok(None);
    };
    if !git_dir.join("HEAD").is_file() {
        return Ok(None);
    }
    let common_dir = resolve_common_dir_from_gitdir(&git_dir)?;
    if common_dir.join("objects").is_dir() && common_dir.join("refs").is_dir() {
        Ok(Some((git_dir, common_dir)))
    } else {
        Ok(None)
    }
}

/// 仅解析仓库 `common_dir`（不读 `git config`）：优先走零子进程快路，子目录回退一次 `git rev-parse`。
pub(crate) fn resolve_common_dir(dir: &Path) -> Result<PathBuf> {
    if let Some((_, common)) = fast_discover_gitdir(dir)? {
        return Ok(common);
    }
    let mut cmd = git::command(dir);
    cmd.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let out = git::output(&mut cmd, None)?;
    if out.code != 0 {
        return Err(Error::new(
            "not_a_repo",
            format!("{} 不在 git 仓库里：{}", dir.display(), out.stderr.trim()),
        ));
    }
    Ok(fsutil::normalize_path(Path::new(out.text().trim())))
}

/// 原子写入全新工作树的 `<wt_gitdir>/config.worktree`（零 `git config` 子进程，C1 / C6）。
/// `explicit_store` 仅在用户显式传 `--store` 时写入，默认不另记 `store`。
pub fn write_worktree_config(
    wt_gitdir: &Path,
    bare: bool,
    layer: &Path,
    layer_id: &str,
    explicit_store: Option<&Path>,
) -> Result<()> {
    let mut text = String::new();
    if bare {
        text.push_str("[core]\n\tbare = false\n");
    }
    text.push_str("[aigit]\n\tfollowCommand = ");
    text.push_str(&quote_git_config_value(FOLLOW_COMMAND_VALUE));
    text.push('\n');
    text.push_str("[aigit-readfs]\n\tlayer = ");
    text.push_str(&quote_git_config_value(&layer.display().to_string()));
    text.push_str("\n\tlayerId = ");
    text.push_str(&quote_git_config_value(layer_id));
    text.push('\n');
    if let Some(store) = explicit_store {
        text.push_str("\tstore = ");
        text.push_str(&quote_git_config_value(&store.display().to_string()));
        text.push('\n');
    }
    let path = wt_gitdir.join("config.worktree");
    fsutil::write_atomic(&path, text.as_bytes(), true, true).map_err(|e| io_error(&path, e))
}

fn quote_git_config_value(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn resolve_common_dir_from_gitdir(git_dir: &Path) -> Result<PathBuf> {
    let commondir_file = git_dir.join("commondir");
    match std::fs::read_to_string(&commondir_file) {
        Ok(raw) => {
            let rel = raw.trim();
            if rel.is_empty() {
                return Ok(git_dir.to_path_buf());
            }
            let p = Path::new(rel);
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                git_dir.join(p)
            };
            Ok(fsutil::normalize_path(&joined))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(git_dir.to_path_buf()),
        Err(e) => Err(io_error(&commondir_file, e)),
    }
}

fn expand_store_arg(store: &Path) -> Result<PathBuf> {
    match store.to_str() {
        Some(s) => expand_tilde(s),
        None => Ok(store.to_path_buf()),
    }
}

/// 便捷入口：未复用 `RepoCtx` 的单次调用直接解析下层库（显式 `--store` 时零子进程）。
pub fn resolve_store(repo: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(store) = explicit {
        return expand_store_arg(store);
    }
    RepoCtx::discover(repo)?.resolve_store(None)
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

/// 唯一的工作树配置读取入口：用一次 `git --git-dir=<wt_gitdir> config --includes --null --get-regexp`
/// 拿齐全部键，工作树未挂载也能读，按 git 出现顺序后值覆盖前值（含空值清空与旧键名映射，C4）。
pub fn read_cow_config(wt_gitdir: &Path) -> Result<CowConfig> {
    let cwd = if wt_gitdir.is_dir() {
        wt_gitdir
    } else {
        wt_gitdir.parent().unwrap_or_else(|| Path::new("."))
    };
    let mut cmd = git::command(cwd);
    cmd.arg("--git-dir").arg(wt_gitdir).args([
        "config",
        "--includes",
        "--null",
        "--get-regexp",
        COW_CONFIG_REGEX,
    ]);
    let out = git::output(&mut cmd, None)?;
    match out.code {
        0 => Ok(parse_config_records(&out.stdout)),
        1 => Ok(CowConfig::default()),
        _ => Err(Error::new(
            "config",
            format!(
                "读 {} 的 git 配置失败：{}",
                wt_gitdir.display(),
                out.stderr.trim()
            ),
        )),
    }
}

pub(crate) fn parse_config_records(stdout: &[u8]) -> CowConfig {
    let mut cfg = CowConfig::default();
    let mut first_bare: Option<bool> = None;
    for rec in stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(rec);
        let (key, val) = match text.split_once('\n') {
            Some((k, v)) => (k, Some(v)),
            None => (text.as_ref(), None),
        };
        let key_lower = key.to_ascii_lowercase();
        if key_lower == "extensions.worktreeconfig" {
            cfg.worktree_config_enabled = val.is_none_or(|v| v.trim().eq_ignore_ascii_case("true"));
            continue;
        }
        if key_lower == "core.bare" {
            if first_bare.is_none() {
                first_bare = Some(val.is_none_or(|v| v.trim().eq_ignore_ascii_case("true")));
            }
            continue;
        }
        let value = val
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        if key_lower == "aigit.followcommand" {
            cfg.follow_cmd = value;
            continue;
        }
        if let Some(canon) = compat::normalize_config_key(&key_lower) {
            match canon {
                "store" => cfg.store = value,
                "layer" => cfg.layer = value,
                "layerid" => cfg.layer_id = value,
                "pruneexpire" => cfg.prune_expire = value,
                "autoprune" => cfg.auto_prune = value,
                _ => {}
            }
        }
    }
    cfg.repo_is_bare = first_bare.unwrap_or(false);
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_config_records_follows_git_last_wins_and_empty_clears() {
        let raw = b"core.bare\ntrue\0\
            extensions.worktreeconfig\ntrue\0\
            aigit-readfs.store\n/repo/store\0\
            aigit.cowstore\n/wt/legacy-store\0\
            aigit-readfs.layer\n/first/layer\0\
            aigit-readfs.layer\n\0\
            core.bare\nfalse\0";
        let cfg = parse_config_records(raw);
        assert!(cfg.repo_is_bare);
        assert!(cfg.worktree_config_enabled);
        assert_eq!(cfg.store.as_deref(), Some("/wt/legacy-store"));
        assert_eq!(cfg.layer, None);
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

    #[test]
    fn write_worktree_config_roundtrips_special_chars_through_git() {
        let root = std::env::temp_dir().join(format!(
            "aigit-readfs-cfg-test-{}-{}",
            std::process::id(),
            crate::identity::random_hex_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let status = std::process::Command::new("git")
            .current_dir(&root)
            .args(["init", "-q", "--bare"])
            .status()
            .unwrap();
        assert!(status.success());
        let status = std::process::Command::new("git")
            .current_dir(&root)
            .args(["config", "extensions.worktreeConfig", "true"])
            .status()
            .unwrap();
        assert!(status.success());

        let wt_gitdir = root.join("worktrees").join("w1");
        std::fs::create_dir_all(&wt_gitdir).unwrap();
        std::fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        std::fs::write(wt_gitdir.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let tricky_layer = Path::new(r#"/tmp/dir with spaces/#hash;semi/"quote"\slash/layer"#);
        let tricky_store = Path::new(r#"/tmp/my "store" #1/lowers"#);
        let id = "0123456789abcdef0123456789abcdef";
        write_worktree_config(&wt_gitdir, true, tricky_layer, id, Some(tricky_store)).unwrap();

        let cfg = read_cow_config(&wt_gitdir).unwrap();
        assert!(cfg.repo_is_bare);
        assert!(cfg.worktree_config_enabled);
        assert_eq!(cfg.follow_cmd.as_deref(), Some(FOLLOW_COMMAND_VALUE));
        assert_eq!(cfg.layer.as_deref(), tricky_layer.to_str());
        assert_eq!(cfg.layer_id.as_deref(), Some(id));
        assert_eq!(cfg.store.as_deref(), tricky_store.to_str());

        let _ = std::fs::remove_dir_all(&root);
    }
}
