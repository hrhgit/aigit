use crate::apply::{Outcome, Work};
use crate::repo::{Repo, in_scope};
use crate::{Failure, Result, history, merge};
use aigit_plugin_kit::{Error, Global, aigit};
use serde_json::json;

pub fn revert(repo: &Repo, global: &Global, commit: &str) -> Result<()> {
    let mut cmd = aigit::command(&repo.root);
    cmd.args(["revert", commit]);
    if global.json {
        cmd.arg("--json");
    }
    let status = cmd
        .status()
        .map_err(|error| Error::new("aigit", error.to_string()))?;
    std::process::exit(status.code().unwrap_or(1));
}

pub fn scoped(repo: &Repo, global: &Global, commit: &str, path: &str, undo: bool) -> Result<()> {
    let scope = repo.scope(Some(path))?;
    let commit = repo
        .git
        .commit(commit)?
        .ok_or_else(|| Error::new("commit", "找不到指定提交"))?;
    let others: Vec<_> = history::changed(repo, &commit)?
        .into_iter()
        .filter(|path| !in_scope(path, &scope))
        .collect();
    let work = Work::open(repo)?;
    let target = if undo {
        let parent = match repo.git.commit(&format!("{commit}^1"))? {
            Some(parent) => repo.tree(&parent)?,
            None => repo
                .git
                .run_input(&["mktree"], Some(&[]))?
                .checked(|| "创建空基线树".into())?
                .text(),
        };
        merge::tree(repo, &repo.tree(&commit)?, &work.snapshot.tree, &parent)?
    } else {
        repo.tree(&commit)?
    };
    let paths = written(work.apply(&target, &scope)?)?;
    let mut text = format!("已修改 {} 个文件", paths.len());
    if !paths.is_empty() {
        text.push_str(&format!("\n{}", paths.join("\n")));
    }
    if !others.is_empty() {
        text.push_str(&format!(
            "\n这次改动还涉及以下文件，请一起验证\n{}",
            others.join("\n")
        ));
    }
    global.say(
        json!({"ok":true, "commit":commit, "path":scope, "files":paths, "other_files":others}),
        text,
    );
    Ok(())
}

pub fn written(outcome: Outcome) -> Result<Vec<String>> {
    match outcome {
        Outcome::Written(paths) => Ok(paths),
        Outcome::OutsideScope(paths) => Err(Failure::paths(
            "outside_scope",
            "目标位置的父路径在指定目录之外，未写入",
            paths,
        )),
        Outcome::Occupied(paths) => Err(Failure::paths(
            "occupied",
            "目标位置有未纳入版本的文件，未写入",
            paths,
        )),
    }
}
