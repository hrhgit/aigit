//! Measure the directory's own changes against its actual baseline. The
//! latest main may include changes this directory hasn't received yet.

use crate::git::Repo;
use crate::{Error, Result, err};
use aigit_plugin_kit::{center, git};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;

pub(super) struct Changes {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub base: String,
    pub paths: Vec<String>,
    pub landing: Option<String>,
}

impl Changes {
    pub fn load(repo: &Repo, start: &Path) -> Result<Self> {
        let dirs = git::discover_dirs(start, false)?;
        let root = dirs
            .worktree
            .as_deref()
            .ok_or_else(|| Error::new("workdir", "请在工作目录中运行 aigit test local"))?;
        let status = center::Client::new(root).status()?;
        let Some(base) = status["base"].as_str() else {
            return err("workdir", "无法取得本工作目录的基线");
        };
        let mut paths = BTreeSet::new();
        for args in [
            &["diff", "--no-renames", "--name-only", "-z", base, "--"][..],
            &["ls-files", "--others", "--exclude-standard", "-z"],
        ] {
            let out = git::output(git::command_for(&dirs).args(args), None)?
                .checked(|| format!("git {}", args[0]))?;
            paths.extend(out.records());
        }
        let mut landing = None;
        if paths.is_empty()
            && let Some(commit) = latest_own_landing(repo, root, &status, base)?
        {
            let parent = format!("{commit}^1");
            paths.extend(
                repo.checked(&[
                    "diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    &parent,
                    &commit,
                ])?
                .records(),
            );
            landing = Some(commit);
        }
        Ok(Self {
            root: root.to_path_buf(),
            git_dir: dirs.git_dir,
            base: base.to_owned(),
            paths: paths.into_iter().collect(),
            landing,
        })
    }
}

/// An explicit sync consumes the last-landing notice. The center's directory
/// history still identifies closed changes. Consider only live landings which
/// this directory has actually received.
fn latest_own_landing(
    repo: &Repo,
    root: &Path,
    status: &Value,
    base: &str,
) -> Result<Option<String>> {
    let Some(dir) = status["dir_id"].as_str() else {
        return Ok(None);
    };
    let notice = &status["last_landed"];
    if let Some(main) = notice["main"].as_str()
        && notice["reverted"].is_null()
        && repo.is_ancestor(main, base)?
    {
        return Ok(Some(main.to_owned()));
    }
    let response = center::request(
        root,
        &json!({
            "op":"changes", "dir_id":dir, "on_disk":true, "with":["landings"]
        }),
    )?;
    let landings: BTreeSet<&str> = response["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|change| change["landings"].as_array().into_iter().flatten())
        .filter(|landing| landing["live"] == true)
        .filter_map(|landing| landing["main_commit"].as_str())
        .collect();
    if landings.is_empty() {
        return Ok(None);
    }
    if landings.contains(base) {
        return Ok(Some(base.to_owned()));
    }
    // Stop reading as soon as we find the most recent reachable landing.
    let mut child = repo
        .command()
        .args(["rev-list", "--topo-order", base])
        .stdout(Stdio::piped())
        .spawn()?;
    let result = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .find(|line| match line {
            Ok(commit) => landings.contains(commit.as_str()),
            Err(_) => true,
        });
    let status = child.wait()?;
    if result.is_none() && !status.success() {
        return err("git", "无法查找本目录最近一次落地");
    }
    Ok(result.transpose()?)
}
