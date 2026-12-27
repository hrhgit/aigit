use crate::repo::Repo;
use crate::{Failure, Result};
use aigit_plugin_kit::{Error, git};
use std::collections::BTreeSet;

pub fn tree(repo: &Repo, base: &str, ours: &str, theirs: &str) -> Result<String> {
    if ours == base {
        return Ok(theirs.into());
    }
    if theirs == base || ours == theirs {
        return Ok(ours.into());
    }
    // Explicit common ancestor, including with Git 2.43 and 2.44.
    let base = repo.commit_tree(base, None, "目录线合并基线")?;
    let ours = repo.commit_tree(ours, Some(&base), "目录线合并当前侧")?;
    let theirs = repo.commit_tree(theirs, Some(&base), "目录线合并目标侧")?;
    let out = git::output(
        repo.command().args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            &ours,
            &theirs,
        ]),
        None,
    )?;
    if out.code == 1 {
        let mut paths: BTreeSet<_> = out.records().into_iter().skip(1).collect();
        if paths.is_empty() {
            paths.insert(".".into());
        }
        return Err(Failure::paths(
            "conflict",
            "三方合并有冲突，未写入",
            paths.into_iter().collect(),
        ));
    }
    let out = out.checked(|| "计算三方合并".into())?;
    out.records()
        .into_iter()
        .next()
        .ok_or_else(|| Error::new("git", "Git 没有返回合并树").into())
}
