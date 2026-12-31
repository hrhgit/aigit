//! 别人的现状单：收下才算数。
//!
//! 全包唯一一处拉取与校验对端现状单：
//! 1. 拉到 `refs/aigit/remote/<r>/seen/machines/<m>`（上次在远端上看见的）；
//! 2. 验过格式、`seq` 比手里已收下那份大，才挪进 `refs/aigit/remote/<r>/machines/<m>`（收下的）；
//! 3. 远端上没有了的删掉 `seen`，收下的留着不动；
//! 4. 没有“先覆盖再回滚”，任何中断都不会让旧单或坏单污染已收下的抄本。

use crate::manifest::{self, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteRefs, SyncError};
use crate::state::PeerError;
use crate::{Repo, Result, now, short_id};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// 规划对端现状单拉取的结果（供单次合并 `git fetch` 与本地校验两阶段使用）。
#[derive(Debug, Default)]
pub struct PeerFetchPlan {
    pub specs: Vec<FetchSpec>,
    pub accepted: BTreeMap<String, String>,
    pub vanished: Vec<String>,
    /// 对象已在本地对象库中、无需再拉取而只需补写 `seen` 引用的 `(machine_id, oid)`。
    pub local_seen_updates: Vec<(String, String)>,
}

/// 同步对端现状单后的结果。
#[derive(Debug, Default)]
pub struct PeerSyncOutcome {
    /// 已收下的对端现状单提交号映射（`machine_id -> accepted_oid`）。
    pub accepted: BTreeMap<String, String>,
    /// 本步已解析的现状单对象缓存（`oid -> ParsedManifest`），供后续步骤复用、避免重复 `cat-file`。
    pub parsed_cache: BTreeMap<String, ParsedManifest>,
    /// 远端现状单解析失败的机器错误（不挡其它机器）。
    pub peer_errors: Vec<PeerError>,
}

/// 第 1 阶段：找出需要拉入 `seen` 的对端现状单与远端上已消失的机器（不发远端命令、不删本地引用）。
pub fn plan_peer_fetches(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    reuse_fetched_objects: bool,
) -> Result<PeerFetchPlan> {
    let seen_prefix = refs::local_seen_machines_prefix(remote_name);
    let acc_prefix = refs::local_remote_machines_prefix(remote_name);
    let raw = repo.list_refs_many(&[&seen_prefix, &acc_prefix])?;

    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut accepted: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in raw {
        if let Some(m) = refs::parse_prefixed_machine(&seen_prefix, &refname) {
            seen.insert(m.to_string(), oid);
        } else if let Some(m) = refs::parse_prefixed_machine(&acc_prefix, &refname) {
            accepted.insert(m.to_string(), oid);
        }
    }

    let vanished: Vec<String> = seen
        .keys()
        .filter(|m| m.as_str() != self_machine && !remote_refs.machines.contains_key(*m))
        .cloned()
        .collect();

    let check_oids: Vec<String> = remote_refs
        .machines
        .iter()
        .filter(|(m, r_oid)| {
            m.as_str() != self_machine
                && (reuse_fetched_objects
                    || seen.get(*m).map(String::as_str) == Some(r_oid.as_str()))
        })
        .map(|(_, oid)| oid.clone())
        .collect();
    let missing: BTreeSet<String> = repo.missing_commits(&check_oids)?.into_iter().collect();

    let mut specs = Vec::new();
    let mut local_seen_updates = Vec::new();
    for (m, r_oid) in &remote_refs.machines {
        if m == self_machine {
            continue;
        }
        let same_seen = seen.get(m).map(String::as_str) == Some(r_oid.as_str());
        let has_commit = (same_seen || reuse_fetched_objects) && !missing.contains(r_oid);
        if same_seen && has_commit {
            continue;
        }
        if reuse_fetched_objects && has_commit {
            local_seen_updates.push((m.clone(), r_oid.clone()));
        } else {
            specs.push(FetchSpec {
                remote_ref: refs::machine_ref(m),
                local_ref: refs::local_seen_machine_ref(remote_name, m),
            });
        }
    }
    Ok(PeerFetchPlan {
        specs,
        accepted,
        vanished,
        local_seen_updates,
    })
}

/// 第 2 阶段：在拉取成功后清理远端已消失机器的 `seen`，并逐台校验格式与 `seq` 挪进 `accepted`。
pub fn finish_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    mut plan: PeerFetchPlan,
) -> Result<PeerSyncOutcome> {
    for (m, oid) in &plan.local_seen_updates {
        let sref = refs::local_seen_machine_ref(remote_name, m);
        repo.update_ref(&sref, oid)?;
    }
    for m in &plan.vanished {
        let sref = refs::local_seen_machine_ref(remote_name, m);
        repo.delete_ref(&sref)?;
    }
    let mut parsed_cache = BTreeMap::new();
    let peer_errors = promote_seen_peers(
        repo,
        remote_name,
        self_machine,
        remote_refs,
        &mut plan.accepted,
        &mut parsed_cache,
    )?;
    Ok(PeerSyncOutcome {
        accepted: plan.accepted,
        parsed_cache,
        peer_errors,
    })
}

/// 同步全部对端机器的现状单：`forget` 等需要单独同步对端现状单的路径调用此封装。
pub fn sync_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> std::result::Result<PeerSyncOutcome, SyncError> {
    let plan = plan_peer_fetches(repo, remote_name, self_machine, remote_refs, false)?;
    remote::fetch(repo, remote_name, &plan.specs, timeout)?;
    Ok(finish_peers(
        repo,
        remote_name,
        self_machine,
        remote_refs,
        plan,
    )?)
}

fn promote_seen_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    accepted: &mut BTreeMap<String, String>,
    parsed_cache: &mut BTreeMap<String, ParsedManifest>,
) -> Result<Vec<PeerError>> {
    let changed: Vec<(&String, &String)> = remote_refs
        .machines
        .iter()
        .filter(|(m, r_oid)| {
            m.as_str() != self_machine
                && accepted.get(*m).map(String::as_str) != Some(r_oid.as_str())
        })
        .collect();
    if changed.is_empty() {
        return Ok(Vec::new());
    }

    // 批量读出本轮变了的对端新单和旧抄本，避免多台同时变化时逐台起 cat-file。
    let mut oids_to_read: Vec<&str> = Vec::new();
    let mut seen_oids: BTreeSet<&str> = BTreeSet::new();
    for (m, r_oid) in &changed {
        if seen_oids.insert(r_oid.as_str()) {
            oids_to_read.push(r_oid.as_str());
        }
        if let Some(cur_oid) = accepted.get(*m)
            && seen_oids.insert(cur_oid.as_str())
        {
            oids_to_read.push(cur_oid.as_str());
        }
    }
    let batch = manifest::read_commits_batch(repo, &oids_to_read)?;
    let read_results: BTreeMap<String, Result<ParsedManifest>> = oids_to_read
        .into_iter()
        .map(str::to_string)
        .zip(batch)
        .collect();

    let mut peer_errors = Vec::new();
    let ts = now();
    for (m, r_oid) in changed {
        let incoming = match read_results.get(r_oid) {
            Some(Ok(p)) => p.clone(),
            Some(Err(e)) => {
                peer_errors.push(PeerError {
                    machine: m.clone(),
                    text: format!(
                        "机器 {} 的远端现状单无法解析（已保留旧抄本）：{}",
                        short_id(m),
                        e.message
                    ),
                    since: ts,
                    code: None,
                });
                continue;
            }
            None => continue,
        };
        // 不支持的单子只留在 seen 供报警和拒绝注销。不能让它顶掉有效事实，
        // 更不能把读不懂的来源当成已经撤回了全部事实。
        if matches!(incoming, ParsedManifest::UnsupportedFormat { .. }) {
            parsed_cache.insert(r_oid.clone(), incoming);
            continue;
        }
        // 本地旧抄本损坏时允许合法新单替换，不永久卡死。
        let current = accepted
            .get(m)
            .and_then(|cur_oid| read_results.get(cur_oid)?.as_ref().ok().cloned());
        if manifest::is_newer(&incoming, current.as_ref()) {
            if let ParsedManifest::Active(record) = &incoming
                && let Err(error) = record.restore_facts(repo)
            {
                peer_errors.push(PeerError {
                    machine: m.clone(),
                    text: format!(
                        "机器 {} 的事实无法还原（已保留旧抄本）：{}",
                        short_id(m),
                        error.message
                    ),
                    since: ts,
                    code: None,
                });
                continue;
            }
            let acc_ref = refs::local_remote_machine_ref(remote_name, m);
            repo.update_ref(&acc_ref, r_oid)?;
            accepted.insert(m.clone(), r_oid.clone());
            parsed_cache.insert(r_oid.clone(), incoming);
        } else if let Some(cur_oid) = accepted.get(m)
            && let Some(cur) = current
        {
            parsed_cache.insert(cur_oid.clone(), cur);
        }
    }
    Ok(peer_errors)
}
