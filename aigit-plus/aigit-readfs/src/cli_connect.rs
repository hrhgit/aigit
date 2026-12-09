//! `aigit-readfs cow connect`、`cow unmount` 以及工作树层查找与挂载身份核对
//! （S13、S14、S16、M11、M14、M16、M18）。

use crate::cli_setup::{SetupFailure, SetupWorktree, emit_setup_failure, setup_cow_worktree};
use crate::fail_with_data;
use aigit_plugin_kit::{center, git};
use aigit_readfs::config::{
    normalize_path_best_effort, read_mounted_workdir_layer, read_worktree_cow_config,
    resolve_gitdir_pointer,
};
use aigit_readfs::{Error, Result, StopError, identity, lower};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `cow connect` 的参数。
pub struct Connect<'a> {
    pub repo: &'a Path,
    pub path: &'a Path,
    pub name: Option<&'a str>,
    pub store: Option<&'a Path>,
    pub layer: Option<&'a Path>,
    pub commit: Option<&'a str>,
}

/// 一条命令建好并挂好写时复制工作目录，由 aigit 认领，立即可用。
pub fn connect(ask: &Connect) -> i32 {
    match connect_inner(ask) {
        Ok(v) => {
            aigit_plugin_kit::out::line(v);
            0
        }
        Err(err) => emit_setup_failure(err),
    }
}

/// 停下并卸载挂着 `path` 或 `layer` 的 `cow mount` 守护进程。
pub fn unmount(repo: &Path, path: Option<&Path>, layer: Option<&Path>, lazy: bool) -> i32 {
    match unmount_inner(repo, path, layer, lazy) {
        Ok(v) => {
            aigit_plugin_kit::out::line(v);
            0
        }
        Err(StopError { error, holders }) => {
            let data = match holders {
                Some(h) => json!({ "holders": h }),
                None => Value::Null,
            };
            fail_with_data(&error, data, None)
        }
    }
}

/// 解析层目录及其登记的预期层身份号（用于 M14/M18 核对）。
pub(crate) fn resolve_layer_with_id(
    repo: &Path,
    path: Option<&Path>,
    layer: Option<&Path>,
) -> Result<(PathBuf, Option<String>)> {
    if let Some(layer) = layer {
        let c = std::fs::canonicalize(layer)
            .map_err(|e| Error::new("io", format!("{}：{e}", layer.display())))?;
        return Ok((c, None));
    }
    let target = path.unwrap_or_else(|| Path::new("."));
    if let Some(found) = read_mounted_workdir_layer(target) {
        return Ok(found);
    }
    if let Some(found) = layer_from_repo_worktrees(repo, target)? {
        return Ok(found);
    }
    Err(Error::new(
        "usage",
        format!(
            "找不到 {} 对应的写时复制层目录（请传 --layer，传 --repo 指定仓库，或在已挂载的写时复制工作目录里运行）",
            target.display()
        ),
    ))
}

/// 按 `--layer`、工作目录配置或仓库工作树元数据找层目录，并核对层身份号（M14）。
pub(crate) fn resolve_layer(
    repo: &Path,
    path: Option<&Path>,
    layer: Option<&Path>,
) -> Result<PathBuf> {
    let (found, expected_id) = resolve_layer_with_id(repo, path, layer)?;
    verify_expected_layer_id(&found, expected_id.as_deref())?;
    Ok(found)
}

fn verify_expected_layer_id(layer: &Path, expected_id: Option<&str>) -> Result<()> {
    if !layer.is_dir() {
        return Err(Error::new(
            "io",
            format!(
                "工作树登记的层目录 {} 不存在（可能已被移动）",
                layer.display()
            ),
        ));
    }
    if let Some(want) = expected_id
        && let Some(actual) = identity::read_layer_id(layer)?
        && actual != want
    {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 的身份（{}）与工作树登记的身份（{}）不符，拒绝操作",
                layer.display(),
                &actual[..8.min(actual.len())],
                &want[..8.min(want.len())]
            ),
        ));
    }
    Ok(())
}

fn layer_from_repo_worktrees(
    repo: &Path,
    target: &Path,
) -> Result<Option<(PathBuf, Option<String>)>> {
    let target_norm = normalize_path_best_effort(target);
    let Ok(g) = git::Git::discover(repo, false) else {
        return Ok(None);
    };
    let wt_root = g.common_dir.join("worktrees");
    let Ok(entries) = std::fs::read_dir(&wt_root) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        let wt_gitdir = entry.path();
        let Ok(gitdir_text) = std::fs::read_to_string(wt_gitdir.join("gitdir")) else {
            continue;
        };
        let dot_git = resolve_gitdir_pointer(&wt_gitdir, &gitdir_text);
        let Some(wt_dir) = dot_git.parent() else {
            continue;
        };
        if normalize_path_best_effort(wt_dir) != target_norm {
            continue;
        }
        let cfg = read_worktree_cow_config(&wt_gitdir)?;
        if let Some(layer) = cfg.layer {
            return Ok(Some((PathBuf::from(layer), cfg.layer_id)));
        }
        let default_layer = wt_gitdir.join("aigit-cow");
        if default_layer.is_dir() {
            return Ok(Some((default_layer, cfg.layer_id)));
        }
    }
    Ok(None)
}

/// `cow mount` 挂上前核对层目录与工作树登记是否一致，拦住被 `mv` 走的层（M14）和异层顶替（M18）。
pub(crate) fn verify_worktree_mount_identity(
    repo: &Path,
    lower: &Path,
    layer: &Path,
    explicit_mp: Option<&Path>,
) -> Result<()> {
    let Ok(layer_canon) = std::fs::canonicalize(layer) else {
        return Ok(());
    };
    let actual_id = identity::read_layer_id(&layer_canon)?;
    let target_mp = match explicit_mp {
        Some(mp) => Some(normalize_path_best_effort(mp)),
        None => {
            aigit_readfs::read_mountpoint(&layer_canon)?.map(|m| normalize_path_best_effort(&m))
        }
    };

    // 1. 若层自身带 `tree/.git`，顺着它找到对应的 `wt_gitdir` 核对 `config.worktree`（不依赖 cwd/--repo）。
    let upper_git = layer_canon.join("tree").join(".git");
    if upper_git.is_file()
        && let Ok(text) = std::fs::read_to_string(&upper_git)
    {
        let base = target_mp.as_deref().unwrap_or(&layer_canon);
        let wt_gitdir = resolve_gitdir_pointer(base, &text);
        if wt_gitdir.is_dir() {
            let cfg = read_worktree_cow_config(&wt_gitdir)?;
            check_layer_matches_worktree_cfg(&layer_canon, actual_id.as_deref(), &cfg, &wt_gitdir)?;
        }
    }

    // 2. 若目标挂载点对应仓库里已登记的某个写时复制工作树，核对注册层路径与层身份（M18）。
    let Some(mp) = target_mp else {
        return Ok(());
    };
    let candidate_repos: Vec<PathBuf> = [Some(repo.to_path_buf()), infer_repo_from_lower(lower)]
        .into_iter()
        .flatten()
        .collect();
    for cand in candidate_repos {
        if let Some((reg_layer, reg_id)) = layer_from_repo_worktrees(&cand, &mp)? {
            let reg_norm = normalize_path_best_effort(&reg_layer);
            if reg_norm != layer_canon {
                return Err(Error::new(
                    "conflict",
                    format!(
                        "挂载点 {} 已登记给写时复制层 {}，拒绝用 {} 顶替挂载",
                        mp.display(),
                        reg_norm.display(),
                        layer_canon.display()
                    ),
                ));
            }
            if let (Some(want), Some(actual)) = (reg_id.as_deref(), actual_id.as_deref())
                && want != actual
            {
                return Err(Error::new(
                    "conflict",
                    format!(
                        "挂载点 {} 登记的层身份（{}）与当前层（{}）不符，拒绝挂载",
                        mp.display(),
                        &want[..8.min(want.len())],
                        &actual[..8.min(actual.len())]
                    ),
                ));
            }
            break;
        }
    }
    Ok(())
}

fn check_layer_matches_worktree_cfg(
    layer_canon: &Path,
    actual_id: Option<&str>,
    cfg: &aigit_readfs::config::WorktreeCowConfig,
    wt_gitdir: &Path,
) -> Result<()> {
    if let Some(reg_layer) = &cfg.layer {
        let reg_norm = normalize_path_best_effort(Path::new(reg_layer));
        if reg_norm != layer_canon {
            return Err(Error::new(
                "conflict",
                format!(
                    "层目录 {} 与工作树（{}）登记的层路径 {} 不符（层目录可能被移动或复制），拒绝挂载",
                    layer_canon.display(),
                    wt_gitdir.display(),
                    reg_norm.display()
                ),
            ));
        }
    }
    if let (Some(want), Some(actual)) = (cfg.layer_id.as_deref(), actual_id)
        && want != actual
    {
        return Err(Error::new(
            "conflict",
            format!(
                "层目录 {} 的身份与工作树登记的身份不符，拒绝挂载",
                layer_canon.display()
            ),
        ));
    }
    Ok(())
}

/// 当 `--lower` 落在仓库默认的 `<gitdir>/aigit/cow/lowers/<commit>` 下时反推出仓库目录。
fn infer_repo_from_lower(lower: &Path) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(lower).ok()?;
    let store = canon.parent()?;
    let cow = store.parent()?;
    let aigit_dir = cow.parent()?;
    if aigit_dir.file_name().and_then(|n| n.to_str()) == Some("aigit") {
        return aigit_dir.parent().map(Path::to_path_buf);
    }
    None
}

/// 照 `aigit connect` 校验工作目录名字：第一段不能和 aigit 自己的引用重名。
fn validate_name(path: &Path, explicit: Option<&str>) -> Result<String> {
    let name = explicit
        .map(str::to_string)
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    if name.is_empty() {
        return Err(Error::new(
            "usage",
            "工作目录的名字不能为空，请用 --name 指定",
        ));
    }
    let first = name.split('/').next().unwrap_or_default();
    let ours = ["main", "v", "cand", "abandoned"];
    if ours.iter().any(|own| first.eq_ignore_ascii_case(own)) {
        return Err(Error::new(
            "name",
            format!(
                "工作目录的名字不能是 {first} 或以 {first}/ 开头：它的分支 aigit/{name} 会和 aigit 自己的引用（主干是 aigit/main）重名。用 --name 另起一个名字"
            ),
        ));
    }
    Ok(name)
}

/// M11：先核对中心已初始化并取当前主干；若传入 `--commit` 与主干不同，显式拒绝而不静默快进或误开改动。
fn resolve_connect_commit(repo: &Path, commit: Option<&str>) -> Result<String> {
    let said = center::request(repo, &json!({"op": "main"}))?;
    let main = said["main"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Error::new("no_main", "中心还没有主干提交，请先 aigit init"))?;
    if let Some(requested) = commit {
        let resolved = lower::resolve(repo, requested)?;
        if resolved != main {
            return Err(Error::new(
                "usage",
                format!(
                    "cow connect 只能从当前主干提交（{}）建目录，不能用非主干提交 {}（内核尚无不自动合并主干的认领接口，直接 aigit sync 会把祖先快进回主干或对分叉提交误开改动；要从指定提交建工作树请改用 cow init --commit）",
                    &main[..8.min(main.len())],
                    &resolved[..8.min(resolved.len())],
                ),
            ));
        }
    }
    Ok(main)
}

fn connect_inner(ask: &Connect) -> std::result::Result<Value, SetupFailure> {
    aigit_readfs::check()?;
    let cwd = std::env::current_dir().map_err(|e| Error::new("io", format!("当前目录：{e}")))?;
    let target_abs = std::path::absolute(cwd.join(ask.path))
        .map_err(|e| Error::new("io", format!("{}：{e}", ask.path.display())))?;
    let name = validate_name(&target_abs, ask.name)?;
    let branch = format!("aigit/{name}");
    let commit = resolve_connect_commit(ask.repo, ask.commit)?;

    let done = setup_cow_worktree(&SetupWorktree {
        repo: ask.repo,
        target: Some(ask.path),
        branch: &branch,
        store: ask.store,
        layer: ask.layer,
        commit: &commit,
        keep_mounted: true,
        enlist: true,
    })?;

    Ok(json!({
        "ok": true,
        "path": done.path.display().to_string(),
        "branch": done.branch,
        "base": done.commit,
        "layer": done.layer.display().to_string(),
        "layer_id": done.layer_id,
        "lower": done.lower.display().to_string(),
        "store": done.store.display().to_string(),
        "pid": done.pid,
        "follow_command": done.follow_command,
        "lower_ms": done.lower_ms,
        "mount_ms": done.mount_ms,
        "index_ms": done.index_ms,
        "sync_ms": done.sync_ms,
        "ms": done.total_ms,
    }))
}

fn unmount_json(
    unmounted: bool,
    was_mounted: bool,
    cleaned: bool,
    lazy_unmount: bool,
    pid: Option<u32>,
    layer: Option<&Path>,
    mountpoint: Option<&Path>,
) -> Value {
    json!({
        "ok": true,
        "unmounted": unmounted,
        "was_mounted": was_mounted,
        "cleaned": cleaned,
        "lazy_unmount": lazy_unmount,
        "pid": pid,
        "layer": layer.map(|p| p.display().to_string()),
        "mountpoint": mountpoint.map(|p| p.display().to_string()),
    })
}

fn unmount_inner(
    repo: &Path,
    path: Option<&Path>,
    layer: Option<&Path>,
    lazy: bool,
) -> std::result::Result<Value, StopError> {
    let (layer, expected_id) = match resolve_layer_with_id(repo, path, layer) {
        Ok(pair) => pair,
        Err(err) => return unmount_unregistered_path(path, layer, err),
    };
    verify_expected_layer_id(&layer, expected_id.as_deref())?;
    let mp = aigit_readfs::read_mountpoint(&layer)?;

    if let Some(stop) = aigit_readfs::stop_mount_with(&layer, lazy)? {
        let pid_text = stop
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "?".to_string());
        if !aigit_readfs::wait_unmounted(&layer, mp.as_deref(), Duration::from_secs(10))? {
            return Err(Error::new(
                "unmount",
                format!("已通知挂载进程 {pid_text} 停止，但 10 秒内仍未卸完"),
            )
            .into());
        }
        return Ok(unmount_json(
            true,
            true,
            false,
            stop.lazy,
            stop.pid,
            Some(&layer),
            mp.as_deref(),
        ));
    }

    unmount_when_socket_unreachable(&layer, mp.as_deref())
}

/// M16：仓外按路径卸载时，若路径本身已是断连残留 FUSE 挂载仍顺手清掉；若仍活挂则明确报错。
fn unmount_unregistered_path(
    path: Option<&Path>,
    layer: Option<&Path>,
    err: Error,
) -> std::result::Result<Value, StopError> {
    if layer.is_none()
        && let Some(p) = path
    {
        let norm = normalize_path_best_effort(p);
        if aigit_readfs::is_dead_readfs_mount(&norm)? && aigit_readfs::clean_mountpoint(&norm)? {
            return Ok(unmount_json(
                true,
                true,
                true,
                false,
                None,
                None,
                Some(&norm),
            ));
        }
        if aigit_readfs::is_mounted_path(&norm).unwrap_or(false) {
            return Err(Error::new(
                "unmount",
                format!(
                    "挂载点 {} 仍在挂载，但找不到对应的层目录（请传 --layer 或 --repo 指定仓库）",
                    norm.display()
                ),
            )
            .into());
        }
    }
    Err(err.into())
}

/// 控制套接字不可达时：核对层身份后清断连残留；若挂载或层锁仍活着绝不谎报 `ok: true`（S13/S16）。
fn unmount_when_socket_unreachable(
    layer: &Path,
    mp: Option<&Path>,
) -> std::result::Result<Value, StopError> {
    let my_layer_id = identity::read_layer_id(layer)?;
    let cleaned = if let Some(mp_p) = mp {
        let mount_owner = aigit_readfs::mount_layer_id_at(mp_p)?;
        if let (Some(owner), Some(mine)) = (mount_owner.as_deref(), my_layer_id.as_deref())
            && owner != mine
        {
            return Err(Error::new(
                "conflict",
                format!(
                    "挂载点 {} 当前挂着另一个层目录，拒绝由 {} 卸载",
                    mp_p.display(),
                    layer.display()
                ),
            )
            .into());
        }
        aigit_readfs::clean_mountpoint(mp_p)?
    } else {
        false
    };
    if cleaned {
        aigit_readfs::clear_layer_session(layer);
        return Ok(unmount_json(true, true, true, false, None, Some(layer), mp));
    }

    let layer_locked = aigit_readfs::is_layer_locked(layer)?;
    let mp_mounted = mp.is_some_and(|m| aigit_readfs::is_mounted_path(m).unwrap_or(false));
    if mp_mounted && !layer_locked {
        return Err(Error::new(
            "conflict",
            format!(
                "挂载点 {} 仍在挂载，但层目录 {} 未持层锁（可能是复制出来的层副本），拒绝卸载",
                mp.unwrap().display(),
                layer.display()
            ),
        )
        .into());
    }
    if mp_mounted || layer_locked {
        let pid_hint = identity::read_pid(layer)
            .map(|p| format!("（守护进程 PID {p}）"))
            .unwrap_or_default();
        return Err(Error::new(
            "unmount",
            format!(
                "层目录 {} 的挂载仍活着{}，但控制套接字不可达，未卸载",
                layer.display(),
                pid_hint
            ),
        )
        .into());
    }

    aigit_readfs::clear_layer_session(layer);
    Ok(unmount_json(
        false,
        false,
        false,
        false,
        None,
        Some(layer),
        mp,
    ))
}
