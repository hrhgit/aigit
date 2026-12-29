use crate::history::{self, Park};
use crate::state::Store;
use crate::{trees, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::git::{self, Git, output};
use aigit_plugin_kit::{Error, Result, err};
use serde_json::{Value, json};
use std::path::Path;

pub fn run(
    git: &Git,
    store: &Store,
    client: &Client,
    start: &Path,
    id: &str,
    resolve: Option<&str>,
) -> Result<Value> {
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
    let source = if journal.remote_origin {
        if resolve.is_some() {
            return err("park_remote_origin", "请在来源机器上处理放回冲突");
        }
        let source = crate::source::Source::read(git, park)?;
        let center = client.request(&json!({"op":"main"}))?;
        if center["machine"] == source.machine || !git.is_ancestor(&park.commit, &main)? {
            return err("park_source", "停放来源与本机主干不符");
        }
        Some(source)
    } else {
        None
    };
    if let Some(expected) = resolve {
        if expected != main {
            return err("main_moved", format!("主干已前进，请针对 {main} 重新处理"));
        }
        if journal.joined.contains(dir_name) || journal.author.as_deref() == Some(dir_name) {
            return err("resolution_dir", "请在跟上主干的独立干净目录接手冲突");
        }
    }
    let resolving = journal
        .resolution
        .as_ref()
        .is_some_and(|res| res.dir == dir_name);
    if !journal.joined.contains(dir_name) && !resolving {
        let added = journal.dirs.insert(dir_name.to_owned());
        // Stop automatic worktree updates before reading the local version.
        store.save(&name, &journal)?;
        let key = work::hold_key(id, false);
        local.json(&["hold", &key, "--for", "900"])?;
        let result = if let Some(main) = resolve {
            crate::resolution::checkout(git, client, park, &mut journal, main, dir_name).and_then(
                |resolution| {
                    apply_resolution(git, &local, &dir, &resolution)?;
                    journal.resolution = Some(resolution);
                    Ok(())
                },
            )
        } else {
            apply(git, &local, &dir, park, source.as_ref())
        };
        if let Err(error) = result {
            if added {
                local.json(&["hold", "--release", &key])?;
                journal.dirs.remove(dir_name);
                store.save(&name, &journal)?;
            }
            return Err(error);
        }
        if resolve.is_none() {
            local.json(&["hold", &work::hold_key(id, true), "--for", "900"])?;
            journal.joined.insert(dir_name.to_owned());
        }
        journal.attempt = None;
        store.save(&name, &journal)?;
        if resolve.is_none() {
            local.json(&["hold", "--release", &key])?;
        }
    }
    crate::handoff::open(git, park, &journal)?;
    let view = local.json(&["publish"])?;
    drop(lock);
    crate::wake(git, store)?;
    let conflicts = journal
        .resolution
        .as_ref()
        .filter(|res| res.dir == dir_name)
        .map(|res| &res.conflicts);
    Ok(
        json!({"ok":true,"joined":id,"dir":dir_name,"version":view["carried_version"],"conflicts":conflicts,"source":source}),
    )
}

fn apply_resolution(
    git: &Git,
    local: &Client,
    dir: &Path,
    resolution: &crate::state::Resolution,
) -> Result<()> {
    let view = local.json(&["publish"])?;
    let current = view["carried_version"].as_str().or(view["head"].as_str());
    let status = output(git::command(dir).args(["status", "--porcelain"]), None)?
        .checked(|| "git status".into())?;
    if view["base"] != resolution.main
        || current != Some(resolution.main.as_str())
        || !status.stdout.is_empty()
    {
        return err("resolution_dir", "解决冲突需要跟上主干的干净工作目录");
    }
    write_patch(git, dir, &resolution.main, &resolution.tree)
}

fn apply(
    git: &Git,
    local: &Client,
    dir: &Path,
    park: &Park,
    source: Option<&crate::source::Source>,
) -> Result<()> {
    let view = local.json(&["publish"])?;
    let required = |field| {
        view[field]
            .as_str()
            .ok_or_else(|| Error::new("publish", "没有取得目录版本"))
    };
    let base = required("base")?;
    if source.is_some() && !git.is_ancestor(&park.commit, base)? {
        return err("park_base", "请先让接手目录跟上停放提交");
    }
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
    write_patch(git, dir, ours, &merged.tree)?;
    if let Some(source) = source {
        let saved = local.json(&["publish", "--label", &source.label()])?;
        if saved["status"]["version"]["tree"] != merged.tree
            || saved["status"]["version"]["commit"] != saved["carried_version"]
        {
            return err("changed", "接手期间目录发生变化，请核对已记版本");
        }
    }
    Ok(())
}

fn write_patch(git: &Git, dir: &Path, ours: &str, tree: &str) -> Result<()> {
    let patch = git.checked(&[
        "diff",
        "--binary",
        "--full-index",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        ours,
        tree,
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
