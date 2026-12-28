use crate::checks::{Check, Probes};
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
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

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
    let mut journal = Journal {
        stop: Some(park.commit.clone()),
        ..Journal::default()
    };
    authors(client, &landings, &mut journal)?;
    let dirs = client.json(&["dirs"])?;
    for dir in dirs["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|dir| dir["dir"].as_str())
    {
        if journal.dirs.contains(dir) {
            continue;
        }
        let holds = Client::new(dir).json(&["hold"])?;
        if holds["holds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|hold| hold["key"] == format!("park-{}", park.id))
        {
            journal.dirs.insert(dir.to_owned());
        }
    }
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
    probes: &Probes<'_>,
    candidate: &str,
    checks: &[Check],
    versions: &[(String, Version)],
    journal: &mut Journal,
) -> Result<()> {
    let git = probes.git;
    for (dir, version) in versions {
        if journal.dirs.contains(dir) {
            continue;
        }
        let merged = trees::transfer(git, &version.base, candidate, &version.commit, false)?;
        let holds = if merged.conflicts.is_empty() {
            let trial = trees::commit(git, candidate, &merged.tree, "aigit-park: 核对目录版本")?;
            probes.needs_hold(&trial, checks)?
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
        if Path::new(dir).is_dir() {
            Client::new(dir).json(&["hold", &format!("park-{id}"), "--for", "900"])?;
        }
    }
    journal.renewed = now();
    store.save(&name, journal)
}

/// A slow compile can outlive a lease. Renew on the same worker's behalf
/// until this probe returns, then join before the worker can release a hold.
pub fn while_judging<T>(store: &Store, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let names = store.journal_names()?;
    if names.is_empty() {
        return run();
    }
    let renew = || -> Result<()> {
        for name in &names {
            if let Some(mut journal) = store.read::<Journal>(name)?
                && now() - journal.renewed >= 60
            {
                occupy(store, name.trim_end_matches(".json"), &mut journal)?;
            }
        }
        Ok(())
    };
    renew()?;
    std::thread::scope(|scope| {
        let (end, wait) = mpsc::channel::<()>();
        let renewer = scope.spawn(move || {
            while wait.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
                if let Err(error) = renew() {
                    eprintln!("aigit-park：续占位失败：{error}");
                }
            }
        });
        let result = run();
        drop(end);
        let _ = renewer.join();
        result
    })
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
    let incorporated = if catch_up
        && let Some(repair) = &journal.repair
        && let Some(main) = git.main_commit()?
        && git.is_ancestor(&repair.candidate, &main)?
    {
        repair.version.as_deref()
    } else {
        None
    };
    for dir in &journal.dirs {
        if !Path::new(dir).is_dir() {
            continue;
        }
        let client = Client::new(dir);
        let holds = client.json(&["hold", "--release", &format!("park-{id}")])?;
        if catch_up {
            let follow = client.json(&["publish", "--catch-up"])?;
            // Automatic follow protects edited files as a whole. Once main
            // contains this exact repair, sync can bring in the other edits
            // to its file without folding a newer local version into the fix.
            if journal.author.as_ref() == Some(dir)
                && let Some(version) = incorporated
                && follow["carried_version"] == version
                && follow["catch_up_blocked_conflict"] == false
                && follow["catch_up_blocked_uncommitted"] == false
                && follow["catch_up_blocked"]
                    .as_array()
                    .is_some_and(|paths| !paths.is_empty())
                && holds["held"] == false
            {
                client.json(&["sync"])?;
            }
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
