use crate::history::{self, Park};
use crate::state::Store;
use crate::{trees, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::git::{self, Git, output};
use aigit_plugin_kit::{Error, Result, err};
use serde_json::{Value, json};
use std::path::Path;

pub fn run(git: &Git, store: &Store, client: &Client, start: &Path, id: &str) -> Result<Value> {
    if !history::valid_id(id) {
        return err("park_id", "请指定 aigit park status 里的停放编号");
    }
    let repo = git::discover_dirs(start, false)?;
    let dir = repo
        .worktree
        .ok_or_else(|| Error::new("not_a_worktree", "请在接手的工作目录运行"))?;
    let dir_name = dir
        .to_str()
        .ok_or_else(|| Error::new("path", "工作目录路径需要可用 UTF-8 表示"))?;
    let local = Client::new(&dir);
    let lock = lock_exclusive(&store.root.join("worker.lock"))?;
    let main = git
        .main_commit()?
        .ok_or_else(|| Error::new("no_main", "没有主干"))?;
    let history = store.history(git, &main, true)?;
    let Some(park) = history.parks.get(id) else {
        return err("not_found", format!("没有停着的 {id}"));
    };
    if git
        .read_ref(&format!("{}{id}", history::DROPPED))?
        .is_some()
    {
        return err("not_found", format!("没有停着的 {id}"));
    }
    let name = format!("{id}.json");
    let mut journal = match store.read(&name)? {
        Some(journal) => journal,
        None => work::reconstruct(git, client, park)?,
    };
    if journal.remote_origin {
        return err("park_remote_origin", "请在来源落地的机器上接手这次停放");
    }
    if !journal.joined.contains(dir_name) {
        let added = journal.dirs.insert(dir_name.to_owned());
        // Stop automatic worktree updates before reading the local version.
        store.save(&name, &journal)?;
        let key = work::hold_key(id, false);
        local.json(&["hold", &key, "--for", "900"])?;
        if let Err(error) = apply(git, &local, &dir, park) {
            if added {
                local.json(&["hold", "--release", &key])?;
                journal.dirs.remove(dir_name);
                store.save(&name, &journal)?;
            }
            return Err(error);
        }
        local.json(&["hold", &work::hold_key(id, true), "--for", "900"])?;
        journal.joined.insert(dir_name.to_owned());
        journal.attempt = None;
        store.save(&name, &journal)?;
        local.json(&["hold", "--release", &key])?;
    }
    let view = local.json(&["publish"])?;
    drop(lock);
    crate::wake(git, store)?;
    Ok(json!({"ok":true,"joined":id,"dir":dir_name,"version":view["carried_version"]}))
}

fn apply(git: &Git, local: &Client, dir: &Path, park: &Park) -> Result<()> {
    let view = local.json(&["publish"])?;
    let required = |field| {
        view[field]
            .as_str()
            .ok_or_else(|| Error::new("publish", "没有取得目录版本"))
    };
    let base = required("base")?;
    let ours = view["carried_version"]
        .as_str()
        .unwrap_or(required("head")?);
    let joined = trees::joined_base(git, park, base)?
        .map_err(|problem| Error::new(problem.reason, problem.text))?;
    let merged = trees::transfer(git, base, &joined, ours, false)?;
    if !merged.conflicts.is_empty() {
        let files = merged.conflicts.into_iter().collect::<Vec<_>>().join("、");
        return err("conflict", format!("停下的内容和目录改动有冲突（{files}）"));
    }
    let patch = git.checked(&[
        "diff",
        "--binary",
        "--full-index",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        ours,
        &merged.tree,
        "--",
    ])?;
    if !patch.stdout.is_empty() {
        // Git checks the patch against the files being written and leaves the user's index alone.
        let mut command = git::command(dir);
        command.args(["apply", "--whitespace=nowarn", "-"]);
        output(&mut command, Some(&patch.stdout))?.checked(|| "git apply".into())?;
    }
    Ok(())
}
