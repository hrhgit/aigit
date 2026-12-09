//! `aigit-readfs cow connect` 与 `cow unmount`：一条命令建好能用的写时复制工作目录，
//! 和按工作目录路径查找层、卸载（`docs/plus/cow/`）。

use crate::cli_follow::{move_dot_git, sh_quote};
use crate::fail;
use aigit_plugin_kit::{aigit, center, git};
use aigit_readfs::{Error, Result, lower, signal};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
        Err(e) => fail(&e, None),
    }
}

/// 停下并卸载挂着 `path` 或 `layer` 的 `cow mount` 守护进程。
pub fn unmount(repo: &Path, path: Option<&Path>, layer: Option<&Path>) -> i32 {
    match unmount_inner(repo, path, layer) {
        Ok(v) => {
            aigit_plugin_kit::out::line(v);
            0
        }
        Err(e) => fail(&e, None),
    }
}

/// 找默认的下层库：优先 `--store`，其次 git 配置 `aigit.cowStore`，默认 `<data_dir>/cow/lowers`。
pub(crate) fn resolve_store(repo: &Path, explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(store) = explicit {
        return Ok(store.to_path_buf());
    }
    let g = git::Git::discover(repo, false)?;
    if let Some(configured) = g.config("aigit.cowStore")? {
        let trimmed = configured.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return Ok(p);
            }
            let base = g.common_dir.parent().unwrap_or(&g.common_dir);
            return Ok(base.join(p));
        }
    }
    Ok(g.data_dir.join("cow").join("lowers"))
}

/// 按 `--layer`、工作目录配置 `aigit.cowLayer` 或仓库工作树元数据找层目录。
pub(crate) fn resolve_layer(
    repo: &Path,
    path: Option<&Path>,
    layer: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(layer) = layer {
        return canon(layer);
    }
    let target = path.unwrap_or_else(|| Path::new("."));
    if let Some(found) = layer_from_mounted_workdir(target)? {
        return Ok(found);
    }
    if let Some(found) = layer_from_repo_worktrees(repo, target)? {
        return Ok(found);
    }
    Err(Error::new(
        "usage",
        format!(
            "找不到 {} 对应的写时复制层目录（请传 --layer，或在写时复制工作目录里运行）",
            target.display()
        ),
    ))
}

fn layer_from_mounted_workdir(dir: &Path) -> Result<Option<PathBuf>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let out = git::output(
        git::command(dir).args(["config", "--get", "aigit.cowLayer"]),
        None,
    )?;
    if out.code == 0 {
        let text = out.text();
        if !text.is_empty() {
            return Ok(Some(PathBuf::from(text)));
        }
    }
    Ok(None)
}

fn layer_from_repo_worktrees(repo: &Path, target: &Path) -> Result<Option<PathBuf>> {
    let abs = std::path::absolute(target)
        .map_err(|e| Error::new("io", format!("{}：{e}", target.display())))?;
    let target_canon = std::fs::canonicalize(&abs).unwrap_or(abs);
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
        let dot_git = PathBuf::from(gitdir_text.trim());
        let Some(wt_dir) = dot_git.parent() else {
            continue;
        };
        let wt_canon = std::fs::canonicalize(wt_dir).unwrap_or_else(|_| wt_dir.to_path_buf());
        if wt_canon != target_canon {
            continue;
        }
        let gd = format!("--git-dir={}", wt_gitdir.display());
        let out = git::output(
            git::command(&g.common_dir).args([
                &gd,
                "config",
                "--worktree",
                "--get",
                "aigit.cowLayer",
            ]),
            None,
        )?;
        if out.code == 0 {
            let text = out.text();
            if !text.is_empty() {
                return Ok(Some(PathBuf::from(text)));
            }
        }
        let default_layer = wt_gitdir.join("aigit-cow");
        if default_layer.is_dir() {
            return Ok(Some(default_layer));
        }
    }
    Ok(None)
}

fn canon(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|e| Error::new("io", format!("{}：{e}", path.display())))
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = git::output(git::command(cwd).args(args), None)?;
    Ok(out.checked(|| format!("git {}", args.join(" ")))?.text())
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

fn resolve_target_commit(repo: &Path, commit: Option<&str>) -> Result<String> {
    if let Some(commit) = commit {
        return lower::resolve(repo, commit);
    }
    let said = center::request(repo, &json!({"op": "main"}))?;
    said["main"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Error::new("no_main", "中心还没有主干提交，请先 aigit init"))
}

fn check_target_empty(path: &Path) -> Result<bool> {
    let _ = aigit_readfs::clean_mountpoint(path);
    if !path.exists() {
        return Ok(false);
    }
    if !path.is_dir() {
        return Err(Error::new(
            "busy",
            format!("{} 已经存在且不是目录", path.display()),
        ));
    }
    if std::fs::read_dir(path)
        .map_err(|e| Error::new("io", format!("{}：{e}", path.display())))?
        .next()
        .is_some()
    {
        return Err(Error::new(
            "busy",
            format!("目标目录 {} 不是空的", path.display()),
        ));
    }
    Ok(true)
}

/// 建写时复制工作树中途失败时的自动回滚守卫，避免留下半成品工作树或活挂载。
struct Rollback {
    repo: PathBuf,
    workdir: Option<PathBuf>,
    gitdir: Option<PathBuf>,
    branch: Option<String>,
    layer: Option<PathBuf>,
    upper_git: Option<PathBuf>,
    preexisted: bool,
    armed: bool,
}

impl Rollback {
    fn new(repo: &Path, preexisted: bool) -> Self {
        Self {
            repo: repo.to_path_buf(),
            workdir: None,
            gitdir: None,
            branch: None,
            layer: None,
            upper_git: None,
            preexisted,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Rollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(layer) = &self.layer {
            let _ = aigit_readfs::stop_mount(layer);
            let _ = aigit_readfs::wait_unmounted(
                layer,
                self.workdir.as_deref(),
                Duration::from_secs(5),
            );
        }
        if let Some(upper_git) = &self.upper_git {
            let _ = std::fs::remove_file(upper_git);
        }
        if let Some(wd) = &self.workdir {
            let wd_s = wd.display().to_string();
            let _ = run_git(&self.repo, &["worktree", "unlock", &wd_s]);
            let _ = run_git(&self.repo, &["worktree", "remove", "--force", &wd_s]);
        }
        if let Some(gd) = &self.gitdir {
            let _ = std::fs::remove_dir_all(gd);
            let _ = run_git(&self.repo, &["worktree", "prune"]);
        }
        if let Some(branch) = &self.branch {
            let _ = run_git(&self.repo, &["branch", "-D", branch]);
        }
        if !self.preexisted
            && let Some(wd) = &self.workdir
        {
            let _ = std::fs::remove_dir(wd);
        }
    }
}

fn spawn_mount_daemon(lower: &Path, layer: &Path, mountpoint: &Path) -> Result<(u32, Value)> {
    let exe = std::env::current_exe().map_err(|e| Error::new("io", e.to_string()))?;
    let log_path = layer.join("mount.log");
    let log = std::fs::File::create(&log_path)
        .map_err(|e| Error::new("io", format!("{}：{e}", log_path.display())))?;
    let mut cmd = Command::new(&exe);
    cmd.args(["cow", "mount", "--lower"])
        .arg(lower)
        .arg("--layer")
        .arg(layer)
        .arg("--mountpoint")
        .arg(mountpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    for var in git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    signal::prepare_detached(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new("mount", format!("启动后台挂载进程失败：{e}")))?;
    let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| Error::new("mount", format!("读后台挂载进程输出失败：{e}")))?;
    drop(reader);
    if n > 0
        && let Ok(ready) = serde_json::from_str::<Value>(&line)
        && ready["ok"] == true
    {
        let pid = ready["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or_else(|| child.id());
        // 挂载已就绪且已独立会话，不等待其退出。
        return Ok((pid, ready));
    }
    let _ = child.kill();
    let _ = child.wait();
    if let Ok(err_json) = serde_json::from_str::<Value>(&line)
        && let Some(msg) = err_json["message"].as_str()
    {
        let code = match err_json["error"].as_str() {
            Some("busy") => "busy",
            Some("unsupported") => "unsupported",
            Some("usage") => "usage",
            _ => "mount",
        };
        return Err(Error::new(code, msg));
    }
    let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let why = log_text.trim();
    Err(Error::new(
        "mount",
        if why.is_empty() {
            "后台挂载进程提前退出".to_string()
        } else {
            format!("后台挂载失败：{why}")
        },
    ))
}

fn enlist_and_catch_up(
    repo: &Path,
    workdir: &Path,
    layer: &Path,
    store: &Path,
    built_commit: &str,
    built_lower: &Path,
) -> Result<(String, PathBuf, f64)> {
    let sync_start = Instant::now();
    let Some(out) = aigit::run(workdir, &["sync", "--json"], None) else {
        return Err(Error::new("aigit", "没能运行 aigit sync"));
    };
    let sync_ms = sync_start.elapsed().as_secs_f64() * 1000.0;
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if !out.status.success() || said["ok"] == Value::Bool(false) {
        let msg = said["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let err = String::from_utf8_lossy(&out.stderr);
                let err = err.trim();
                if err.is_empty() {
                    "aigit sync 失败".to_string()
                } else {
                    err.to_string()
                }
            });
        return Err(Error::new("aigit", msg));
    }
    // 若建目录的几十毫秒内主干前进了，`aigit sync` 会把新主干写进上层；这里顺手把下层换到新主干
    // 并扔掉那些和主干一样的副本，保持上层干净。
    if let Some(new_base) = said["base"].as_str()
        && !new_base.is_empty()
        && new_base != built_commit
    {
        let next = lower::build(repo, store, new_base, Some(built_commit))?;
        let changed = git::output(
            git::command(repo).args([
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-only",
                built_commit,
                &next.commit,
            ]),
            None,
        )?
        .checked(|| "git diff-tree".to_string())?
        .records();
        let paths: Vec<PathBuf> = changed.into_iter().map(PathBuf::from).collect();
        let _ = aigit_readfs::swap(layer, &next.lower, Some(built_lower), &paths);
        return Ok((next.commit, next.lower, sync_ms));
    }
    Ok((built_commit.to_string(), built_lower.to_path_buf(), sync_ms))
}

fn configure_worktree(
    repo: &Path,
    workdir: &Path,
    gitdir: &str,
    layer: &Path,
    store: &Path,
) -> Result<String> {
    let exe = std::env::current_exe().map_err(|e| Error::new("io", e.to_string()))?;
    let line = format!(
        "{} cow follow --layer {} --store {}",
        sh_quote(&exe.display().to_string()),
        sh_quote(&layer.display().to_string()),
        sh_quote(&store.display().to_string()),
    );
    let gd = format!("--git-dir={gitdir}");
    let layer_text = layer.display().to_string();
    let store_text = store.display().to_string();
    let wd_text = workdir.display().to_string();
    run_git(repo, &["config", "extensions.worktreeConfig", "true"])?;
    run_git(
        repo,
        &[&gd, "config", "--worktree", "aigit.followCommand", &line],
    )?;
    run_git(
        repo,
        &[&gd, "config", "--worktree", "aigit.cowLayer", &layer_text],
    )?;
    run_git(
        repo,
        &[&gd, "config", "--worktree", "aigit.cowStore", &store_text],
    )?;
    run_git(
        repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "aigit-readfs cow：挂上才有文件",
            &wd_text,
        ],
    )?;
    Ok(line)
}

fn connect_inner(ask: &Connect) -> Result<Value> {
    let start = Instant::now();
    aigit_readfs::check()?;
    let cwd = std::env::current_dir().map_err(|e| Error::new("io", format!("当前目录：{e}")))?;
    let target_abs = std::path::absolute(cwd.join(ask.path))
        .map_err(|e| Error::new("io", format!("{}：{e}", ask.path.display())))?;
    let name = validate_name(&target_abs, ask.name)?;
    let branch = format!("aigit/{name}");
    let preexisted = check_target_empty(&target_abs)?;
    if let Some(explicit_layer) = ask.layer
        && explicit_layer.join("tree").join(".git").exists()
    {
        return Err(Error::new(
            "usage",
            format!("层 {} 已经是工作树了", explicit_layer.display()),
        ));
    }
    let commit = resolve_target_commit(ask.repo, ask.commit)?;
    let store_raw = resolve_store(ask.repo, ask.store)?;
    std::fs::create_dir_all(&store_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", store_raw.display())))?;
    let store = canon(&store_raw)?;

    let lower_start = Instant::now();
    let from = lower::pick_from(ask.repo, &store, &commit);
    let built = lower::build(ask.repo, &store, &commit, from.as_deref())?;
    let lower_ms = lower_start.elapsed().as_secs_f64() * 1000.0;

    let mut rollback = Rollback::new(ask.repo, preexisted);
    let target_text = target_abs.display().to_string();
    run_git(
        ask.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--no-checkout",
            "-b",
            &branch,
            &target_text,
            &built.commit,
        ],
    )?;
    let workdir = canon(&target_abs)?;
    rollback.workdir = Some(workdir.clone());
    rollback.branch = Some(branch.clone());

    let dot_git = workdir.join(".git");
    let raw_gitdir = std::fs::read_to_string(&dot_git)
        .map_err(|e| Error::new("io", format!("{}：{e}", dot_git.display())))?;
    let gitdir_path = canon(Path::new(
        raw_gitdir.trim().trim_start_matches("gitdir:").trim(),
    ))?;
    rollback.gitdir = Some(gitdir_path.clone());

    let layer_raw = match ask.layer {
        Some(l) => l.to_path_buf(),
        None => gitdir_path.join("aigit-cow"),
    };
    std::fs::create_dir_all(&layer_raw)
        .map_err(|e| Error::new("io", format!("{}：{e}", layer_raw.display())))?;
    let layer = canon(&layer_raw)?;
    let upper_git = layer.join("tree").join(".git");
    let gitdir = move_dot_git(&dot_git, &upper_git)?;
    rollback.upper_git = Some(upper_git);

    let line = configure_worktree(ask.repo, &workdir, &gitdir, &layer, &store)?;
    let (pid, ready) = spawn_mount_daemon(&built.lower, &layer, &workdir)?;
    rollback.layer = Some(layer.clone());

    let index_start = Instant::now();
    run_git(&workdir, &["reset", "-q"])?;
    let index_ms = index_start.elapsed().as_secs_f64() * 1000.0;

    let (final_commit, final_lower, sync_ms) = enlist_and_catch_up(
        ask.repo,
        &workdir,
        &layer,
        &store,
        &built.commit,
        &built.lower,
    )?;
    rollback.disarm();

    Ok(json!({
        "ok": true,
        "path": workdir.display().to_string(),
        "branch": branch,
        "base": final_commit,
        "layer": layer.display().to_string(),
        "lower": final_lower.display().to_string(),
        "store": store.display().to_string(),
        "pid": pid,
        "follow_command": line,
        "lower_ms": lower_ms,
        "mount_ms": ready["mount_ms"],
        "index_ms": index_ms,
        "sync_ms": sync_ms,
        "ms": start.elapsed().as_secs_f64() * 1000.0,
    }))
}

fn unmount_inner(repo: &Path, path: Option<&Path>, layer: Option<&Path>) -> Result<Value> {
    let layer = resolve_layer(repo, path, layer)?;
    let mp = aigit_readfs::read_mountpoint(&layer)?;
    let stopped = aigit_readfs::stop_mount(&layer)?;
    if let Some(pid) = stopped {
        let done = aigit_readfs::wait_unmounted(&layer, mp.as_deref(), Duration::from_secs(10))?;
        if !done {
            return Err(Error::new(
                "unmount",
                format!("已通知挂载进程 {pid} 停止，但 10 秒内仍未卸完"),
            ));
        }
        return Ok(json!({
            "ok": true,
            "unmounted": true,
            "was_mounted": true,
            "pid": pid,
            "layer": layer.display().to_string(),
            "mountpoint": mp.map(|p| p.display().to_string()),
        }));
    }
    let cleaned = match &mp {
        Some(mp) => aigit_readfs::clean_mountpoint(mp)?,
        None => false,
    };
    Ok(json!({
        "ok": true,
        "unmounted": cleaned,
        "was_mounted": cleaned,
        "cleaned": cleaned,
        "layer": layer.display().to_string(),
        "mountpoint": mp.map(|p| p.display().to_string()),
    }))
}
