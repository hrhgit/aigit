//! 统一的换下层规划与执行：`cow follow`、`cow swap` 与 `cow connect` 追赶共用这一条路（C6 / C8）。
//!
//! - 构建并持住新旧下层共享锁直至换下层完成（S2 / S3）；
//! - 统一执行双次 `git check-ignore --no-index -z --stdin` 拦截 `git add -f` 文件与上层被忽略占位，
//!   且两次调用遇非 0/非 1 退出码均报错传播（C6 不一致第 2 条、C8 不一致第 4 条）。

use aigit_plugin_kit::git;
use aigit_readfs::config::{RepoCtx, read_layer_tree_gitdir};
use aigit_readfs::{Error, Result, identity, lower};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 按提交号换下层的统一输入（`cow follow` 与 `cow connect` 追赶共用）。
pub(crate) struct CommitSwap<'a> {
    pub ctx: &'a RepoCtx,
    pub workdir: &'a Path,
    pub layer: &'a Path,
    pub store: &'a Path,
    pub old_main: &'a str,
    pub new_main: &'a str,
    /// `Some` 来自 `cow follow` 标准输入 `told["paths"]`；`None` 表示把 `old_main..new_main` 全部视作 `must_update`。
    pub told_paths: Option<&'a [String]>,
}

/// 按提交号换下层的产出。
pub(crate) struct CommitSwapDone {
    pub value: Value,
    pub built: lower::Built,
    pub total_paths: usize,
}

/// 单一换下层执行计划（含可选 git 工作树 `check-ignore` 拦截）。
struct SwapExecPlan<'a> {
    layer: &'a Path,
    new_lower: &'a Path,
    old_lower: Option<&'a Path>,
    must_update: &'a [PathBuf],
    rebase_only: &'a [PathBuf],
    online_only: bool,
    git_check: Option<GitIgnoreCtx<'a>>,
}

struct GitIgnoreCtx<'a> {
    workdir: &'a Path,
    git_dir: &'a Path,
}

/// 按提交号规划并在线换下层：`cow follow` 与 `cow connect` 追赶共用。
pub(crate) fn swap_to_commit(ask: &CommitSwap) -> Result<CommitSwapDone> {
    let repo = &ask.ctx.common_dir;
    let current = aigit_readfs::read_lower(ask.layer)?;
    let current_commit = current
        .as_ref()
        .and_then(|cur| lower::commit_in_store(cur, ask.store));
    let from = current_commit
        .clone()
        .unwrap_or_else(|| ask.old_main.to_string());

    let held_new = lower::build_held_resolved(repo, ask.store, ask.new_main, Some(&from))?;
    let resolved_old = if lower::is_commit_hex(ask.old_main) {
        ask.old_main.to_string()
    } else {
        lower::resolve(repo, ask.old_main)?
    };
    let (old_path, _old_guard) = match &current_commit {
        Some(c) if *c == resolved_old => (current.clone(), None),
        _ => {
            let held_old = lower::build_held_resolved(repo, ask.store, &resolved_old, Some(&from))?;
            (Some(held_old.built.lower), Some(held_old._lock))
        }
    };

    let diff_from_new = match held_new.diff_from {
        Some(paths) => paths,
        None if from == held_new.built.commit => Vec::new(),
        None => lower::diff_paths_raw(repo, &from, &held_new.built.commit)?,
    };
    let diff_old_new = if from == resolved_old {
        diff_from_new.clone()
    } else if resolved_old == held_new.built.commit {
        Vec::new()
    } else {
        lower::diff_paths_raw(repo, &resolved_old, &held_new.built.commit)?
    };
    let (must_update, rebase_only) =
        partition_follow_paths(ask.told_paths, &diff_old_new, &diff_from_new);

    let total_paths = must_update.len() + rebase_only.len();
    let value = execute_planned_swap(&SwapExecPlan {
        layer: ask.layer,
        new_lower: &held_new.built.lower,
        old_lower: old_path.as_deref(),
        must_update: &must_update,
        rebase_only: &rebase_only,
        online_only: true,
        git_check: Some(GitIgnoreCtx {
            workdir: ask.workdir,
            git_dir: &ask.ctx.git_dir,
        }),
    })?;
    drop(_old_guard);
    drop(held_new._lock);
    Ok(CommitSwapDone {
        value,
        built: held_new.built,
        total_paths,
    })
}

/// `cow swap` 入口：共用同一套 `execute_planned_swap`（若层关联着 git 工作树，同样执行 `check-ignore` 拦截）。
pub(crate) fn swap_manual(
    layer: &Path,
    new_lower: &Path,
    old: Option<&Path>,
    paths: &[PathBuf],
) -> Result<Value> {
    let recorded_old = if old.is_none() {
        aigit_readfs::read_lower(layer)?
    } else {
        None
    };
    let effective_old = old.or(recorded_old.as_deref());
    let wt_gitdir = read_layer_tree_gitdir(layer, None);
    let home = wt_gitdir
        .as_ref()
        .and_then(|_| identity::home_mountpoint(layer));
    let workdir_for_check = home
        .as_deref()
        .filter(|wd| wd.join(".git").exists())
        .or(effective_old)
        .unwrap_or(new_lower);
    let git_check = wt_gitdir.as_deref().map(|git_dir| GitIgnoreCtx {
        workdir: workdir_for_check,
        git_dir,
    });
    execute_planned_swap(&SwapExecPlan {
        layer,
        new_lower,
        old_lower: old,
        must_update: paths,
        rebase_only: &[],
        online_only: false,
        git_check,
    })
}

fn execute_planned_swap(plan: &SwapExecPlan) -> Result<Value> {
    if let Some(git_ctx) = &plan.git_check {
        let recorded_old = if plan.old_lower.is_none() {
            aigit_readfs::read_lower(plan.layer)?
        } else {
            None
        };
        let effective_old = plan.old_lower.or(recorded_old.as_deref());
        check_ignored_blockers(
            git_ctx,
            plan.layer,
            effective_old,
            plan.new_lower,
            plan.must_update,
        )?;
    }
    aigit_readfs::swap_with_rebase(
        plan.layer,
        plan.new_lower,
        plan.old_lower,
        plan.must_update,
        plan.rebase_only,
        plan.online_only,
    )
}

fn partition_follow_paths(
    told_paths: Option<&[String]>,
    diff_old_new: &[PathBuf],
    diff_from_new: &[PathBuf],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let told_set: Option<HashSet<&str>> =
        told_paths.map(|arr| arr.iter().map(String::as_str).collect());
    let mut must_update = Vec::new();
    let mut must_set = HashSet::new();
    let mut rebase_only = Vec::new();
    let mut rebase_set = HashSet::new();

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

fn run_check_ignore(
    cwd: &Path,
    git_dir: &Path,
    work_tree: &Path,
    paths: &[&PathBuf],
) -> Result<Vec<String>> {
    let mut stdin_bytes = Vec::new();
    for rel in paths {
        stdin_bytes.extend(aigit_readfs::path_bytes(rel));
        stdin_bytes.push(0);
    }
    let out = git::output(
        git::command(cwd)
            .arg(format!("--git-dir={}", git_dir.display()))
            .arg(format!("--work-tree={}", work_tree.display()))
            .args(["check-ignore", "--no-index", "-z", "--stdin"]),
        Some(&stdin_bytes),
    )?;
    match out.code {
        0 => Ok(out.records()),
        1 => Ok(Vec::new()),
        _ => Err(Error::new(
            "git",
            format!("git check-ignore 失败：{}", out.stderr.trim()),
        )),
    }
}

fn check_ignored_blockers(
    git_ctx: &GitIgnoreCtx,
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
    let ignored_in_new = run_check_ignore(new_lower, git_ctx.git_dir, new_lower, &added)?;
    if !ignored_in_new.is_empty() {
        return Err(Error::new(
            "conflict",
            format!(
                "新主干新增了命中 .gitignore 的强制跟踪文件（{}），当前内核 settle 无法自动并入，未换下层（请运行 aigit sync）",
                ignored_in_new.join("、")
            ),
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
    let ignored_blocking =
        run_check_ignore(git_ctx.workdir, git_ctx.git_dir, git_ctx.workdir, &blocking)?;
    if !ignored_blocking.is_empty() {
        return Err(Error::new(
            "conflict",
            format!(
                "上层已有被忽略文件挡在主干新增路径上（{}），未换下层",
                ignored_blocking.join("、")
            ),
        ));
    }
    Ok(())
}
