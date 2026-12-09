//! 建写时复制工作树的唯一路径：`cow connect` 与 `cow init` 共用（M8、S19、S20、M10、M12、M15、M16）。
//!
//! 规则：
//! - 建目录只走一条路：共享一次 `RepoCtx`、前置校验、信号屏蔽与中断检查、统一 `Rollback`、
//!   `git worktree add --lock` 一次原子加锁、零子进程原子写 `<wt_gitdir>/config.worktree`；
//! - `aigit.followCommand` 固定写 `"aigit readfs cow follow"`，工作树配置只写 `aigit-readfs.layer`、
//!   `aigit-readfs.layerId`（仅在显式传 `--store` 时另记 `aigit-readfs.store`）；
//! - 追赶主干走统一的 `cli::swap::swap_to_commit`（含 `check-ignore` 拦截与错误传播，S20 / C8）。

use crate::cli::canon;
pub(crate) use crate::cli::setup_io::{SetupFailure, emit_setup_failure};
use crate::cli::setup_io::{
    attach_log_on_err, check_custom_layer_unused, check_interrupted, run_aigit_sync_interruptible,
    run_git_interruptible, run_git_quiet, spawn_mount_daemon,
};
use crate::cli::swap::{CommitSwap, swap_to_commit};
use aigit_readfs::config::{
    FOLLOW_COMMAND_VALUE, RepoCtx, resolve_gitdir_pointer, write_worktree_config,
};
use aigit_readfs::teardown::{How, Target, teardown};
use aigit_readfs::timeouts::{ROLLBACK_KILL_WAIT, ROLLBACK_STOP_WAIT};
use aigit_readfs::{Error, Mount, Result, identity, lower, signal, slots};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// 建写时复制工作树的模式：取代原来的 `keep_mounted`/`enlist` 双布尔组合（C6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupMode {
    /// `cow init`：建工作树并刷新 git 索引后即卸载。
    Init,
    /// `cow connect`：起后台 `cow mount` 守护，刷新索引后调 `aigit sync` 认领并追赶主干。
    Connect,
}

/// 建写时复制工作树的统一输入。
pub(crate) struct SetupWorktree<'a> {
    pub ctx: &'a RepoCtx,
    /// `Some(path)`：挂到指定目录；`None`：用层目录对应的默认槽位（`cow init` 无 `--mountpoint`）。
    pub target: Option<&'a Path>,
    pub branch: &'a str,
    pub store: Option<&'a Path>,
    /// `None`：默认 `<wt_gitdir>/aigit-cow`（`cow connect`）；`Some`：显式层目录。
    pub layer: Option<&'a Path>,
    /// 已解析好的完整提交号。
    pub commit: &'a str,
    pub mode: SetupMode,
}

/// 统一建目录的产出。
pub(crate) struct SetupDone {
    pub path: PathBuf,
    pub branch: String,
    pub commit: String,
    pub layer: PathBuf,
    pub layer_id: String,
    pub lower: PathBuf,
    pub store: PathBuf,
    pub pid: Option<u32>,
    pub follow_command: String,
    pub lower_ms: f64,
    pub mount_ms: Option<Value>,
    pub index_ms: f64,
    pub sync_ms: Option<f64>,
    pub total_ms: f64,
}

/// 建写时复制工作树中途失败或被信号打断时的唯一回滚守卫（S19、M10、M15）。
struct Rollback {
    repo: PathBuf,
    workdir: Option<PathBuf>,
    gitdir: Option<PathBuf>,
    branch: Option<String>,
    /// 后台守护挂载所用的层（在 `spawn_mount_daemon` 前即登记，确保握手失败也能清理）。
    daemon_layer: Option<PathBuf>,
    /// 若用了自定义 `--layer`，记录其路径及建前是否已存在，回滚时清干净。
    custom_layer: Option<(PathBuf, bool)>,
    upper_git: Option<PathBuf>,
    preexisted_target: bool,
    armed: bool,
}

impl Rollback {
    fn new(repo: &Path, preexisted_target: bool) -> Self {
        Self {
            repo: repo.to_path_buf(),
            workdir: None,
            gitdir: None,
            branch: None,
            daemon_layer: None,
            custom_layer: None,
            upper_git: None,
            preexisted_target,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    /// 停掉已起的后台守护并确认卸载完成（走统一 `teardown`）；若仍挂着或仍被锁着返回 `false`，中止删底层（S19 / C2）。
    fn stop_daemon_safely(&self, layer: &Path) -> bool {
        let polite = teardown(
            Target::Layer {
                layer,
                mountpoint: self.workdir.as_deref(),
                expected_layer_id: None,
                wait_timeout: ROLLBACK_STOP_WAIT,
            },
            How::Polite,
        );
        if polite.is_ok() {
            return true;
        }
        let lazy = teardown(
            Target::Layer {
                layer,
                mountpoint: self.workdir.as_deref(),
                expected_layer_id: None,
                wait_timeout: ROLLBACK_KILL_WAIT,
            },
            How::Lazy,
        );
        if lazy.is_ok() {
            return true;
        }
        let still_mounted = self
            .workdir
            .as_deref()
            .is_some_and(|mp| aigit_readfs::is_mounted_path(mp).unwrap_or(true));
        let still_locked = aigit_readfs::is_layer_locked(layer).unwrap_or(true);
        !still_mounted && !still_locked
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(layer) = &self.daemon_layer
            && !self.stop_daemon_safely(layer)
        {
            eprintln!(
                "aigit-readfs：回滚卸载 {} 超时，挂载或层锁仍在，已中止删除底层目录以避免破坏活挂载",
                self.workdir.as_deref().unwrap_or(layer).display()
            );
            return;
        }
        if let Some(upper_git) = &self.upper_git {
            let _ = std::fs::remove_file(upper_git);
        }
        if let Some(wd) = &self.workdir {
            let wd_s = wd.display().to_string();
            let _ = run_git_quiet(&self.repo, &["worktree", "unlock", &wd_s]);
            let _ = run_git_quiet(&self.repo, &["worktree", "remove", "--force", &wd_s]);
        }
        if let Some(gd) = &self.gitdir {
            let _ = std::fs::remove_dir_all(gd);
            let _ = run_git_quiet(&self.repo, &["worktree", "prune"]);
        }
        if let Some((custom, preexisted)) = &self.custom_layer {
            clean_custom_layer_dir(custom, *preexisted);
        }
        if let Some(branch) = &self.branch {
            let _ = run_git_quiet(&self.repo, &["branch", "-D", branch]);
        }
        if !self.preexisted_target
            && let Some(wd) = &self.workdir
        {
            let _ = std::fs::remove_dir(wd);
        }
    }
}

fn clean_custom_layer_dir(custom: &Path, preexisted: bool) {
    if !preexisted {
        let _ = std::fs::remove_dir_all(custom);
        return;
    }
    if let Ok(entries) = std::fs::read_dir(custom) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// 把工作树里的 `.git` 文件挪进上层（支持跨文件系统与 `worktree.useRelativePaths`，M16）。
fn move_dot_git(from: &Path, to: &Path) -> Result<PathBuf> {
    let text = std::fs::read_to_string(from)
        .map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    aigit_plugin_kit::fsutil::write_atomic(to, text.as_bytes(), true, true)
        .map_err(|e| Error::new("io", format!("{}：{e}", to.display())))?;
    std::fs::remove_file(from).map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    let base = from.parent().unwrap_or_else(|| Path::new("."));
    Ok(resolve_gitdir_pointer(base, &text))
}

fn configure_worktree(
    ctx: &RepoCtx,
    gitdir: &Path,
    layer: &Path,
    layer_id: &str,
    explicit_store: Option<&Path>,
) -> std::result::Result<String, SetupFailure> {
    // 仅在仓库尚未开启 `extensions.worktreeConfig` 时写一次，避免每次建目录多起一个 git 进程（C6）。
    if !ctx.config.worktree_config_enabled {
        run_git_interruptible(
            &ctx.common_dir,
            &["config", "extensions.worktreeConfig", "true"],
        )?;
    }
    write_worktree_config(gitdir, ctx.is_bare, layer, layer_id, explicit_store)?;
    Ok(FOLLOW_COMMAND_VALUE.to_string())
}

fn enlist_and_catch_up(
    ctx: &RepoCtx,
    wt_gitdir: &Path,
    workdir: &Path,
    layer: &Path,
    store: &Path,
    built_commit: &str,
    built_lower: &Path,
) -> std::result::Result<(String, PathBuf, f64), SetupFailure> {
    let (said, sync_ms) = run_aigit_sync_interruptible(workdir)?;
    check_interrupted()?;
    // 若建目录间隙主干前进，走统一的 `swap_to_commit`（含 `check-ignore` 拦截与严格错误传播，S20 / C8）。
    if let Some(new_base) = said["base"].as_str()
        && !new_base.is_empty()
        && new_base != built_commit
    {
        let mut wt_ctx = ctx.clone();
        wt_ctx.git_dir = wt_gitdir.to_path_buf();
        let done = swap_to_commit(&CommitSwap {
            ctx: &wt_ctx,
            workdir,
            layer,
            store,
            old_main: built_commit,
            new_main: new_base,
            told_paths: None,
        })?;
        return Ok((done.built.commit, done.built.lower, sync_ms));
    }
    Ok((built_commit.to_string(), built_lower.to_path_buf(), sync_ms))
}

struct PreparedWorktree {
    workdir: PathBuf,
    gitdir: PathBuf,
    layer: PathBuf,
    layer_id: String,
    store: PathBuf,
    follow_command: String,
    lower_ms: f64,
    held_built: lower::HeldBuild,
}

fn prepare_worktree_and_layer(
    ask: &SetupWorktree,
    rollback: &mut Rollback,
    target_abs: &Path,
    custom_layer_preexisted: Option<bool>,
) -> std::result::Result<PreparedWorktree, SetupFailure> {
    let store_raw = ask.ctx.resolve_store(ask.store)?;
    std::fs::create_dir_all(&store_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", store_raw.display())))?;
    let store = canon(&store_raw)?;

    check_interrupted()?;
    let lower_start = Instant::now();
    // 若目标下层已经在库里，直接跳过 `pick_from`（省去多余的 `git rev-parse commit^`）。
    let from = if lower::path_in(&store, ask.commit).is_dir() {
        None
    } else {
        lower::pick_from(&ask.ctx.common_dir, &store, ask.commit)
    };
    let held_built =
        lower::build_held_resolved(&ask.ctx.common_dir, &store, ask.commit, from.as_deref())?;
    let lower_ms = lower_start.elapsed().as_secs_f64() * 1000.0;

    let target_text = target_abs.display().to_string();
    // 原子加锁建工作树（单次 `git worktree add --lock`，省去单独 `git worktree lock` 子进程）。
    run_git_interruptible(
        &ask.ctx.common_dir,
        &[
            "worktree",
            "add",
            "-q",
            "--no-checkout",
            "--lock",
            "--reason",
            "aigit-readfs cow：挂上才有文件",
            "-b",
            ask.branch,
            &target_text,
            &held_built.built.commit,
        ],
    )?;
    let workdir = canon(target_abs)?;
    rollback.workdir = Some(workdir.clone());
    rollback.branch = Some(ask.branch.to_string());

    let dot_git = workdir.join(".git");
    let raw_gitdir = std::fs::read_to_string(&dot_git)
        .map_err(|e| Error::new("io", format!("{}：{e}", dot_git.display())))?;
    let gitdir_path = resolve_gitdir_pointer(&workdir, &raw_gitdir);
    rollback.gitdir = Some(gitdir_path.clone());

    let layer_raw = match ask.layer {
        Some(l) => l.to_path_buf(),
        None => gitdir_path.join("aigit-cow"),
    };
    std::fs::create_dir_all(&layer_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", layer_raw.display())))?;
    let layer = canon(&layer_raw)?;
    if let Some(preexisted) = custom_layer_preexisted {
        rollback.custom_layer = Some((layer.clone(), preexisted));
    }
    let layer_id = identity::ensure_layer_id(&layer)?;

    let upper_git = layer.join("tree").join(".git");
    let _ = move_dot_git(&dot_git, &upper_git)?;
    rollback.upper_git = Some(upper_git);

    let explicit_store = ask.store.is_some().then_some(store.as_path());
    let follow_command =
        configure_worktree(ask.ctx, &gitdir_path, &layer, &layer_id, explicit_store)?;
    Ok(PreparedWorktree {
        workdir,
        gitdir: gitdir_path,
        layer,
        layer_id,
        store,
        follow_command,
        lower_ms,
        held_built,
    })
}

/// 建写时复制工作树的唯一入口（`cow connect` 与 `cow init` 共用）。
pub(crate) fn setup_cow_worktree(
    ask: &SetupWorktree,
) -> std::result::Result<SetupDone, SetupFailure> {
    let start = Instant::now();
    aigit_readfs::check()?;
    let _ = signal::block_stop();
    check_interrupted()?;

    let custom_layer_preexisted = match ask.layer {
        Some(l) => Some(check_custom_layer_unused(l)?),
        None => None,
    };

    let cwd = std::env::current_dir().map_err(|e| Error::new("io", format!("当前目录：{e}")))?;
    let target_abs = match ask.target {
        Some(p) => std::path::absolute(cwd.join(p))
            .map_err(|e| Error::new("io", format!("{}：{e}", p.display())))?,
        None => {
            let l = ask
                .layer
                .ok_or_else(|| Error::new("usage", "未指定挂载点时必须提供 --layer"))?;
            aigit_readfs::cow_mountpoint(&cwd.join(l))?
        }
    };
    let (_, preexisted_target) = slots::preflight_mountpoint(&target_abs, None)?;
    let mut rollback = Rollback::new(&ask.ctx.common_dir, preexisted_target);
    let prep =
        prepare_worktree_and_layer(ask, &mut rollback, &target_abs, custom_layer_preexisted)?;
    match ask.mode {
        SetupMode::Connect => finish_connect_setup(ask, prep, &mut rollback, start),
        SetupMode::Init => finish_init_setup(ask, prep, &mut rollback, start),
    }
}

fn finish_connect_setup(
    ask: &SetupWorktree,
    prep: PreparedWorktree,
    rollback: &mut Rollback,
    start: Instant,
) -> std::result::Result<SetupDone, SetupFailure> {
    let built = prep.held_built.built;
    rollback.daemon_layer = Some(prep.layer.clone());
    let (pid, ready) = spawn_mount_daemon(
        &built.lower,
        &prep.layer,
        &prep.workdir,
        &ask.ctx.common_dir,
    )?;
    drop(prep.held_built._lock);

    let index_start = Instant::now();
    run_git_interruptible(&prep.workdir, &["reset", "-q"])
        .map_err(|f| attach_log_on_err(f, &prep.layer))?;
    let index_ms = index_start.elapsed().as_secs_f64() * 1000.0;

    let (final_commit, final_lower, sync_ms) = enlist_and_catch_up(
        ask.ctx,
        &prep.gitdir,
        &prep.workdir,
        &prep.layer,
        &prep.store,
        &built.commit,
        &built.lower,
    )
    .map_err(|f| attach_log_on_err(f, &prep.layer))?;

    rollback.disarm();
    Ok(SetupDone {
        path: prep.workdir,
        branch: ask.branch.to_string(),
        commit: final_commit,
        layer: prep.layer,
        layer_id: prep.layer_id,
        lower: final_lower,
        store: prep.store,
        pid: Some(pid),
        follow_command: prep.follow_command,
        lower_ms: prep.lower_ms,
        mount_ms: Some(ready["mount_ms"].clone()),
        index_ms,
        sync_ms: Some(sync_ms),
        total_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

fn finish_init_setup(
    ask: &SetupWorktree,
    prep: PreparedWorktree,
    rollback: &mut Rollback,
    start: Instant,
) -> std::result::Result<SetupDone, SetupFailure> {
    let built = prep.held_built.built;
    let mount = match ask.target {
        Some(_) => Mount::cow_at(&built.lower, &prep.layer, &prep.workdir)?,
        None => Mount::cow(&built.lower, &prep.layer)?,
    };
    drop(prep.held_built._lock);
    let index_start = Instant::now();
    let reset_res = run_git_interruptible(mount.mountpoint(), &["reset", "-q"]);
    let index_ms = index_start.elapsed().as_secs_f64() * 1000.0;
    let unmount_res = mount.unmount();
    reset_res?;
    unmount_res?;
    rollback.disarm();
    Ok(SetupDone {
        path: prep.workdir,
        branch: ask.branch.to_string(),
        commit: built.commit,
        layer: prep.layer,
        layer_id: prep.layer_id,
        lower: built.lower,
        store: prep.store,
        pid: None,
        follow_command: prep.follow_command,
        lower_ms: prep.lower_ms,
        mount_ms: None,
        index_ms,
        sync_ms: None,
        total_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}
