use crate::checks::Probes;
use crate::handoff;
use crate::history::{Landing, Park};
use crate::state::{Journal, Store};
use crate::trees::{self, Scope};
use aigit_plugin_kit::aigit::parse_change_dir;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Result, now};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

#[derive(Deserialize)]
pub struct Version {
    pub commit: String,
    pub base: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl Version {
    pub fn is_backfill(&self) -> bool {
        self.labels
            .get("recorded-by")
            .is_some_and(|by| by == "backfill")
    }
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
        if landing.remote.is_some() {
            journal.remote_origin |= index == 0;
            continue;
        }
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

pub fn remember_author(journal: &mut Journal, versions: &[(String, Version)]) {
    journal.author_version = versions
        .iter()
        .find(|(dir, _)| journal.author.as_ref() == Some(dir))
        .map(|(_, version)| version.commit.clone());
}

pub fn local_authors(git: &Git, client: &Client, park: &Park) -> Result<Journal> {
    let mut scope = Scope::new(git)?;
    let machine = client.request(&json!({"op":"main"}))?;
    let machine = machine["machine"].as_str().unwrap_or_default();
    let landings = park
        .parked
        .iter()
        .map(|oid| Landing::from_commit(git, oid, &mut scope, machine))
        .collect::<Result<Vec<_>>>()?;
    let mut journal = Journal::new(park);
    journal.stop = Some(park.commit.clone());
    authors(client, &landings, &mut journal)?;
    Ok(journal)
}

pub fn reconstruct(git: &Git, client: &Client, park: &Park) -> Result<Journal> {
    let mut journal = local_authors(git, client, park)?;
    let dirs = client.json(&["dirs"])?;
    for dir in dirs["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|dir| dir["dir"].as_str())
    {
        let holds = Client::new(dir).json(&["hold"])?;
        for hold in holds["holds"].as_array().into_iter().flatten() {
            if hold["key"] == hold_key(&park.id, true) {
                journal.joined.insert(dir.to_owned());
                journal.dirs.insert(dir.to_owned());
            } else if hold["key"] == hold_key(&park.id, false) {
                journal.dirs.insert(dir.to_owned());
            }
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
    park: &Park,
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
            probes.needs_hold(&trial, &park.parent, candidate, &park.checks)?
        } else {
            true
        };
        if holds {
            journal.dirs.insert(dir.clone());
        }
    }
    Ok(())
}

pub fn hold_key(id: &str, joined: bool) -> String {
    if joined {
        format!("park-{id}-joined")
    } else {
        format!("park-{id}")
    }
}

pub fn occupy(store: &Store, id: &str, journal: &mut Journal) -> Result<()> {
    let name = format!("{id}.json");
    store.save(&name, journal)?;
    for dir in &journal.dirs {
        if Path::new(dir).is_dir() {
            let key = hold_key(id, journal.joined.contains(dir));
            Client::new(dir).json(&["hold", &key, "--for", "900"])?;
        }
    }
    journal.renewed = now();
    store.save(&name, journal)
}

/// A slow compile can outlive a lease. Renew on the same worker's behalf
/// until this probe returns, then join before the worker can release a hold.
pub fn while_judging<T>(git: &Git, store: &Store, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let names = store.journal_names()?;
    if names.is_empty() {
        return run();
    }
    let renew = || -> Result<()> {
        for name in &names {
            if let Some(mut journal) = store.read::<Journal>(name)?
                && now() - journal.renewed >= 60
            {
                if journal.incoming
                    && let Some(stop) = &journal.stop
                    && let Some(main) = git.main_commit()?
                    && !git.is_ancestor(stop, &main)?
                {
                    continue;
                }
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
                    aigit_plugin_kit::warn!(code = error.code, "aigit-park：续占位失败：{error}");
                }
            }
        });
        let result = run();
        drop(end);
        let _ = renewer.join();
        result
    })
}

pub fn release(git: &Git, id: &str, journal: &Journal, catch_up: bool) -> Result<()> {
    let adopted = if let Some(repair) = &journal.repair
        && let Some(main) = git.main_commit()?
        && git.is_ancestor(&repair.candidate, &main)?
    {
        Some(&repair.versions)
    } else {
        None
    };
    let closed = handoff::close(git, id, adopted.is_none());
    crate::upgrade::clear(git, id, &journal.notified)?;
    release_dirs(id, journal, catch_up, adopted)?;
    closed
}

pub fn release_dirs(
    id: &str,
    journal: &Journal,
    catch_up: bool,
    incorporated: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<()> {
    for dir in &journal.dirs {
        if !Path::new(dir).is_dir() {
            continue;
        }
        let client = Client::new(dir);
        if journal.joined.contains(dir) {
            client.json(&["hold", "--release", &hold_key(id, true)])?;
        }
        let holds = client.json(&["hold", "--release", &hold_key(id, false)])?;
        if catch_up {
            let follow = client.json(&["publish", "--catch-up"])?;
            // Automatic follow protects edited files as a whole. Once main
            // contains this exact repair, sync can bring in the other edits
            // to its file without folding a newer local version into the fix.
            if let Some(version) = incorporated.and_then(|versions| versions.get(dir))
                && follow["carried_version"] == version.as_str()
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
    Ok(())
}
