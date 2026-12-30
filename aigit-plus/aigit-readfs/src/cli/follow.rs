//! `aigit-readfs cow lower|swap|follow|prune|init`：按提交建下层、换下层、替 aigit 跟主干、
//! 清理旧下层、以及底层建工作树入口（`docs/plus/cow/follow.md`）。

use crate::cli::setup::{
    SetupFailure, SetupMode, SetupWorktree, emit_setup_failure, setup_cow_worktree,
};
use crate::cli::swap::{CommitSwap, swap_manual, swap_to_commit};
use crate::cli::{canon, ok_or_fail};
use aigit_readfs::config::{RepoCtx, layer_from_config, resolve_store};
use aigit_readfs::{Error, Result, identity, lower};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `cow lower`：在下层库里建提交的一份（`--store` 可省略，默认走统一配置）。
pub fn build(repo: &Path, store: Option<&Path>, commit: &str, from: Option<&str>) -> i32 {
    let start = Instant::now();
    ok_or_fail(resolve_store(repo, store).and_then(|store| {
        lower::build(repo, &store, commit, from).map(|built| {
            let mut value = json!(built);
            value["ok"] = json!(true);
            value["ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
            value
        })
    }))
}

/// `cow swap`：换下层（与 `cow follow`、`cow connect` 共用统一换下层规划与 `check-ignore` 拦截）。
pub fn swap(layer: &Path, to: &Path, old: Option<&Path>, paths: &[PathBuf]) -> i32 {
    ok_or_fail(swap_manual(layer, to, old, paths))
}

/// `cow follow`：配成 `aigit.followCommand = "aigit readfs cow follow"` 用；
/// `--layer` 与 `--store` 均可省略，运行时从工作树配置统一读取（C1 / C4）。
pub fn follow(layer: Option<&Path>, store: Option<&Path>) -> i32 {
    ok_or_fail(follow_inner(layer, store))
}

fn follow_inner(explicit_layer: Option<&Path>, explicit_store: Option<&Path>) -> Result<Value> {
    let start = Instant::now();
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Error::new("io", format!("标准输入：{e}")))?;
    let told: Value = serde_json::from_str(&text)
        .map_err(|e| Error::new("usage", format!("标准输入不是 JSON：{e}")))?;
    let field = |key: &str| {
        told[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::new("usage", format!("标准输入里没有 {key}")))
    };
    let (dir, git_dir, old_main, new_main) = (
        field("dir")?,
        told["git_dir"].as_str().map(PathBuf::from),
        field("old_main")?,
        field("new_main")?,
    );
    let repo = PathBuf::from(&dir);
    let ctx = match git_dir.as_deref() {
        Some(gd) => RepoCtx::from_gitdir(gd)?,
        None => RepoCtx::discover(&repo)?,
    };
    let layer = match explicit_layer {
        Some(l) => canon(l)?,
        None => {
            let wl = layer_from_config(&ctx.git_dir, &ctx.config)?.ok_or_else(|| {
                Error::new(
                    "usage",
                    format!(
                        "工作树 {} 未配置写时复制层目录（请设 aigit-readfs.layer 或传 --layer）",
                        repo.display()
                    ),
                )
            })?;
            identity::verify_expected_layer_id(&wl.layer, wl.layer_id.as_deref())?;
            wl.layer
        }
    };
    let store_raw = ctx.resolve_store(explicit_store)?;
    std::fs::create_dir_all(&store_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", store_raw.display())))?;
    let store = canon(&store_raw)?;

    let told_paths: Option<Vec<String>> = told["paths"].as_array().map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    });
    let mut done = swap_to_commit(&CommitSwap {
        ctx: &ctx,
        workdir: &repo,
        layer: &layer,
        store: &store,
        old_main: &old_main,
        new_main: &new_main,
        told_paths: told_paths.as_deref(),
    })?;
    match lower::spawn_auto_prune_if_needed(&ctx, &store) {
        Ok(true) => {
            done.value["prune_started"] = json!(true);
        }
        Ok(false) => {}
        Err(e) => aigit_plugin_kit::warn!(
            code = e.code,
            "aigit-readfs：触发后台清理旧下层未完成（不影响跟主干）：{}",
            e.message
        ),
    }
    done.value["built"] = json!(done.built);
    done.value["paths"] = json!(done.total_paths);
    done.value["follow_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
    Ok(done.value)
}

/// `cow prune` 的参数。
pub struct Prune<'a> {
    pub store: Option<&'a Path>,
    pub repo: Option<&'a Path>,
    pub expire: Option<&'a str>,
    pub layers: &'a [PathBuf],
    pub dry_run: bool,
    pub auto: bool,
    pub no_repo: bool,
}

/// `cow prune`：清理下层库里不再使用且已过宽限期的旧下层（单次 `RepoCtx` 贯穿，C6）。
pub fn prune(ask: &Prune) -> i32 {
    ok_or_fail(prune_inner(ask))
}

fn prune_inner(ask: &Prune) -> Result<Value> {
    let start = Instant::now();
    if ask.auto {
        if ask.no_repo {
            return Err(Error::new(
                "usage",
                "--auto 需要仓库上下文，不能与 --no-repo 同时使用",
            ));
        }
        let repo_dir = ask.repo.unwrap_or_else(|| Path::new("."));
        let ctx = RepoCtx::from_gitdir(repo_dir)?;
        let store = ctx.resolve_store(ask.store)?;
        return match lower::prune_auto_with_ctx(&ctx, &store)? {
            Some(report) => {
                let mut value = json!(report);
                value["ok"] = json!(true);
                value["skipped"] = json!(false);
                value["ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
                Ok(value)
            }
            None => Ok(json!({
                "ok": true,
                "store": store.display().to_string(),
                "skipped": true,
                "ms": start.elapsed().as_secs_f64() * 1000.0,
            })),
        };
    }

    let (store, ctx_opt) = if ask.no_repo {
        let Some(store) = ask.store else {
            return Err(Error::new("usage", "使用 --no-repo 时必须同时指定 --store"));
        };
        let resolved = resolve_store(Path::new("."), Some(store))?;
        (resolved, None)
    } else {
        let repo_dir = ask.repo.unwrap_or_else(|| Path::new("."));
        let ctx = RepoCtx::discover(repo_dir).map_err(|e| {
            Error::new(
                e.code,
                format!(
                    "{}；无法核对主干与工作树引用，不执行清理（请传 --repo 指定仓库，或对独立下层库显式传 --no-repo）",
                    e.message
                ),
            )
        })?;
        let store = ctx.resolve_store(ask.store)?;
        (store, Some(ctx))
    };

    let expire = match ask.expire {
        Some(text) => lower::parse_expire(text)?,
        None => match &ctx_opt {
            Some(ctx) => lower::read_prune_config_from(&ctx.config)?.expire,
            None => std::time::Duration::from_secs(lower::DEFAULT_EXPIRE_SECS),
        },
    };
    let report = lower::prune_with_common_dir(
        &lower::PruneOptions {
            store,
            repo: ctx_opt.as_ref().map(|c| c.git_dir.clone()),
            expire,
            extra_layers: ask.layers.to_vec(),
            dry_run: ask.dry_run,
        },
        ctx_opt.as_ref().map(|c| c.common_dir.as_path()),
    )?;
    let mut value = json!(report);
    value["ok"] = json!(true);
    value["ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
    Ok(value)
}

/// `cow init` 要的东西。
pub struct Init<'a> {
    pub repo: &'a Path,
    pub layer: &'a Path,
    pub store: Option<&'a Path>,
    pub commit: &'a str,
    pub branch: &'a str,
    pub mountpoint: Option<&'a Path>,
}

/// `cow init`：把层建成仓库的一个工作树，与 `cow connect` 共用同一条建目录路径（M8）。
pub fn init(ask: &Init) -> i32 {
    match init_inner(ask) {
        Ok(value) => {
            aigit_plugin_kit::out::line(value);
            0
        }
        Err(err) => emit_setup_failure(err),
    }
}

fn init_inner(ask: &Init) -> std::result::Result<Value, SetupFailure> {
    let ctx = RepoCtx::discover(ask.repo)?;
    let commit = lower::resolve(&ctx.common_dir, ask.commit)?;
    let done = setup_cow_worktree(&SetupWorktree {
        ctx: &ctx,
        target: ask.mountpoint,
        branch: ask.branch,
        store: ask.store,
        layer: Some(ask.layer),
        commit: &commit,
        mode: SetupMode::Init,
    })?;
    let workdir_text = done.path.display().to_string();
    Ok(json!({
        "ok": true,
        "workdir": workdir_text,
        "path": workdir_text,
        "layer": done.layer.display().to_string(),
        "layer_id": done.layer_id,
        "lower": done.lower.display().to_string(),
        "store": done.store.display().to_string(),
        "commit": done.commit,
        "base": done.commit,
        "branch": done.branch,
        "follow_command": done.follow_command,
        "index_ms": done.index_ms,
        "ms": done.total_ms,
    }))
}
