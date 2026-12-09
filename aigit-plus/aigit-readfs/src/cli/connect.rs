//! `aigit-readfs cow connect`、`cow unmount` 以及工作树层查找（S13、S14、S16、M11、M14、M16、M18）。

use crate::cli::setup::{
    SetupFailure, SetupMode, SetupWorktree, emit_setup_failure, setup_cow_worktree,
};
use crate::fail_with_data;
use aigit_plugin_kit::{center, fsutil::normalize_path};
use aigit_readfs::config::{RepoCtx, find_worktree_layer_by_path, layer_of};
use aigit_readfs::teardown::{How, Target, teardown};
use aigit_readfs::timeouts::UNMOUNT_WAIT;
use aigit_readfs::{Error, Result, StopError, identity, lower};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
    if target.is_dir()
        && let Ok(ctx) = RepoCtx::discover(target)
        && let Some(wl) = layer_of(&ctx.git_dir)?
    {
        return Ok((wl.layer, wl.layer_id));
    }
    if let Ok(ctx) = RepoCtx::discover(repo)
        && let Some((_, wl)) = find_worktree_layer_by_path(&ctx.common_dir, target)?
    {
        return Ok((wl.layer, wl.layer_id));
    }
    Err(Error::new(
        "usage",
        format!(
            "找不到 {} 对应的写时复制层目录（请传 --layer，传 --repo 指定仓库，或在已挂载的写时复制工作目录里运行）",
            target.display()
        ),
    ))
}

/// 按 `--layer`、工作目录配置或仓库工作树元数据找层目录，并核对层身份号（M14 / C11）。
pub(crate) fn resolve_layer(
    repo: &Path,
    path: Option<&Path>,
    layer: Option<&Path>,
) -> Result<PathBuf> {
    let (found, expected_id) = resolve_layer_with_id(repo, path, layer)?;
    identity::verify_expected_layer_id(&found, expected_id.as_deref())?;
    Ok(found)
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
fn resolve_connect_commit(ctx: &RepoCtx, repo: &Path, commit: Option<&str>) -> Result<String> {
    let said = center::request(repo, &json!({"op": "main"}))?;
    let main = said["main"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Error::new("no_main", "中心还没有主干提交，请先 aigit init"))?;
    if let Some(requested) = commit {
        let resolved = lower::resolve(&ctx.common_dir, requested)?;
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
    let ctx = RepoCtx::discover(ask.repo)?;
    let commit = resolve_connect_commit(&ctx, ask.repo, ask.commit)?;

    let done = setup_cow_worktree(&SetupWorktree {
        ctx: &ctx,
        target: Some(ask.path),
        branch: &branch,
        store: ask.store,
        layer: ask.layer,
        commit: &commit,
        mode: SetupMode::Connect,
    })?;

    let path_text = done.path.display().to_string();
    Ok(json!({
        "ok": true,
        "path": path_text,
        "workdir": path_text,
        "branch": done.branch,
        "base": done.commit,
        "commit": done.commit,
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
    let how = if lazy { How::Lazy } else { How::Polite };
    match resolve_layer_with_id(repo, path, layer) {
        Ok((layer_path, expected_id)) => {
            let mp = aigit_readfs::read_mountpoint(&layer_path)?;
            let out = teardown(
                Target::Layer {
                    layer: &layer_path,
                    mountpoint: mp.as_deref(),
                    expected_layer_id: expected_id.as_deref(),
                    wait_timeout: UNMOUNT_WAIT,
                },
                how,
            )?;
            Ok(unmount_json(
                out.unmounted,
                out.unmounted,
                out.cleaned_dead,
                out.lazy,
                out.pid,
                Some(&layer_path),
                mp.as_deref(),
            ))
        }
        Err(err) => {
            if layer.is_none()
                && let Some(p) = path
            {
                let norm = normalize_path(p);
                let out = teardown(Target::UnregisteredMount { mountpoint: &norm }, how)?;
                return Ok(unmount_json(
                    out.unmounted,
                    out.unmounted,
                    out.cleaned_dead,
                    out.lazy,
                    out.pid,
                    None,
                    Some(&norm),
                ));
            }
            Err(err.into())
        }
    }
}
