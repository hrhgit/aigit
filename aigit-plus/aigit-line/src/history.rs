use crate::experiments::Experiment;
use crate::repo::{Repo, in_scope};
use aigit_plugin_kit::git::{MAIN_REF, output, trailers};
use aigit_plugin_kit::{Error, Global, Result, center};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

#[derive(Serialize)]
struct Entry {
    commit: String,
    time: i64,
    title: String,
    change: Option<String>,
    session: Option<String>,
    files: usize,
    other_dirs: BTreeSet<String>,
    experiments: Vec<Alternative>,
}

#[derive(Serialize)]
struct Alternative {
    experiment: String,
    number: u64,
    commit: String,
    result: Option<String>,
    outcome: &'static str,
}

pub fn run(repo: &Repo, global: &Global, path: Option<&str>, limit: usize) -> Result<()> {
    let scope = repo.scope(path)?;
    let count = limit.to_string();
    let log = output(
        repo.command()
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args([
                "log",
                "--first-parent",
                "--max-count",
                &count,
                "--format=%H%x00%ct%x00%s%x00%B",
                "-z",
                MAIN_REF,
                "--",
            ])
            .args((!scope.as_os_str().is_empty()).then_some(&scope)),
        None,
    )?
    .checked(|| "读取主干目录线".into())?;
    let records = log.stdout.strip_suffix(&[0]).unwrap_or(&log.stdout);
    let mut entries = Vec::new();
    if !records.is_empty() {
        let records: Vec<_> = records.split(|byte| *byte == 0).collect();
        for entry in records.as_chunks::<4>().0 {
            let commit = String::from_utf8_lossy(entry[0]);
            let time = String::from_utf8_lossy(entry[1])
                .parse()
                .map_err(|_| Error::new("git", "无法读取提交时间"))?;
            let title = String::from_utf8_lossy(entry[2]).into_owned();
            let body = String::from_utf8_lossy(entry[3]);
            let change = trailers(&body, "Aigit-Change")
                .first()
                .map(|id| id.to_string());
            let paths = changed(repo, &commit)?;
            let files = paths.iter().filter(|path| in_scope(path, &scope)).count();
            let other_dirs = other_dirs(&paths, &scope);
            entries.push(Entry {
                commit: commit.into_owned(),
                time,
                title,
                change,
                session: None,
                files,
                other_dirs,
                experiments: Vec::new(),
            });
        }
    }
    fill_sessions(repo, &mut entries)?;
    let mut anchors = if limit == 0 {
        BTreeMap::new()
    } else {
        alternatives(repo, &scope)?
    };
    for entry in &mut entries {
        entry.experiments = anchors.remove(&entry.commit).unwrap_or_default();
    }
    let text = render(&entries, &anchors);
    global.say(
        json!({"ok": true, "path": scope, "entries": entries, "experiment_anchors": anchors}),
        text,
    );
    Ok(())
}

fn render(entries: &[Entry], anchors: &BTreeMap<String, Vec<Alternative>>) -> String {
    let mut lines = Vec::new();
    let add_versions = |lines: &mut Vec<String>, versions: &[Alternative]| {
        for version in versions {
            lines.push(format!(
                "  实验 {} 第 {} 版  {}  未采用  {}",
                version.experiment,
                version.number,
                version.commit,
                version.result.as_deref().unwrap_or("")
            ));
        }
    };
    for entry in entries {
        lines.push(format!(
            "{}  {}  {}  改动 {}  会话 {}  {} 个文件  其他目录 {}",
            entry.commit,
            entry.time,
            entry.title,
            entry.change.as_deref().unwrap_or("未知"),
            entry.session.as_deref().unwrap_or("未知"),
            entry.files,
            entry
                .other_dirs
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("、"),
        ));
        add_versions(&mut lines, &entry.experiments);
    }
    for (start, versions) in anchors {
        lines.push(format!("实验起点 {start}"));
        add_versions(&mut lines, versions);
    }
    if lines.is_empty() {
        lines.push("这条目录线还没有提交".into());
    }
    lines.join("\n")
}

pub fn changed(repo: &Repo, commit: &str) -> Result<Vec<String>> {
    Ok(repo
        .git
        .checked(&[
            "diff-tree",
            "--diff-merges=first-parent",
            "--root",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--no-commit-id",
            commit,
            "--",
        ])?
        .records())
}

fn alternatives(repo: &Repo, scope: &Path) -> Result<BTreeMap<String, Vec<Alternative>>> {
    let mut by_start = BTreeMap::<_, Vec<_>>::new();
    for exp in Experiment::read(repo)?.into_iter().filter(|e| !e.active()) {
        let start = exp.first();
        for version in exp.versions.values().filter(|v| v.number != 0) {
            if exp.outcome == Some("chosen") && exp.selected.as_ref() == Some(&version.commit) {
                continue;
            }
            let diff = output(
                repo.command()
                    .env("GIT_LITERAL_PATHSPECS", "1")
                    .args([
                        "diff",
                        "--quiet",
                        "--no-ext-diff",
                        &start.tree,
                        &version.tree,
                        "--",
                    ])
                    .args((!scope.as_os_str().is_empty()).then_some(scope)),
                None,
            )?;
            if diff.code == 1 {
                by_start
                    .entry(start.meta.base.clone())
                    .or_default()
                    .push(Alternative {
                        experiment: exp.id.clone(),
                        number: version.number,
                        commit: version.commit.clone(),
                        result: version.meta.result.clone(),
                        outcome: "not_selected",
                    });
            } else {
                diff.checked(|| "比较实验版本".into())?;
            }
        }
    }
    Ok(by_start)
}

fn other_dirs(paths: &[String], scope: &Path) -> BTreeSet<String> {
    let scope = if paths.iter().any(|path| Path::new(path) == scope) {
        scope.parent().unwrap_or(Path::new(""))
    } else {
        scope
    };
    let depth = scope.components().count();
    paths
        .iter()
        .filter(|path| !in_scope(path, scope))
        .map(|path| {
            let parent = Path::new(path).parent().unwrap_or(Path::new(""));
            let dir = parent
                .components()
                .take(depth)
                .map(|part| part.as_os_str())
                .collect::<Vec<_>>();
            if dir.is_empty() {
                ".".into()
            } else {
                dir.into_iter()
                    .map(|part| part.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            }
        })
        .collect()
}

fn fill_sessions(repo: &Repo, entries: &mut [Entry]) -> Result<()> {
    let ids: BTreeSet<_> = entries
        .iter()
        .filter_map(|entry| entry.change.as_deref())
        .collect();
    let mut sessions = HashMap::new();
    for chunk in ids.into_iter().collect::<Vec<_>>().chunks(1000) {
        let result = center::request(&repo.root, &json!({"op": "changes", "ids": chunk}))?;
        for row in result["changes"].as_array().into_iter().flatten() {
            if let (Some(id), Some(session)) = (row["id"].as_str(), row["who"]["agent"].as_str()) {
                sessions.insert(id.to_owned(), session.to_owned());
            }
        }
    }
    for entry in entries {
        entry.session = entry
            .change
            .as_ref()
            .and_then(|id| sessions.get(id))
            .cloned();
    }
    Ok(())
}
