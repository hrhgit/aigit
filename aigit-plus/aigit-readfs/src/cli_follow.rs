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
    let (dir, git_dir, old_main, new_main) = (
        field("dir")?,
        told["git_dir"].as_str().map(PathBuf::from),
        field("old_main")?,
        field("new_main")?,
    );
    let repo = PathBuf::from(&dir);
    let layer = canon(layer)?;
    std::fs::create_dir_all(store)
        .map_err(|e| Error::new("io", format!("{}：{e}", store.display())))?;
    let store = canon(store)?;
    let g = git::Git::discover(&repo, false)?;
    // 现在挂的下层是库里哪个提交的：两个下层之间不一样的路径照它算。不在库里（手给的
    // 下层）就当它是旧主干的。
    let current = aigit_readfs::read_lower(&layer)?;
    let current_commit = current
        .as_ref()
        .filter(|cur| cur.parent() == Some(store.as_path()))
        .and_then(|cur| cur.file_name())
        .map(|name| name.to_string_lossy().into_owned());
    let from = current_commit.clone().unwrap_or_else(|| old_main.clone());
    // 持住新旧两个下层的共享锁直至 `swap_online_with_rebase` 接手，消除无锁空窗（S2/S3）。
    let held_new = lower::build_held(&repo, &store, &new_main, Some(&from))?;
    let resolved_old = lower::resolve(&repo, &old_main)?;
    let (old_path, _old_guard) = match &current_commit {
        Some(c) if *c == resolved_old => (current.clone(), None),
        _ => {
            let held_old = lower::build_held(&repo, &store, &resolved_old, Some(&from))?;
            (Some(held_old.built.lower), Some(held_old._lock))
        }
    };

    // 区分 `must_update`（本次 `old_main..new_main` 真正要更新的路径，也覆住 S9 崩溃重试）
    // 与 `rebase_only`（`current..old_main` 历史已并入上层的路径，S12 不把用户续改判冲突）。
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

    // S11 / M21-3：换下层前先核对新主干新增的路径是否命中 `.gitignore`，避免换完后内核 `settle` 拒收致脱节或盖掉被忽略文件。
    check_ignored_follow_blockers(
        &repo,
        git_dir.as_deref().unwrap_or(&g.common_dir),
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
    match lower::spawn_auto_prune_if_needed(&g, &store) {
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
    // S11：新主干里带 `git add -f` 的被忽略文件，`settle` 的 `git add -A` 会拒收导致 HEAD/lower 脱节；
    // 换之前先拦截拒绝，让目录保持一致，由 `aigit sync` 接手。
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

    // M21-3：上层里已有被当前工作树忽略的文件挡在主干新增位置上，哪怕内容碰巧相同也不静默扔掉。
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
        let store = match ask.store {
            Some(s) => s.to_path_buf(),
            None => crate::cli_connect::resolve_store(repo_dir, None)?,
        };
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

    let (store, discovered_git) = if ask.no_repo {
        let Some(store) = ask.store else {
            return Err(Error::new("usage", "使用 --no-repo 时必须同时指定 --store"));
        };
        (store.to_path_buf(), None)
    } else {
        let repo_dir = ask.repo.unwrap_or_else(|| Path::new("."));
        let g = git::Git::discover(repo_dir, false).map_err(|e| {
            Error::new(
                e.code,
                format!(
                    "{}；无法核对主干与工作树引用，不执行清理（请传 --repo 指定仓库，或对独立下层库显式传 --no-repo）",
                    e.message
                ),
            )
        })?;
        let store = match ask.store {
            Some(s) => s.to_path_buf(),
            None => crate::cli_connect::resolve_store(repo_dir, None)?,
        };
        (store, Some((repo_dir.to_path_buf(), g)))
    };

    let expire = match ask.expire {
        Some(text) => lower::parse_expire(text)?,
        None => match &discovered_git {
            Some((_, g)) => lower::read_prune_config(g)?.expire,
            None => std::time::Duration::from_secs(lower::DEFAULT_EXPIRE_SECS),
        },
    };
    let report = lower::prune(&lower::PruneOptions {
        store,
        repo: discovered_git.map(|(r, _)| r),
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

/// 把工作树里的 `.git` 文件挪进上层（支持跨文件系统：走 `fsutil::write_atomic`，失败自动清理临时文件）。
pub(crate) fn move_dot_git(from: &Path, to: &Path) -> Result<String> {
    let text = std::fs::read_to_string(from)
        .map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    aigit_plugin_kit::fsutil::write_atomic(to, text.as_bytes(), true, true)
        .map_err(|e| Error::new("io", format!("{}：{e}", to.display())))?;
    std::fs::remove_file(from).map_err(|e| Error::new("io", format!("{}：{e}", from.display())))?;
    Ok(text.trim().trim_start_matches("gitdir:").trim().to_string())
}

fn init_inner(ask: &Init) -> Result<Value> {
    let start = Instant::now();
    // 持住新建下层的共享锁直至挂上，避免 `init` 期间被并发 `cow prune --expire 0` 删掉（S3）。
    let held = lower::build_held(ask.repo, ask.store, ask.commit, None)?;
    let built = held.built;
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
