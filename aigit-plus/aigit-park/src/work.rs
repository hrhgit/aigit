use crate::checks::{self, Check};
use crate::history::{Landing, Park};
use crate::state::{Journal, Problem, Store};
use crate::trees::{self, Scope};
use aigit_plugin_kit::aigit::parse_change_dir;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::tell::{TellAction, TellRecipient, TellReq, TellTarget, send_tell};
use aigit_plugin_kit::{Result, now};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

#[derive(Deserialize)]
pub struct Version {
    pub commit: String,
    pub base: String,
}

#[derive(Deserialize)]
struct Change {
    dir: serde_json::Value,
    latest: Option<Version>,
    latest_landed: bool,
}

pub fn versions(client: &Client) -> Result<Vec<(String, Version)>> {
    let response = client.request(&json!({"op":"changes","attached":true,"with":["dir"]}))?;
    let changes = serde_json::from_value::<Vec<Change>>(response["changes"].clone())?;
    Ok(changes
        .into_iter()
        .filter_map(|change| {
            let dir = parse_change_dir(&change.dir).ok()?;
            let version = change.latest.filter(|_| !change.latest_landed)?;
            Some((dir, version))
        })
        .collect())
}

pub fn authors(client: &Client, landings: &[Landing], journal: &mut Journal) -> Result<()> {
    for (index, landing) in landings.iter().enumerate() {
        journal.paths.extend(landing.paths.iter().cloned());
        if let Some(change) = &landing.change {
            let answer = client.json(&["show", change])?;
            if let Ok(dir) = parse_change_dir(&answer["dir"]) {
                if index == 0 {
                    journal.author = Some(dir.clone());
                }
                journal.dirs.insert(dir);
            }
        }
    }
    Ok(())
}

pub fn reconstruct(git: &Git, client: &Client, park: &Park) -> Result<Journal> {
    let mut scope = Scope::new(git)?;
    let machine = client.request(&json!({"op":"main"}))?;
    let machine = machine["machine"].as_str().unwrap_or_default();
    let landings = park
        .parked
        .iter()
        .map(|oid| Landing::from_commit(git, oid, &mut scope, machine))
        .collect::<Result<Vec<_>>>()?;
    let mut journal = Journal::default();
    authors(client, &landings, &mut journal)?;
    Ok(journal)
}

pub fn touched(git: &Git, versions: &[(String, Version)], journal: &mut Journal) -> Result<()> {
    for (dir, version) in versions {
        if !journal.dirs.contains(dir)
            && !journal
                .paths
                .is_disjoint(&trees::paths(git, &version.base, &version.commit)?)
        {
            journal.dirs.insert(dir.clone());
        }
    }
    Ok(())
}

pub fn dependents(
    git: &Git,
    candidate: &str,
    checks: &[Check],
    versions: &[(String, Version)],
    journal: &mut Journal,
) -> Result<()> {
    for (dir, version) in versions {
        if journal.dirs.contains(dir) {
            continue;
        }
        let merged = trees::transfer(git, &version.base, candidate, &version.commit, false)?;
        let holds = if merged.conflicts.is_empty() {
            let trial = trees::commit(git, candidate, &merged.tree, "aigit-park: 核对目录版本")?;
            checks::rejects(git, &trial, checks)?.is_some()
        } else {
            true
        };
        if holds {
            journal.dirs.insert(dir.clone());
        }
    }
    Ok(())
}

pub fn occupy(store: &Store, id: &str, journal: &mut Journal) -> Result<()> {
    let name = format!("{id}.json");
    store.save(&name, journal)?;
    for dir in &journal.dirs {
        Client::new(dir).json(&["hold", &format!("park-{id}"), "--for", "900"])?;
    }
    journal.renewed = now();
    store.save(&name, journal)
}

pub fn tell(
    git: &Git,
    id: &str,
    origin: &str,
    checks: &[Check],
    journal: &mut Journal,
    problem: Option<&Problem>,
) {
    let Some(author) = &journal.author else {
        return;
    };
    let names = checks
        .iter()
        .map(|check| check.name.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let mut text = format!(
        "aigit-park：编译失败 {names}。已安排停下 {} 等落地（{id}），目录内容保留。照平时改和提交，编译通过后会自动放回。",
        aigit_plugin_kit::short_id(origin)
    );
    if let Some(problem) = problem {
        text.push_str(&format!(" 放回待处理：{}", problem.text));
    }
    if journal.todo.as_deref() == Some(&text) {
        return;
    }
    let mut paths: Vec<_> = checks
        .iter()
        .filter_map(|check| check.path.clone())
        .collect();
    paths.sort();
    paths.dedup();
    let report = send_tell(
        &git.common_dir,
        &TellReq {
            target: TellTarget::LocalDir(author),
            key: &format!("park:{id}"),
            action: TellAction::Say {
                to: TellRecipient::Responsible,
                text: &text,
                todo: true,
                paths: &paths,
                version: None,
                main: None,
            },
        },
    );
    journal.tell_reason = report.outcome.held_reason().map(str::to_owned);
    if report.outcome.is_ok() {
        journal.todo = Some(text);
    }
}

pub fn release(git: &Git, id: &str, journal: &Journal, catch_up: bool) -> Result<()> {
    for dir in &journal.dirs {
        if !Path::new(dir).is_dir() {
            continue;
        }
        let client = Client::new(dir);
        client.json(&["hold", "--release", &format!("park-{id}")])?;
        if catch_up {
            client.json(&["publish", "--catch-up"])?;
        }
    }
    if let Some(dir) = &journal.author
        && Path::new(dir).is_dir()
    {
        let report = send_tell(
            &git.common_dir,
            &TellReq {
                target: TellTarget::LocalDir(dir),
                key: &format!("park:{id}"),
                action: TellAction::Clear,
            },
        );
        if let Some(reason) = report.outcome.held_reason()
            && reason != "no_agent"
        {
            return aigit_plugin_kit::err(reason, format!("没能撤掉 {dir} 的停放待办"));
        }
    }
    Ok(())
}
