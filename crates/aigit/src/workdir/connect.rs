//! Creating a center (`aigit init`) and connecting new or existing work
//! directories (`aigit connect`).
use super::WorkDir;
use super::worktree::{self, Worktree};
use crate::center::CenterSession;
use crate::{mainhook, mirror};
use aigit_core::error::{Result, err};
use aigit_core::store::MAIN;
use aigit_core::{Git, Store};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// Disable git's foreground `maintenance.auto` (matching `git maintenance start`)
/// so `git commit` does not spawn detached `pack-refs` that prints ref-lock races
/// to the user's terminal. Any user-configured value in any scope is preserved.
fn ensure_maintenance_auto_off(git: &Git) -> Result<()> {
    if !git.config_is_set("maintenance.auto")? {
        git.config_local_set("maintenance.auto", "false")?;
    }
    Ok(())
}

/// `aigit init [--main <branch>]`: initialize git if needed, create the center,
/// align the main branch, and install git hooks.
pub fn init_command(
    dir: &Path,
    main: Option<&str>,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let found = match Store::common_dir(dir) {
        Ok(common) => common,
        Err(e) if e.code == "not_a_repo" => {
            Git::around(dir).run(&["init", "-q"])?;
            Store::common_dir(dir)?
        }
        Err(e) => return Err(e),
    };
    let store = session.set_initialized(Store::init(&found, dir, main)?);
    ensure_maintenance_auto_off(&store.git)?;
    mirror::align(store, false)?;
    let hook = mainhook::install(store, dir)?;
    let data = store.dir.to_string_lossy().into_owned();
    let branch = &store.main_branch;
    let mut text = format!("aigit 中心在 {data}：主干是 aigit/main，和分支 {branch} 保持对齐");
    if let Some(note) = hook["why"].as_str() {
        text.push('\n');
        text.push_str(note);
    }
    let value = json!({"main": branch, "ref": MAIN, "dir": data, "main_hook": hook});
    Ok((value, text))
}

/// Find `path` among live worktrees of THIS repository (including main checkout).
fn find_existing_worktree(store: &Store, path: &Path) -> Result<Option<Worktree>> {
    let Ok(canon) = fs::canonicalize(path) else {
        return Ok(None);
    };
    for wt in worktree::list(store)? {
        if fs::canonicalize(&wt.root).ok().as_deref() == Some(canon.as_path()) {
            return Ok(Some(wt));
        }
    }
    Ok(None)
}

/// Enlist an existing worktree of this repository (main checkout or linked
/// worktree): records `aigit-work.json` without fast-forwarding or opening a
/// change, using its current HEAD as baseline, and emits `dir_connected`.
/// Re-running on an already enlisted worktree is an idempotent no-op.
fn connect_existing(store: &Store, wt: Worktree) -> Result<(Value, String)> {
    ensure_maintenance_auto_off(&store.git)?;
    let wd = WorkDir::open_at(store, wt.root, wt.gitdir)?;
    let target = wd.root.to_string_lossy().into_owned();
    let (head, branch_full) = wd.position()?;
    let branch = branch_full
        .as_deref()
        .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
    if wd.is_enlisted() {
        let value = json!({
            "path": target,
            "branch": branch,
            "base": head,
            "existing": true,
            "already_connected": true,
        });
        let text = format!("工作目录 {target} 已接上");
        return Ok((value, text));
    }
    wd.enlist()?;
    store.record_dir_connected(&target, branch.as_deref())?;
    let value = json!({
        "path": target,
        "branch": branch,
        "base": head,
        "existing": true,
        "already_connected": false,
    });
    let text = match &branch {
        Some(b) => format!("已接上已有工作目录 {target}（分支 {b}）"),
        None => format!("已接上已有工作目录 {target}"),
    };
    Ok((value, text))
}

/// `aigit connect <path> [--name <name>]`:
/// - If `<path>` already exists as a worktree of this repo (including the main
///   checkout), enlist it without moving HEAD or opening a change.
/// - If `<path>` exists and is not a worktree of this repo, return a clear error.
/// - Otherwise, create a new linked worktree on `aigit/<name>` and enlist it.
pub fn connect_command(
    store: &Store,
    dir: &Path,
    path: PathBuf,
    name: Option<String>,
) -> Result<(Value, String)> {
    let path = std::path::absolute(dir.join(path))?;
    if fs::symlink_metadata(&path).is_ok() {
        if let Some(wt) = find_existing_worktree(store, &path)? {
            return connect_existing(store, wt);
        }
        return err(
            "not_a_workdir",
            format!(
                "路径 {} 已存在，但不是这个仓库的工作目录；不会自动转换它",
                path.display()
            ),
        );
    }
    let name = name
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    check_workdir_name(store, &name)?;
    let branch = format!("aigit/{name}");
    let main = store.reconcile_for_write()?;
    let target = path.to_string_lossy().into_owned();
    let add = ["worktree", "add", "-q", "-b", &branch, &target, &main];
    store.git.at(dir).run(&add)?;
    let (root, gitdir) = worktree::locate_from_root(store, &path)?;
    let target = root.to_string_lossy().into_owned();
    WorkDir::open_at(store, root, gitdir)?.enlist()?;
    ensure_maintenance_auto_off(&store.git)?;
    store.record_dir_connected(&target, Some(&branch))?;
    let value = json!({"path": target, "branch": branch, "base": main});
    let text = format!("已建好工作目录 {target}（分支 {branch}）");
    Ok((value, text))
}

/// Reject work directory names whose first segment matches either aigit's
/// built-in ref namespaces or any existing top-level name under `refs/aigit/`.
fn check_workdir_name(store: &Store, name: &str) -> Result<()> {
    let first = name.split('/').next().unwrap_or_default();
    let ours = ["main", "v", "cand", "abandoned"];
    if let Some(own) = ours.iter().find(|own| first.eq_ignore_ascii_case(own)) {
        let text = format!(
            "工作目录的名字不能是 {first} 或以 {first}/ 开头：它的分支 aigit/{name} 会和 aigit 自己的引用 refs/aigit/{own} 重名。用 --name 另起一个名字"
        );
        return err("name", text);
    }
    let listed = store
        .git
        .run(&["for-each-ref", "--format=%(refname)", "refs/aigit"])?;
    for full_ref in listed.lines() {
        let Some(rest) = full_ref.strip_prefix("refs/aigit/") else {
            continue;
        };
        let seg = rest.split('/').next().unwrap_or_default();
        if !seg.is_empty() && first.eq_ignore_ascii_case(seg) {
            let text = format!(
                "工作目录的名字不能是 {first} 或以 {first}/ 开头：它的分支 aigit/{name} 会和现有引用 {full_ref} 撞上。用 --name 另起一个名字"
            );
            return err("name", text);
        }
    }
    Ok(())
}
