//! `aigit-readfs cow lower|swap|follow|prune|init`：按提交建下层、换下层、替 aigit 跟主干、
//! 清理旧下层、以及底层建工作树入口（`docs/plus/cow/follow.md`）。

use crate::cli_setup::{SetupFailure, SetupWorktree, emit_setup_failure, setup_cow_worktree};
use crate::fail;
use aigit_plugin_kit::git;
use aigit_readfs::config::{RepoCtx, resolve_store};
use aigit_readfs::{Error, Result, lower};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn ok_or_fail(done: Result<Value>) -> i32 {
    match done {
        Ok(value) => {
            aigit_plugin_kit::out::line(value);
            0
        }
        Err(e) => fail(&e, None),
    }
}

fn canon(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|e| Error::new("io", format!("{}：{e}", path.display())))
}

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

/// `cow swap`：换下层。
pub fn swap(layer: &Path, to: &Path, old: Option<&Path>, paths: &[PathBuf]) -> i32 {
    ok_or_fail(aigit_readfs::swap(layer, to, old, paths))
}

/// `cow follow`：配成 `aigit.followCommand` 用（`--store` 可省略，默认从工作目录配置解析）。
pub fn follow(layer: &Path, store: Option<&Path>) -> i32 {
    ok_or_fail(follow_inner(layer, store))
}

fn follow_inner(layer: &Path, store: Option<&Path>) -> Result<Value> {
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
    let layer = canon(layer)?;
    let ctx = match git_dir.as_deref() {
        Some(gd) => RepoCtx::from_gitdir(gd)?,
        None => RepoCtx::discover(&repo)?,
    };
    let store_raw = ctx.resolve_store(store)?;
    std::fs::create_dir_all(&store_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", store_raw.display())))?;
    let store = canon(&store_raw)?;
    // 现在挂的下层是库里哪个提交的：统一用 `commit_in_store` 规范化并校验提交号（C4）。
    let current = aigit_readfs::read_lower(&layer)?;
    let current_commit = current
        .as_ref()
        .and_then(|cur| lower::commit_in_store(cur, &store));
    let from = current_commit.clone().unwrap_or_else(|| old_main.clone());
    // 持住新旧两个下层的共享锁直至 `swap_online_with_rebase` 接手，消除无锁空窗（S2/S3）。
    let held_new = lower::build_held_resolved(&repo, &store, &new_main, Some(&from))?;
    let resolved_old = if lower::is_commit_hex(&old_main) {
        old_main.clone()
    } else {
        lower::resolve(&repo, &old_main)?
    };
    let (old_path, _old_guard) = match &current_commit {
        Some(c) if *c == resolved_old => (current.clone(), None),
        _ => {
            let held_old = lower::build_held_resolved(&repo, &store, &resolved_old, Some(&from))?;
            (Some(held_old.built.lower), Some(held_old._lock))
        }
    };

    let diff_from_new = match held_new.diff_from {
        Some(paths) => paths,
        None if from == held_new.built.commit => Vec::new(),
        None => lower::diff_paths_raw(&repo, &from, &held_new.built.commit)?,
    };
    let diff_old_new = if from == resolved_old {
        diff_from_new.clone()
    } else if resolved_old == held_new.built.commit {
        Vec::new()
    } else {
        lower::diff_paths_raw(&repo, &resolved_old, &held_new.built.commit)?
    };
    let (must_update, rebase_only) = partition_follow_paths(&told, &diff_old_new, &diff_from_new);

    check_ignored_follow_blockers(
        &repo,
        git_dir.as_deref().unwrap_or(&ctx.git_dir),
        &layer,
        old_path.as_deref(),
        &held_new.built.lower,
        &must_update,
    )?;

    let total_paths = must_update.len() + rebase_only.len();
    let mut value = aigit_readfs::swap_online_with_rebase(
        &layer,
        &held_new.built.lower,
        old_path.as_deref(),
        &must_update,
        &rebase_only,
    )?;
    drop(_old_guard);
    drop(held_new._lock);
    match lower::spawn_auto_prune_if_needed(&ctx, &store) {
        Ok(true) => {
            value["prune_started"] = json!(true);
        }
        Ok(false) => {}
        Err(e) => eprintln!(
            "aigit-readfs：触发后台清理旧下层未完成（不影响跟主干）：{}",
            e.message
        ),
    }
    value["built"] = json!(held_new.built);
    value["paths"] = json!(total_paths);
    value["follow_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
    Ok(value)
}

fn partition_follow_paths(
    told: &Value,
    diff_old_new: &[PathBuf],
    diff_from_new: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let told_set: Option<std::collections::HashSet<&str>> = told["paths"].as_array().map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .collect::<std::collections::HashSet<_>>()
    });
    let mut must_update = Vec::new();
    let mut must_set = std::collections::HashSet::new();
    let mut rebase_only = Vec::new();
    let mut rebase_set = std::collections::HashSet::new();

    for p in diff_old_new {
        let in_told = match &told_set {
            Some(set) => set.contains(p.to_string_lossy().as_ref()),
            None => true,
        };
        if in_told {
            if must_set.insert(p.clone()) {
                must_update.push(p.clone());
            }
        } else if rebase_set.insert(p.clone()) {
            rebase_only.push(p.clone());
        }
    }
    for p in diff_from_new {
        if !must_set.contains(p) && rebase_set.insert(p.clone()) {
            rebase_only.push(p.clone());
        }
    }
    (must_update, rebase_only)
}

fn check_ignored_follow_blockers(
    workdir: &Path,
    git_dir: &Path,
    layer: &Path,
    old_lower: Option<&Path>,
    new_lower: &Path,
    must_update: &[PathBuf],
) -> Result<()> {
    let added: Vec<&PathBuf> = must_update
        .iter()
        .filter(|rel| {
            let in_old = old_lower.is_some_and(|o| o.join(rel).symlink_metadata().is_ok());
            let in_new = new_lower.join(rel).symlink_metadata().is_ok();
            !in_old && in_new
        })
        .collect();
    if added.is_empty() {
        return Ok(());
    }
    let mut stdin_bytes = Vec::new();
    for rel in &added {
        stdin_bytes.extend(aigit_readfs::path_bytes(rel));
        stdin_bytes.push(0);
    }
    let out = git::output(
        git::command(workdir)
            .arg(format!("--git-dir={}", git_dir.display()))
            .arg(format!("--work-tree={}", new_lower.display()))
            .args(["check-ignore", "--no-index", "-z", "--stdin"]),
        Some(&stdin_bytes),
    )?;
    if out.code == 0 {
        let ignored = out.records();
        if !ignored.is_empty() {
            return Err(Error::new(
                "conflict",
                format!(
                    "新主干新增了命中 .gitignore 的强制跟踪文件（{}），当前内核 settle 无法自动并入，未换下层（请运行 aigit sync）",
                    ignored.join("、")
                ),
            ));
        }
    } else if out.code != 1 {
        return Err(Error::new(
            "git",
            format!("git check-ignore 失败：{}", out.stderr.trim()),
        ));
    }

    let upper_tree = layer.join("tree");
    let blocking: Vec<&PathBuf> = added
        .into_iter()
        .filter(|rel| upper_tree.join(rel).symlink_metadata().is_ok())
        .collect();
    if blocking.is_empty() {
        return Ok(());
    }
    let mut block_bytes = Vec::new();
    for rel in &blocking {
        block_bytes.extend(aigit_readfs::path_bytes(rel));
        block_bytes.push(0);
    }
    let out = git::output(
        git::command(workdir).args(["check-ignore", "--no-index", "-z", "--stdin"]),
        Some(&block_bytes),
    )?;
    if out.code == 0 {
        let ignored = out.records();
        if !ignored.is_empty() {
            return Err(Error::new(
                "conflict",
                format!(
                    "上层已有被忽略文件挡在主干新增路径上（{}），未换下层",
                    ignored.join("、")
                ),
            ));
        }
    }
    Ok(())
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

/// `cow prune`：清理下层库里不再使用且已过宽限期的旧下层。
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
        let store = resolve_store(repo_dir, ask.store)?;
        return match lower::prune_auto(repo_dir, &store)? {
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

    let (store, repo_dir_opt) = if ask.no_repo {
        let Some(store) = ask.store else {
            return Err(Error::new("usage", "使用 --no-repo 时必须同时指定 --store"));
        };
        let resolved = resolve_store(Path::new("."), Some(store))?;
        (resolved, None)
    } else {
        let repo_dir = ask.repo.unwrap_or_else(|| Path::new("."));
        let _g = git::Git::discover(repo_dir, false).map_err(|e| {
            Error::new(
                e.code,
                format!(
                    "{}；无法核对主干与工作树引用，不执行清理（请传 --repo 指定仓库，或对独立下层库显式传 --no-repo）",
                    e.message
                ),
            )
        })?;
        let store = resolve_store(repo_dir, ask.store)?;
        (store, Some(repo_dir.to_path_buf()))
    };

    let expire = match ask.expire {
        Some(text) => lower::parse_expire(text)?,
        None => match &repo_dir_opt {
            Some(dir) => lower::read_prune_config_in(dir)?.expire,
            None => std::time::Duration::from_secs(lower::DEFAULT_EXPIRE_SECS),
        },
    };
    let report = lower::prune(&lower::PruneOptions {
        store,
        repo: repo_dir_opt,
        expire,
        extra_layers: ask.layers.to_vec(),
        dry_run: ask.dry_run,
    })?;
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

pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// 把工作树里的 `.git` 文件挪进上层（支持跨文件系统与 `worktree.useRelativePaths`，M16）。
/// 返回解析后的工作树 git 目录绝对路径。
pub(crate) fn move_dot_git(from: &Path, to: &Path) -> Result<PathBuf> {
    let text = std::fs::read_to_string(from)
        .map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    aigit_plugin_kit::fsutil::write_atomic(to, text.as_bytes(), true, true)
        .map_err(|e| Error::new("io", format!("{}：{e}", to.display())))?;
    std::fs::remove_file(from).map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    let base = from.parent().unwrap_or_else(|| Path::new("."));
    Ok(aigit_readfs::config::resolve_gitdir_pointer(base, &text))
}

fn init_inner(ask: &Init) -> std::result::Result<Value, SetupFailure> {
    let commit = lower::resolve(ask.repo, ask.commit)?;
    let done = setup_cow_worktree(&SetupWorktree {
        repo: ask.repo,
        target: ask.mountpoint,
        branch: ask.branch,
        store: ask.store,
        layer: Some(ask.layer),
        commit: &commit,
        keep_mounted: false,
        enlist: false,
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
