//! Compare the files visible in this worktree with a single, resolved Git base.
use crate::languages::Lang;
use crate::{
    facts::{self, Function},
    languages,
};
use aigit_graph::{Repo, UnknownReason};
use aigit_plugin_kit::{
    Error, Result, err,
    git::{self, RepoDirs},
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Serialize)]
pub struct Skipped {
    pub path: String,
    pub version: &'static str,
    pub reason: UnknownReason,
}

#[derive(Default)]
pub struct Project {
    pub all: bool,
    pub base: Option<String>,
    pub files: usize,
    pub skipped: Vec<Skipped>,
    pub batches: BTreeMap<Lang, Vec<Function>>,
}

fn run(dirs: &RepoDirs, args: &[&str]) -> Result<git::Out> {
    git::output(
        git::command_for(dirs)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(args),
        None,
    )
}

fn resolve(dirs: &RepoDirs, repo: &Repo, requested: Option<&str>) -> Result<Option<String>> {
    // HEAD must be resolved in this worktree, not in the shared Git directory.
    let rev = requested.unwrap_or("HEAD");
    let out = run(
        dirs,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    match out.code {
        1 if requested.is_none() => return Ok(None),
        1 => return err("no_commit", format!("找不到提交 {rev}")),
        0 => {}
        _ => return err("git", out.stderr),
    }
    let head = out.text();
    if requested.is_none()
        && let Some(main) = repo.read_ref(git::MAIN_REF)?
    {
        return repo.merge_base(&head, &main)?.map(Some).ok_or_else(|| {
            Error::new(
                "no_base",
                "当前分支和主干没有共同祖先，请用 --base 指定比较起点",
            )
        });
    }
    Ok(Some(head))
}

fn paths(dirs: &RepoDirs, args: &[&str], filter: Option<Lang>) -> Result<BTreeMap<String, Lang>> {
    let out = run(dirs, args)?.checked(|| format!("git {}", args[0]))?;
    let mut paths = BTreeMap::new();
    for bytes in out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let name = String::from_utf8_lossy(bytes);
        let Some(lang) = languages::for_path(&name) else {
            continue;
        };
        if filter.is_some_and(|family| family != lang.family()) {
            continue;
        }
        if matches!(name, std::borrow::Cow::Owned(_)) {
            return err("path_encoding", "有源文件名无法用 UTF-8 表示");
        }
        paths.insert(name.into_owned(), lang);
    }
    Ok(paths)
}

fn previous(
    repo: &Repo,
    base: &str,
    changes: &BTreeMap<String, Lang>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let (names, oids): (Vec<_>, Vec<_>) = repo
        .ls_tree(base)?
        .into_iter()
        .filter(|e| changes.contains_key(&e.path))
        .map(|e| (e.path, e.blob))
        .unzip();
    Ok(names.into_iter().zip(repo.read_blobs(&oids)?).collect())
}

pub fn load(
    start: &Path,
    all: bool,
    requested: Option<&str>,
    filter: Option<Lang>,
) -> Result<Project> {
    let dirs = git::discover_dirs(start, false)?;
    let root = dirs
        .worktree
        .as_ref()
        .ok_or_else(|| Error::new("no_worktree", "请在 Git 工作目录中运行 review"))?;
    let mut project = Project {
        all,
        ..Project::default()
    };
    if let Some(family) = filter {
        project.batches.entry(family).or_default();
    }
    let mut available = paths(
        &dirs,
        &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        filter,
    )?;
    let mut changes = available.clone();
    let mut old = BTreeMap::new();
    if !all {
        let repo = Repo::discover(root)?;
        project.base = resolve(&dirs, &repo, requested)?;
        if let Some(base) = &project.base {
            changes.extend(paths(
                &dirs,
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-relative",
                    "-z",
                    base,
                    "--",
                ],
                filter,
            )?);
            if changes.is_empty() {
                return Ok(project);
            }
            old = previous(&repo, base, &changes)?;
        }
    }
    let active: BTreeSet<_> = changes.values().map(|lang| lang.family()).collect();
    available.extend(paths(&dirs, &["ls-files", "--cached", "-z", "--"], filter)?);
    let mut reader = languages::Reader::default();
    for (path, lang) in available {
        if project.base.is_some() && !active.contains(&lang.family()) {
            continue;
        }
        let file = root.join(&path);
        match fs::symlink_metadata(&file) {
            Ok(m) if m.is_file() => {}
            Ok(_) => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        let bytes = fs::read(file)?;
        let changed = !all && (project.base.is_none() || changes.contains_key(&path));
        let before = old.remove(&path);
        let batch = project.batches.entry(lang.family()).or_default();
        let mut functions = match reader.parse(lang, &path, &bytes) {
            Ok(items) => items,
            Err(reason) => {
                project.skipped.push(Skipped {
                    path,
                    version: "worktree",
                    reason,
                });
                continue;
            }
        };
        project.files += 1;
        if changed {
            let original = match before {
                None => Vec::new(),
                Some(bytes) => reader.parse(lang, &path, &bytes).unwrap_or_else(|reason| {
                    project.skipped.push(Skipped {
                        path,
                        version: "base",
                        reason,
                    });
                    Vec::new()
                }),
            };
            facts::mark_changes(&mut functions, original);
        }
        batch.extend(functions);
    }
    for (&family, functions) in &mut project.batches {
        languages::qualify(family, functions);
    }
    Ok(project)
}
