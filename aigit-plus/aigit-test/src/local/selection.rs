//! Reuse main's block selector but stop before any whole-suite fallback.

use super::Reason;
use super::workspace::Changes;
use crate::Result;
use crate::auto::{self, AutoSelection};
use crate::bisect::EvalCtx;
use crate::config::{Config, Mode, SelectScope, TestUnit};
use crate::evidence::Evidence;
use crate::git::Repo;
use crate::state::StateDb;
use crate::{glob, platform};
use aigit_plugin_kit::git;
use std::path::Path;

pub(super) fn choose(
    repo: &Repo,
    config: &Config,
    view: &Changes,
) -> Result<std::result::Result<Vec<TestUnit>, Reason>> {
    if view.paths.is_empty() {
        return Ok(Err(Reason::NoChanges));
    }
    if config.blocks.is_empty() {
        return Ok(Err(Reason::NoBlocks));
    }
    if view
        .paths
        .iter()
        .any(|p| glob::matches_any(&config.globals, p))
    {
        return Ok(Err(Reason::Global));
    }
    // mode controls the trunk worker. A local request always asks for a subset.
    let mut local = config.clone();
    local.mode = Mode::Part;
    let auto = if local.auto_blocks {
        let selection = dependencies(repo, &local, view)?;
        if selection.cold_start {
            return Ok(Err(Reason::InsufficientDependencies));
        }
        if selection.has_unknown_change {
            return Ok(Err(Reason::UnknownDependency));
        }
        Some(selection)
    } else {
        None
    };
    let units = local.select_with_auto(false, SelectScope::Changed(&view.paths), auto.as_ref());
    if units.is_empty() {
        return Ok(Err(Reason::Ignored));
    }
    if units.len() == local.blocks.len() || units.iter().any(|u| u.key == "@all") {
        let unmatched = view.paths.iter().any(|path| {
            !local.is_ignored_only(path)
                && !local
                    .blocks
                    .values()
                    .any(|b| glob::matches_any(&b.paths, path))
                && !auto
                    .as_ref()
                    .is_some_and(|a| a.extra_deps.values().any(|d| d.contains(path)))
        });
        return Ok(Err(if unmatched {
            Reason::Unmatched
        } else {
            Reason::AllBlocks
        }));
    }
    if units
        .iter()
        .any(|unit| local.cmd.as_ref() == Some(&unit.cmd))
    {
        return Ok(Err(Reason::FullSuite));
    }
    Ok(Ok(units))
}

fn dependencies(repo: &Repo, config: &Config, view: &Changes) -> Result<AutoSelection> {
    let cold = || AutoSelection {
        cold_start: true,
        ..Default::default()
    };
    let Some(db) = StateDb::open_if_exists(&repo.state_dir)? else {
        return Ok(cold());
    };
    if Evidence::load(&db, config)?.required_missing(config, false) {
        return Ok(cold());
    }
    let blocks = db
        .list_blocks()?
        .into_iter()
        .map(|b| (b.block_key.clone(), b))
        .collect();
    if auto::is_cold_start(&db, config, &blocks)? {
        return Ok(cold());
    }
    // Graphs are defined on Git objects. Only graph-backed, unpublished
    // changes need a temporary object store and index.
    let snapshot;
    let scratch;
    let target;
    let old;
    let (source, before, after) = if let Some(commit) = &view.landing {
        old = repo.commit(&format!("{commit}^1"))?;
        (repo, old.as_deref(), view.base.as_str())
    } else if config.graph_check {
        scratch = tempfile::tempdir()?;
        (snapshot, target) = graph_snapshot(repo, view, scratch.path())?;
        (&snapshot, Some(view.base.as_str()), target.as_str())
    } else {
        (repo, None, view.base.as_str())
    };
    let mut ctx = EvalCtx::new(source, &db, config, after);
    auto::build_selection(&mut ctx, &blocks, before, after, Some(&view.paths))
}

/// Supply the graph engine with the actual working files without adding
/// objects, refs or staged files to the user's Git repository.
fn graph_snapshot(repo: &Repo, view: &Changes, temp: &Path) -> Result<(Repo, String)> {
    let format = repo.ok(&["rev-parse", "--show-object-format"])?;
    let init = git::command(temp)
        .args(["init", "--quiet", &format!("--object-format={format}")])
        .output()?;
    git::Out::from_output(init).checked(|| "创建依赖图临时目录".to_string())?;
    let scratch = Repo::discover(temp)?;
    let objects = scratch.common_dir.join("objects");
    let source = platform::alternates_path(&repo.common_dir.join("objects"));
    std::fs::write(objects.join("info/alternates"), format!("{source}\n"))?;
    let copy = |args: &[&str], data: Option<&[u8]>| {
        let mut cmd = git::command(&view.root);
        cmd.env("GIT_INDEX_FILE", scratch.common_dir.join("index"))
            .env("GIT_OBJECT_DIRECTORY", &objects)
            .args(args);
        git::output(&mut cmd, data)?.checked(|| format!("git {}", args[0]))
    };
    copy(&["read-tree", &view.base], None)?;
    let names = view.paths.join("\0") + "\0";
    copy(
        &[
            "update-index",
            "--add",
            "--remove",
            "--replace",
            "-z",
            "--stdin",
        ],
        Some(names.as_bytes()),
    )?;
    let tree = copy(&["write-tree"], None)?.text();
    let commit = scratch.ok(&[
        "-c",
        "user.name=aigit-test",
        "-c",
        "user.email=test@aigit.local",
        "commit-tree",
        &tree,
        "-p",
        &view.base,
        "-m",
        "local graph",
    ])?;
    Ok((scratch, commit))
}
