//! 每个只拉来源只提供对象。把同一机器的多条路径归并后，再交给共用的
//! seen / accepted / applied 流程。主分支、自己的远端回执、推送目的地只由主远端提供。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::remote::{self, RemoteRefs};
use crate::state::State;
use crate::{MainInfo, Repo, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub machines: usize,
    pub selected: Vec<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

pub(crate) type Sheets = BTreeMap<String, Result<ParsedManifest>>;

pub(crate) struct Discovery {
    pub sheets: Sheets,
    pub fetched: bool,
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
                    scope.spawn(move || {
                        remote::ask(repo, name, &main.branch, cfg.remote_timeout_duration())
                    }),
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
    let mut extras_by_name = Vec::new();
    for (name, result) in extras {
        let mut status = SourceStatus::default();
        match result {
            Ok(mut other) => {
                other.machines.remove(&main.machine);
                status.machines = other.machines.len();
                extras_by_name.push((name, other.main));
                candidates.extend(other.machines.into_iter().map(|(id, oid)| (name, id, oid)));
            }
            Err(e) => source_error(&mut status, e),
        }
        state.sources.insert(name.clone(), status);
    }

    let mut routes = BTreeMap::new();
    let mut sheets = Sheets::new();
    let fetched = !extras_by_name.is_empty();
    if fetched {
        let mut wants = BTreeMap::<&str, Vec<&String>>::new();
        for (name, head) in &extras_by_name {
            wants.entry(name).or_default().extend(head);
        }
        for (name, _, oid) in &candidates {
            wants.entry(name).or_default().push(oid);
        }
        // 优先用能提供最多缺件的来源。其余来源只领还没人取的对象。
        let mut batches = vec![(primary, primary_ids(&refs, cfg.versions).collect())];
        batches.extend(
            extras_by_name
                .iter()
                .map(|(name, _)| (name.as_str(), wants.remove(name.as_str()).unwrap())),
        );
        let failures = fetch_sources(repo, cfg, batches)?;
        if let Some(e) = failures.get(primary) {
            primary_error = Some(e.clone());
            refs = RemoteRefs::default();
        }
        for (name, _) in extras_by_name {
            if let Some(e) = failures.get(name.as_str()) {
                source_error(state.sources.get_mut(name).unwrap(), e.clone());
            }
        }
        candidates.retain(|(name, _, _)| state.sources[*name].error_code.is_none());
        let ids = candidates
            .iter()
            .flat_map(|(_, machine, oid)| {
                std::iter::once(oid.clone()).chain(refs.machines.get(machine).cloned())
            })
            .collect::<Vec<_>>();
        sheets = manifest::read_commits_map(repo, &ids)?;
        select(&sheets, &mut refs, candidates, &mut routes, state);
    }
    Ok(Discovery {
        refs,
        primary_error,
        routes,
        sheets,
        fetched,
    })
}

fn source_error(status: &mut SourceStatus, e: remote::RemoteError) {
    let err = e.into_error();
    status.error_code = Some(err.code.to_string());
    status.error = Some(err.message);
}

pub(crate) fn primary_ids(refs: &RemoteRefs, versions: bool) -> impl Iterator<Item = &String> {
    refs.main
        .iter()
        .chain(refs.machines.values().filter(move |_| versions))
}

pub(crate) fn missing_objects<'a>(
    repo: &Repo,
    ids: impl Iterator<Item = &'a String>,
) -> Result<Vec<String>> {
    let ids: BTreeSet<_> = ids.collect();
    repo.missing_commits(&ids.into_iter().cloned().collect::<Vec<_>>())
}

fn fetch_sources<'a>(
    repo: &Repo,
    cfg: &Config,
    batches: Vec<(&'a str, Vec<&String>)>,
) -> Result<BTreeMap<&'a str, remote::RemoteError>> {
    let mut missing: BTreeSet<_> = missing_objects(
        repo,
        batches.iter().flat_map(|(_, ids)| ids.iter().copied()),
    )?
    .into_iter()
    .collect();
    let mut failures = BTreeMap::new();
    while !missing.is_empty() {
        let mut available: Vec<_> = batches
            .iter()
            .filter(|(name, _)| !failures.contains_key(name))
            .collect();
        available.sort_by_cached_key(|(_, ids)| {
            std::cmp::Reverse(
                ids.iter()
                    .filter(|oid| missing.contains(**oid))
                    .collect::<BTreeSet<_>>()
                    .len(),
            )
        });
        let jobs: Vec<_> = available
            .into_iter()
            .filter_map(|(name, wants)| {
                let ids: Vec<_> = wants
                    .iter()
                    .filter(|oid| missing.remove(**oid))
                    .map(|oid| (*oid).clone())
                    .collect();
                (!ids.is_empty()).then_some((*name, ids))
            })
            .collect();
        if jobs.is_empty() {
            break;
        }
        let results = std::thread::scope(|scope| {
            let tasks: Vec<_> = jobs
                .iter()
                .map(|(name, ids)| {
                    scope.spawn(|| {
                        remote::fetch_round(repo, name, ids, cfg.remote_timeout_duration())
                    })
                })
                .collect();
            tasks
                .into_iter()
                .map(|task| task.join().expect("fetch source"))
                .collect::<Vec<_>>()
        });
        let mut uncertain = Vec::new();
        for ((name, ids), result) in jobs.into_iter().zip(results) {
            if let Err(e) = result {
                failures.insert(name, e);
                uncertain.extend(ids);
            }
        }
        // 一批分多次拉或回信丢失时，已落盘的对象仍可供其它来源复用。
        missing.extend(repo.missing_commits(&uncertain)?);
    }
    Ok(failures)
}

fn select(
    parsed: &Sheets,
    refs: &mut RemoteRefs,
    candidates: Vec<(&String, String, String)>,
    routes: &mut BTreeMap<String, String>,
    state: &mut State,
) {
    let get = |oid: &String| parsed.get(oid).and_then(|r| r.as_ref().ok());
    for (name, machine, oid) in candidates {
        let Some(incoming) = get(&oid) else {
            let status = state.sources.get_mut(name).unwrap();
            status.error_code = Some("manifest".into());
            status.error = Some(format!("无法读取机器 {machine} 的现状单 {oid}"));
            continue;
        };
        if !crate::peer_sync::belongs_to(incoming, &machine) {
            let status = state.sources.get_mut(name).unwrap();
            status.error_code = Some("manifest".into());
            status.error = Some(format!("机器 {machine} 的现状单归属不符"));
            continue;
        }
        let current = refs
            .machines
            .get(&machine)
            .and_then(get)
            .filter(|sheet| crate::peer_sync::belongs_to(sheet, &machine));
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
}
