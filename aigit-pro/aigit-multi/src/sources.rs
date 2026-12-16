//! 每个只拉来源只提供对象。把同一机器的多条路径归并后，再交给共用的
//! seen / accepted / applied 流程。主分支、自己的远端回执、推送目的地只由主远端提供。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::remote::{self, RemoteRefs, SyncError};
use crate::state::State;
use crate::{MainInfo, Repo, Result, refs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub machines: usize,
    pub selected: Vec<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

pub(crate) struct Discovery {
    pub refs: RemoteRefs,
    pub primary_error: Option<remote::RemoteError>,
    pub routes: BTreeMap<String, String>,
}

pub(crate) fn discover(
    repo: &Repo,
    cfg: &Config,
    main: &MainInfo,
    prefetched: Option<RemoteRefs>,
    state: &mut State,
) -> Result<Discovery> {
    let primary = cfg.require_remote()?;
    let names = if cfg.versions {
        cfg.also.as_slice()
    } else {
        &[]
    };
    let (asked, extras) = std::thread::scope(|scope| {
        let tasks: Vec<_> = names
            .iter()
            .map(|name| {
                (
                    name,
                    scope.spawn(move || read_source(repo, name, cfg, main)),
                )
            })
            .collect();
        let asked = match prefetched {
            Some(refs) => Ok(refs),
            None if cfg.check.is_some() => remote::ask_with_candidate(
                repo,
                primary,
                &main.branch,
                &main.machine,
                cfg.remote_timeout_duration(),
            ),
            None => remote::ask(repo, primary, &main.branch, cfg.remote_timeout_duration()),
        };
        let extras: Vec<_> = tasks
            .into_iter()
            .map(|(name, task)| (name, task.join().expect("read-only source")))
            .collect();
        (asked, extras)
    });
    let (mut refs, mut primary_error) = match asked {
        Ok(refs) => (refs, None),
        Err(e) => (RemoteRefs::default(), Some(e)),
    };
    state.sources.clear();
    let mut candidates = Vec::new();
    for (name, result) in extras {
        let mut status = SourceStatus::default();
        match result {
            Ok(other) => {
                status.machines = other.machines.len();
                candidates.extend(other.machines.into_iter().map(|(id, oid)| (name, id, oid)));
            }
            Err(e) => {
                let err = e.into_error();
                status.error_code = Some(err.code.to_string());
                status.error = Some(err.message);
            }
        }
        state.sources.insert(name.clone(), status);
    }

    let mut routes = BTreeMap::new();
    if !candidates.is_empty() {
        // 只有同一机器经两路送来不同单时，才需要提前拉主远端的那一份。
        let competing: BTreeMap<_, _> = candidates
            .iter()
            .filter_map(|(_, id, oid)| {
                let other = refs.machines.get(id)?;
                (oid != other).then(|| (id.clone(), other.clone()))
            })
            .collect();
        if let Err(e) = fetch_sheets(repo, primary, cfg, &competing) {
            match e {
                SyncError::Local(e) => return Err(e),
                SyncError::Remote(e) => {
                    primary_error = Some(e);
                    refs = RemoteRefs::default();
                }
            }
        }
        select(repo, &mut refs, candidates, &mut routes, state)?;
    }
    Ok(Discovery {
        refs,
        primary_error,
        routes,
    })
}

fn read_source(
    repo: &Repo,
    name: &str,
    cfg: &Config,
    main: &MainInfo,
) -> std::result::Result<RemoteRefs, SyncError> {
    let timeout = cfg.remote_timeout_duration();
    let mut refs = remote::ask(repo, name, &main.branch, timeout)?;
    refs.machines.remove(&main.machine);
    let mut objects = missing_sheets(repo, &refs.machines)?;
    if let Some(commit) = &refs.main
        && !repo.has_commit(commit)?
    {
        objects.push(refs::remote_main_ref(&main.branch));
    }
    remote::fetch_objects(repo, name, &objects, timeout)?;
    Ok(refs)
}

fn missing_sheets(repo: &Repo, sheets: &BTreeMap<String, String>) -> Result<Vec<String>> {
    let missing = repo.missing_commits(&sheets.values().cloned().collect::<Vec<_>>())?;
    Ok(sheets
        .iter()
        .filter(|(_, oid)| missing.contains(oid))
        .map(|(id, _)| refs::machine_ref(id))
        .collect())
}

fn fetch_sheets(
    repo: &Repo,
    name: &str,
    cfg: &Config,
    sheets: &BTreeMap<String, String>,
) -> std::result::Result<(), SyncError> {
    let objects = missing_sheets(repo, sheets)?;
    Ok(remote::fetch_objects(
        repo,
        name,
        &objects,
        cfg.remote_timeout_duration(),
    )?)
}

fn select(
    repo: &Repo,
    refs: &mut RemoteRefs,
    candidates: Vec<(&String, String, String)>,
    routes: &mut BTreeMap<String, String>,
    state: &mut State,
) -> Result<()> {
    let mut ids = Vec::new();
    for (_, machine, oid) in &candidates {
        ids.push(oid.clone());
        ids.extend(refs.machines.get(machine).cloned());
    }
    ids.sort();
    ids.dedup();
    let parsed = manifest::read_commits_map(repo, &ids)?;
    let get = |oid: &String| parsed.get(oid).and_then(|r| r.as_ref().ok());
    for (name, machine, oid) in candidates {
        let Some(incoming) = get(&oid) else {
            let status = state.sources.get_mut(name).unwrap();
            status.error_code = Some("manifest".into());
            status.error = Some(format!("无法读取机器 {machine} 的现状单 {oid}"));
            continue;
        };
        let current = refs.machines.get(&machine).and_then(get);
        if matches!(incoming, ParsedManifest::UnsupportedFormat { .. }) {
            let status = state.sources.get_mut(name).unwrap();
            status.error_code = Some("format".into());
            status.error = Some(format!("机器 {machine} 的现状单格式不支持"));
            continue;
        }
        if manifest::is_newer(incoming, current) {
            routes.insert(machine.clone(), name.clone());
            refs.machines.insert(machine, oid);
        }
    }
    for (id, name) in routes {
        state
            .sources
            .get_mut(name)
            .unwrap()
            .selected
            .push(id.clone());
    }
    Ok(())
}
