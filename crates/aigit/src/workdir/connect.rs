//! Creating a center (`aigit init`) and adding work directories (`aigit connect`).
use super::WorkDir;
use crate::{githook, mirror};
use aigit_core::error::{Result, err};
use aigit_core::store::MAIN;
use aigit_core::{Git, Store};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};

/// `aigit init [--main <branch>]`: initialize git if needed, create the center,
/// align the main branch, and install git hooks.
pub fn init_command(
    dir: &Path,
    main: Option<&str>,
    spread: &Cell<bool>,
    opened: &OnceCell<Store>,
) -> Result<(Value, String)> {
    let found = match Store::common_dir(dir) {
        Ok(common) => common,
        Err(e) if e.code == "not_a_repo" => {
            Git::around(dir).run(&["init", "-q"])?;
            Store::common_dir(dir)?
        }
        Err(e) => return Err(e),
    };
    let _ = opened.set(Store::init(&found, dir, main)?);
    let store = opened.get().expect("initialized the center");
    if let Some(cur_main) = store.git.ref_commit(MAIN)? {
        store.cas_meta(super::spread::SPREAD_SEEN, None, &cur_main)?;
    }
    mirror::align(store, false, spread)?;
    let hook = githook::install(store, dir)?;
    let data = store.dir.to_string_lossy().into_owned();
    let branch = &store.main_branch;
    let mut text = format!("aigit 中心在 {data}：主干是 aigit/main，和分支 {branch} 保持对齐");
    if let Some(note) = hook["why"].as_str() {
        text.push('\n');
        text.push_str(note);
    }
    // `main` is the branch, as it always was; `ref` is where main is kept.
    let value = json!({"main": branch, "ref": MAIN, "dir": data, "main_hook": hook});
    Ok((value, text))
}

/// `aigit connect <path> [--name <name>]`: create a new linked worktree on
/// `aigit/<name>` and enlist it in aigit.
pub fn connect_command(
    store: &Store,
    dir: &Path,
    path: PathBuf,
    name: Option<String>,
) -> Result<(Value, String)> {
    let path = std::path::absolute(dir.join(path))?;
    let name = name
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    // Its branch is `aigit/<name>`, and git writes `refs/aigit/<…>`
    // the same way for short. Where file names do not tell the two
    // cases of a letter apart, git finds `aigit/Main` under
    // `aigit/main` as well.
    let first = name.split('/').next().unwrap_or_default();
    let ours = ["main", "v", "cand", "abandoned"];
    if ours.iter().any(|own| first.eq_ignore_ascii_case(own)) {
        let text = format!(
            "工作目录的名字不能是 {first} 或以 {first}/ 开头：它的分支 aigit/{name} 会和 aigit 自己的引用（主干是 aigit/main）重名。用 --name 另起一个名字"
        );
        return err("name", text);
    }
    let branch = format!("aigit/{name}");
    let main = store.reconcile()?;
    let target = path.to_string_lossy().into_owned();
    let add = ["worktree", "add", "-q", "-b", &branch, &target, &main];
    store.git.at(dir).run(&add)?;
    let (root, gitdir) = super::worktree::locate_from_root(store, &path)?;
    let target = root.to_string_lossy().into_owned();
    // A work directory of ours from the start: main is brought into it
    // as it moves.
    WorkDir::open_at(store, root, gitdir)?.enlist()?;
    store.record_dir_connected(&target, Some(&branch))?;
    let value = json!({"path": target, "branch": branch, "base": main});
    let text = format!("已建好工作目录 {target}（分支 {branch}）");
    Ok((value, text))
}
