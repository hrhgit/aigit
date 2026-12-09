//! `aigit-readfs` 的统一配置读取、仓库上下文与工作树→层发现（C4 / C6 / C7 / C11）。
//!
//! 规则：
//! - 读工作树配置只用一次 `git --git-dir=<wt_gitdir> config --includes --null --get-regexp ...`：
//!   天然认 `config.worktree`、`[include]`/`[includeIf]`，工作树没挂着也能读，按 git 出现顺序后值覆盖前值；
//! - 旧 `aigit.cow*` 键名与旧 `followCommand --layer` 兼容集中在 `compat.rs`；
//! - 枚举工作树（含主工作树）、工作树→层发现与仓库查找各只保留唯一入口。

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

/// 仓库里的一个工作树（含主工作树与 `<common_dir>/worktrees/*/` 链接工作树）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub gitdir: PathBuf,
    pub workdir: Option<PathBuf>,
    pub is_main: bool,
}

/// 单个工作树对应的写时复制层信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLayer {
    /// 该工作树的主层目录（配置优先，兼容旧 `followCommand --layer`，再回退默认 `<gitdir>/aigit-cow`）。
    pub layer: PathBuf,
    pub layer_id: Option<String>,
    /// 若工作树同时存在与 `layer` 不同的默认 `<gitdir>/aigit-cow`，一并记下供 `cow prune` 保护。
    pub default_layer_dir: Option<PathBuf>,
}

impl RepoCtx {
    /// 从任意目录（仓根、链接工作树、`<wt_gitdir>` 或 bare 仓）建立一次仓库上下文。
    pub fn discover(dir: &Path) -> Result<Self> {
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

/// 枚举仓库全部工作树（含主工作树与 `<common_dir>/worktrees/*/`），出错即报错不吞错（C4）。
pub fn list_worktrees(common_dir: &Path) -> Result<Vec<WorktreeInfo>> {
    let common_norm = fsutil::normalize_path(common_dir);
    let main_workdir = if common_norm.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common_norm.parent().map(fsutil::normalize_path)
    } else {
        None
    };
    let mut out = vec![WorktreeInfo {
        gitdir: common_norm.clone(),
        workdir: main_workdir,
        is_main: true,
    }];

    let wt_root = common_norm.join("worktrees");
    let entries = match std::fs::read_dir(&wt_root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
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
        let workdir = match std::fs::read_to_string(wt_gitdir.join("gitdir")) {
            Ok(raw) => resolve_gitdir_pointer(&wt_gitdir, &raw)
                .parent()
                .map(fsutil::normalize_path),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(io_error(&wt_gitdir.join("gitdir"), e)),
        };
        out.push(WorktreeInfo {
            gitdir: fsutil::normalize_path(&wt_gitdir),
            workdir,
            is_main: false,
        });
    }
    Ok(out)
}

/// 唯一的工作树→层发现函数（C4）：`cow prune`、`cow unmount`/`mount`/`status` 与反查共用。
pub fn layer_of(wt_gitdir: &Path) -> Result<Option<WorktreeLayer>> {
    let cfg = read_cow_config(wt_gitdir)?;
    layer_from_config(wt_gitdir, &cfg)
}

/// 已有 `CowConfig` 时直接推导层信息（避免重复跑 `git config`）。
pub(crate) fn layer_from_config(
    wt_gitdir: &Path,
    cfg: &CowConfig,
) -> Result<Option<WorktreeLayer>> {
    let default_layer = wt_gitdir.join("aigit-cow");
    let default_exists = match std::fs::symlink_metadata(&default_layer) {
        Ok(m) if m.is_dir() => Some(fsutil::normalize_path(&default_layer)),
        Ok(_) => None,
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(io_error(&default_layer, e)),
    };
    let configured = cfg
        .layer
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| {
            cfg.follow_cmd
                .as_deref()
                .and_then(compat::parse_follow_command_layer)
        })
        .map(|p| fsutil::normalize_path(&p));

    let Some(layer) = configured.or_else(|| default_exists.clone()) else {
        return Ok(None);
    };
    let extra_default = default_exists.filter(|d| *d != layer);
    Ok(Some(WorktreeLayer {
        layer,
        layer_id: cfg.layer_id.clone(),
        default_layer_dir: extra_default,
    }))
}

/// 统一查仓库 `common_dir`（C11）：按 `--repo` → 当前目录 → 层的 `tree/.git` → 下层库 `.repo` 顺序查找，
/// 不靠下层目录名猜。仅当显式 `--repo` 不是仓库时报错；其余顺序找不到返回 `Ok(None)`。
pub fn find_repo(
    explicit_repo: Option<&Path>,
    cwd: Option<&Path>,
    layer: Option<&Path>,
    lower: Option<&Path>,
) -> Result<Option<PathBuf>> {
    if let Some(repo) = explicit_repo {
        return Ok(Some(RepoCtx::discover(repo)?.common_dir));
    }
    if let Some(dir) = cwd
        && let Ok(ctx) = RepoCtx::discover(dir)
    {
        return Ok(Some(ctx.common_dir));
    }
    if let Some(layer_dir) = layer
        && let Some(wt_gitdir) = read_layer_tree_gitdir(layer_dir, None)
        && let Ok(ctx) = RepoCtx::from_gitdir(&wt_gitdir)
    {
        return Ok(Some(ctx.common_dir));
    }
    if let Some(lower_dir) = lower
        && let Some(store) = lower_dir.parent()
        && let Some(recorded) = crate::lower::read_store_repo(store)
        && let Ok(ctx) = RepoCtx::from_gitdir(&recorded)
    {
        return Ok(Some(ctx.common_dir));
    }
    Ok(None)
}

/// 从 `<layer>/tree/.git`（文件）解析层对应的 `<wt_gitdir>`。
/// `base_hint` 在相对路径模式下是工作树/挂载点路径；若未给且 `<layer>` 本身是 `<wt_gitdir>/aigit-cow`，
/// 优先识别 `<layer>/../gitdir` 对应的父目录。
pub fn read_layer_tree_gitdir(layer: &Path, base_hint: Option<&Path>) -> Option<PathBuf> {
    let dot_git = layer.join("tree").join(".git");
    if dot_git.is_file()
        && let Ok(raw) = std::fs::read_to_string(&dot_git)
    {
        let trimmed = raw.trim().trim_start_matches("gitdir:").trim();
        let p = Path::new(trimmed);
        if p.is_absolute() {
            let resolved = fsutil::normalize_path(p);
            if resolved.is_dir() {
                return Some(resolved);
            }
        } else if let Some(base) = base_hint {
            let resolved = resolve_gitdir_pointer(base, &raw);
            if resolved.is_dir() {
                return Some(resolved);
            }
        }
    }
    // 默认层位置 `<wt_gitdir>/aigit-cow`：直接从父目录找 `<wt_gitdir>/gitdir`。
    if let Some(parent) = layer.parent()
        && parent.join("gitdir").is_file()
    {
        return Some(fsutil::normalize_path(parent));
    }
    None
}

/// 在仓库 `common_dir` 里按工作树目录路径找对应的 `(WorktreeInfo, WorktreeLayer)`（C4）。
pub fn find_worktree_layer_by_path(
    common_dir: &Path,
    target_workdir: &Path,
) -> Result<Option<(WorktreeInfo, WorktreeLayer)>> {
    let target_norm = fsutil::normalize_path(target_workdir);
    for wt in list_worktrees(common_dir)? {
        if wt.workdir.as_deref() == Some(target_norm.as_path()) {
            if let Some(wl) = layer_of(&wt.gitdir)? {
                return Ok(Some((wt, wl)));
            }
            return Ok(None);
        }
    }
    Ok(None)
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
    fsutil::normalize_path(&joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_config_records_follows_git_last_wins_and_empty_clears() {
        // 仓库级新键在前、工作树级旧键在后：后者胜出（作用域与 git 一致）；空值清空。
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
}
