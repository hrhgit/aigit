//! Build the same repaired snapshot for automatic restoration and manual conflict resolution.
use crate::history::Park;
use crate::state::{Journal, Problem, Resolution};
use crate::trees::{self, Merge, Paths};
use crate::work::{self, Version};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Error, Result, err};
use std::collections::BTreeMap;

type Versions = [(String, Version)];

pub fn participants(
    git: &Git,
    client: &Client,
    park: &Park,
    journal: &Journal,
) -> Result<Vec<(String, Version)>> {
    let mut versions = work::versions(client)?;
    versions.retain(|(dir, _)| {
        journal.author.as_ref() == Some(dir)
            || journal.joined.contains(dir)
            || journal
                .resolution
                .as_ref()
                .is_some_and(|res| res.dir == *dir)
    });
    versions.sort_by_key(|(dir, _)| (journal.author.as_ref() != Some(dir), dir.clone()));
    if git.config("aigit-multi.remote")?.is_some() {
        let source = crate::source::Source::read(git, park)?;
        let center = client.request(&serde_json::json!({"op":"main"}))?;
        if center["machine"] != source.machine {
            return err("park_source", "只有来源机器可以放回停放内容");
        }
        versions.extend(source.repairs(git, client, park)?);
    }
    Ok(versions)
}

pub fn commits(versions: &Versions) -> BTreeMap<String, String> {
    versions
        .iter()
        .map(|(dir, version)| (dir.clone(), version.commit.clone()))
        .collect()
}

pub fn prepare(
    git: &Git,
    park: &Park,
    journal: &mut Journal,
    versions: &mut Versions,
) -> Result<Option<Problem>> {
    let mut changed = Paths::new();
    for (dir, version) in versions {
        if journal
            .resolution
            .as_ref()
            .is_some_and(|res| res.dir == *dir)
        {
            continue;
        }
        if journal.joined.contains(dir) {
            version.base = match trees::joined_base(git, park, &version.base)? {
                Ok(base) => base,
                Err(problem) => return Ok(Some(problem)),
            };
        }
        if park.upgrade.is_some() {
            changed.extend(trees::paths(git, &version.base, &version.commit)?);
        }
    }
    // A directory is a contact. Any participant can supply the actual files.
    journal.waiting.clear();
    journal.waiting_paths.clear();
    if let Some(upgrade) = &park.upgrade {
        for (dir, paths) in &upgrade.targets {
            if !paths.is_subset(&changed) {
                journal.waiting.insert(dir.clone());
                journal
                    .waiting_paths
                    .extend(paths.difference(&changed).cloned());
            }
        }
    }
    Ok(None)
}

// Apply all fixes before combining with main. Otherwise an obsolete line in
// the original broken version can conflict even when both edits now agree.
fn merge(
    git: &Git,
    park: &Park,
    main: &str,
    versions: &Versions,
) -> Result<std::result::Result<Merge, Problem>> {
    let mut repaired = park.parent.clone();
    for (dir, version) in versions {
        let merged = trees::transfer(git, &version.base, &repaired, &version.commit, false)?;
        if !merged.conflicts.is_empty() {
            return Ok(Err(Problem::conflict(
                &format!("目录 {dir} 的修复和放回内容有冲突"),
                &merged.conflicts,
            )));
        }
        repaired = trees::commit(git, &park.parent, &merged.tree, "aigit-park: 计算放回内容")?;
    }
    Ok(Ok(trees::transfer(
        git,
        &park.commit,
        main,
        &repaired,
        false,
    )?))
}

pub fn checkout(
    git: &Git,
    client: &Client,
    park: &Park,
    journal: &mut Journal,
    main: &str,
    dir: &str,
) -> Result<Resolution> {
    let mut versions = participants(git, client, park, journal)?;
    if let Some(previous) = &journal.resolution {
        versions.retain(|(name, _)| *name != previous.dir);
    }
    if let Some(issue) = prepare(git, park, journal, &mut versions)? {
        return err("conflict", issue.text);
    }
    let merged =
        merge(git, park, main, &versions)?.map_err(|issue| Error::new(issue.reason, issue.text))?;
    if merged.conflicts.is_empty() {
        return err(
            "no_conflict",
            "修复合入当前主干没有冲突，请重新核对停放状态",
        );
    }
    Ok(Resolution {
        dir: dir.to_owned(),
        main: main.to_owned(),
        conflicts: merged.conflicts,
        tree: merged.tree,
        versions: commits(&versions),
    })
}

pub fn tree(
    git: &Git,
    park: &Park,
    main: &str,
    versions: &Versions,
    resolution: Option<&Resolution>,
) -> Result<std::result::Result<String, Problem>> {
    let retry = format!(
        "请在独立干净目录运行 aigit park join {} --resolve {main}",
        park.id
    );
    let merged = if let Some(res) = resolution {
        let Some((_, version)) = versions.iter().find(|(dir, _)| *dir == res.dir) else {
            return Ok(Err(Problem::conflict("等待交回解决结果", &res.conflicts)));
        };
        let mut sources = commits(versions);
        sources.remove(&res.dir);
        if version.base != res.main || sources != res.versions {
            return Ok(Err(Problem::conflict(
                &format!("参与修复的版本变了，{retry}"),
                &res.conflicts,
            )));
        }
        let edited = trees::paths(git, &res.tree, &version.commit)?;
        if !res.conflicts.is_subset(&edited) || has_markers(git, &version.commit, &res.conflicts)? {
            return Ok(Err(Problem::conflict("请解决冲突后再发布", &res.conflicts)));
        }
        trees::transfer(git, &res.main, main, &version.commit, false)?
    } else {
        match merge(git, park, main, versions)? {
            Ok(merged) => merged,
            Err(issue) => return Ok(Err(issue)),
        }
    };
    if !merged.conflicts.is_empty() {
        return Ok(Err(Problem::conflict(
            &format!("修复和现在的主干有冲突，{retry}"),
            &merged.conflicts,
        )));
    }
    Ok(Ok(merged.tree))
}

fn has_markers(git: &Git, commit: &str, paths: &Paths) -> Result<bool> {
    let mut args = vec![
        "--literal-pathspecs",
        "grep",
        "-I",
        "-q",
        "-E",
        "^(<{7,}|>{7,}) ",
        commit,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let out = git.run(&args)?;
    if out.code == 1 {
        return Ok(false);
    }
    out.checked(|| "git grep".into())?;
    Ok(true)
}
