//! 工作树枚举、工作树→层发现与仓库查找（唯一入口，C4 / C11）。

use super::{CowConfig, read_cow_config, resolve_common_dir};
use crate::Result;
use crate::compat;
use crate::slots::io_error;
use aigit_plugin_kit::fsutil;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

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
pub fn layer_from_config(wt_gitdir: &Path, cfg: &CowConfig) -> Result<Option<WorktreeLayer>> {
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

/// 按固定优先级（`--repo` → 当前目录 → 层的 `tree/.git` → 下层库 `.repo`）收集去重后的候选仓库 `common_dir`（C11）。
/// 仅当显式 `--repo` 不是仓库时报错；无显式 `--repo` 时收集全部可达候选，避免调用方 `cwd` 恰好落在另一无关仓库时漏检 `<store>/.repo`。
pub(crate) fn find_candidate_repos(
    explicit_repo: Option<&Path>,
    cwd: Option<&Path>,
    layer: Option<&Path>,
    lower: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    if let Some(repo) = explicit_repo {
        return Ok(vec![resolve_common_dir(repo)?]);
    }
    let mut repos = Vec::new();
    let mut push_unique = |common: PathBuf| {
        if !repos.contains(&common) {
            repos.push(common);
        }
    };
    if let Some(dir) = cwd
        && let Ok(common) = resolve_common_dir(dir)
    {
        push_unique(common);
    }
    if let Some(layer_dir) = layer
        && let Some(wt_gitdir) = read_layer_tree_gitdir(layer_dir, None)
        && let Ok(common) = resolve_common_dir(&wt_gitdir)
    {
        push_unique(common);
    }
    if let Some(lower_dir) = lower
        && let Some(store) = lower_dir.parent()
        && let Some(recorded) = crate::lower::read_store_repo(store)
        && let Ok(common) = resolve_common_dir(&recorded)
    {
        push_unique(common);
    }
    Ok(repos)
}

/// 统一查仓库 `common_dir`（C11）：按 `--repo` → 当前目录 → 层的 `tree/.git` → 下层库 `.repo` 顺序查找，
/// 不靠下层目录名猜。仅当显式 `--repo` 不是仓库时报错；其余顺序找不到返回 `Ok(None)`。
pub fn find_repo(
    explicit_repo: Option<&Path>,
    cwd: Option<&Path>,
    layer: Option<&Path>,
    lower: Option<&Path>,
) -> Result<Option<PathBuf>> {
    Ok(find_candidate_repos(explicit_repo, cwd, layer, lower)?
        .into_iter()
        .next())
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
