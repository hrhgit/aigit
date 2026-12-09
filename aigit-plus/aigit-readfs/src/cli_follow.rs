//! `aigit-readfs cow lower|swap|follow|init`：按提交建下层、换下层、替 aigit 跟主干、
//! 把一个层建成 git 工作树（`docs/plus/cow/follow.md`）。

use crate::fail;
use aigit_plugin_kit::git;
use aigit_readfs::{Error, Mount, Result, lower};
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

/// `cow lower`：在下层库里建提交的一份。
pub fn build(repo: &Path, store: &Path, commit: &str, from: Option<&str>) -> i32 {
    let start = Instant::now();
    ok_or_fail(lower::build(repo, store, commit, from).map(|built| {
        let mut value = json!(built);
        value["ok"] = json!(true);
        value["ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
        value
    }))
}

/// `cow swap`：换下层。
pub fn swap(layer: &Path, to: &Path, old: Option<&Path>, paths: &[PathBuf]) -> i32 {
    ok_or_fail(aigit_readfs::swap(layer, to, old, paths))
}

/// `cow follow`：配成 `aigit.followCommand` 用。标准输入是 aigit 给的 JSON
/// （`docs/plugins/follow.md`）：建新主干的下层，换上去。
pub fn follow(layer: &Path, store: &Path) -> i32 {
    ok_or_fail(follow_inner(layer, store))
}

fn follow_inner(layer: &Path, store: &Path) -> Result<Value> {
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
    let (dir, old_main, new_main) = (field("dir")?, field("old_main")?, field("new_main")?);
    let repo = PathBuf::from(&dir);
    let layer = canon(layer)?;
    std::fs::create_dir_all(store)
        .map_err(|e| Error::new("io", format!("{}：{e}", store.display())))?;
    let store = canon(store)?;
    // 现在挂的下层是库里哪个提交的：两个下层之间不一样的路径照它算。不在库里（手给的
    // 下层）就当它是旧主干的。
    let current = aigit_readfs::read_lower(&layer)?;
    let current_commit = current
        .as_ref()
        .filter(|cur| cur.parent() == Some(store.as_path()))
        .and_then(|cur| cur.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let from = current_commit.clone().unwrap_or_else(|| old_main.clone());
    let built = lower::build(&repo, &store, &new_main, Some(&from))?;
    // 上层里和旧主干一样的副本（`aigit sync` 写进来的）算不上这个目录自己改的：拿旧主干
    // 的那一份来比。
    let old = match &current_commit {
        Some(c) if *c == lower::resolve(&repo, &old_main)? => current.clone(),
        _ => Some(lower::build(&repo, &store, &old_main, Some(&from))?.lower),
    };
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--name-only",
        &from,
        &built.commit,
    ];
    let changed = git::output(git::command(&repo).args(args), None)?
        .checked(|| "git diff-tree".to_string())?
        .records();
    let paths: Vec<PathBuf> = changed.iter().map(PathBuf::from).collect();
    let mut value = aigit_readfs::swap_online(&layer, &built.lower, old.as_deref(), &paths)?;
    match lower::auto_prune_if_needed(&repo, &store) {
        Ok(Some(pruned)) if !pruned.pruned.is_empty() || !pruned.pruned_tmp.is_empty() => {
            value["pruned"] = json!(pruned.pruned);
        }
        Ok(_) => {}
        Err(e) => eprintln!(
            "aigit-readfs：顺带清理旧下层未完成（不影响跟主干）：{}",
            e.message
        ),
    }
    value["built"] = json!(built);
    value["paths"] = json!(changed.len());
    value["follow_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
    Ok(value)
}

/// `cow prune` 的参数。
pub struct Prune<'a> {
    pub store: Option<&'a Path>,
    pub repo: Option<&'a Path>,
    pub expire: Option<&'a str>,
    pub layers: &'a [PathBuf],
    pub dry_run: bool,
}

/// `cow prune`：清理下层库里不再使用且已过宽限期的旧下层。
pub fn prune(ask: &Prune) -> i32 {
    ok_or_fail(prune_inner(ask))
}

fn prune_inner(ask: &Prune) -> Result<Value> {
    let start = Instant::now();
    let repo_dir = ask.repo.unwrap_or_else(|| Path::new("."));
    let (store, discovered_repo) = match ask.store {
        Some(store) => {
            let repo = match ask.repo {
                Some(r) => {
                    git::Git::discover(r, false)?;
                    Some(r.to_path_buf())
                }
                None => git::Git::discover(repo_dir, false)
                    .ok()
                    .map(|_| repo_dir.to_path_buf()),
            };
            (store.to_path_buf(), repo)
        }
        None => {
            let store = crate::cli_connect::resolve_store(repo_dir, None)?;
            (store, Some(repo_dir.to_path_buf()))
        }
    };
    let expire = match ask.expire {
        Some(text) => lower::parse_duration(text)?,
        None => match &discovered_repo {
            Some(r) => {
                let g = git::Git::discover(r, false)?;
                match g.config("aigit.cowPruneExpire")? {
                    Some(v) if !v.trim().is_empty() => lower::parse_duration(&v)?,
                    _ => std::time::Duration::from_secs(lower::DEFAULT_EXPIRE_SECS),
                }
            }
            None => std::time::Duration::from_secs(lower::DEFAULT_EXPIRE_SECS),
        },
    };
    let report = lower::prune(&lower::PruneOptions {
        store,
        repo: discovered_repo,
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
    pub store: &'a Path,
    pub commit: &'a str,
    pub branch: &'a str,
    pub mountpoint: Option<&'a Path>,
}

/// `cow init`：把层建成仓库的一个工作树，配好 `aigit.followCommand`。
pub fn init(ask: &Init) -> i32 {
    ok_or_fail(init_inner(ask))
}

pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// 把工作树里的 `.git` 文件挪进上层（支持跨文件系统：先写到同目录临时文件再改名，最后删源）。
pub(crate) fn move_dot_git(from: &Path, to: &Path) -> Result<String> {
    let text = std::fs::read_to_string(from)
        .map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::new("io", format!("{}：{e}", parent.display())))?;
    }
    let tmp = to.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, &text).map_err(|e| Error::new("io", format!("{}：{e}", tmp.display())))?;
    std::fs::rename(&tmp, to).map_err(|e| Error::new("io", format!("{}：{e}", to.display())))?;
    std::fs::remove_file(from).map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    Ok(text.trim().trim_start_matches("gitdir:").trim().to_string())
}

fn init_inner(ask: &Init) -> Result<Value> {
    let start = Instant::now();
    let built = lower::build(ask.repo, ask.store, ask.commit, None)?;
    std::fs::create_dir_all(ask.layer)
        .map_err(|e| Error::new("io", format!("{}：{e}", ask.layer.display())))?;
    let layer = canon(ask.layer)?;
    let store = canon(ask.store)?;
    let at = match ask.mountpoint {
        Some(mp) => {
            std::fs::create_dir_all(mp)
                .map_err(|e| Error::new("io", format!("{}：{e}", mp.display())))?;
            canon(mp)?
        }
        None => aigit_readfs::cow_mountpoint(&layer)?,
    };
    let upper_git = layer.join("tree").join(".git");
    if upper_git.exists() {
        return Err(Error::new(
            "usage",
            format!("层 {} 已经是工作树了", layer.display()),
        ));
    }
    // 挂上之前挂载点是个空目录：git 在那里建工作树，只写一个 `.git` 文件，挪进上层。
    if std::fs::read_dir(&at).is_ok_and(|mut dir| dir.next().is_some()) {
        let why = format!(
            "挂载点 {} 不是空的：层还挂着，或者有别的东西留在那里",
            at.display()
        );
        return Err(Error::new("busy", why));
    }
    std::fs::create_dir_all(&at).map_err(|e| Error::new("io", format!("{}：{e}", at.display())))?;
    let at_text = at.display().to_string();
    let run = |cwd: &Path, args: &[&str]| -> Result<String> {
        let out = git::output(git::command(cwd).args(args), None)?;
        Ok(out.checked(|| format!("git {}", args.join(" ")))?.text())
    };
    run(
        ask.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--no-checkout",
            "-b",
            ask.branch,
            &at_text,
            &built.commit,
        ],
    )?;
    let gitdir = move_dot_git(&at.join(".git"), &upper_git)?;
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
    run(ask.repo, &["config", "extensions.worktreeConfig", "true"])?;
    run(
        ask.repo,
        &[&gd, "config", "--worktree", "aigit.followCommand", &line],
    )?;
    run(
        ask.repo,
        &[&gd, "config", "--worktree", "aigit.cowLayer", &layer_text],
    )?;
    run(
        ask.repo,
        &[&gd, "config", "--worktree", "aigit.cowStore", &store_text],
    )?;
    // 没挂着的时候挂载点是空的，git 会当这个工作树没了；锁上，`git worktree prune` 不删它。
    run(
        ask.repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "aigit-readfs cow：挂上才有文件",
            &at_text,
        ],
    )?;
    // 挂上，经挂载点建 git 的索引（读一遍文件），卸下（挂上时自动记下挂载点路径）。
    let mount = match ask.mountpoint {
        Some(_) => Mount::cow_at(&built.lower, &layer, &at)?,
        None => Mount::cow(&built.lower, &layer)?,
    };
    let index_start = Instant::now();
    run(mount.mountpoint(), &["reset", "-q"])?;
    let index_ms = index_start.elapsed().as_secs_f64() * 1000.0;
    mount.unmount()?;
    Ok(json!({
        "ok": true, "workdir": at_text, "layer": layer_text,
        "lower": built.lower.display().to_string(), "commit": built.commit,
        "branch": ask.branch, "follow_command": line,
        "index_ms": index_ms, "ms": start.elapsed().as_secs_f64() * 1000.0,
    }))
}
