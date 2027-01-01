//! 别人的现状单：收下才算数。
//!
//! 对端现状单共用这一套校验和收下规则：
//! 1. 对象到齐后记到 `refs/aigit/remote/<r>/seen/machines/<m>`（上次在远端上看见的）；
//! 2. 验过格式、归属和事实，且 `seq` 比手里已收下那份大，才挪进 `refs/aigit/remote/<r>/machines/<m>`（收下的）；
//! 3. 远端上没有了的删掉 `seen`，收下的留着不动；
//! 4. 没有“先覆盖再回滚”，任何中断都不会让旧单或坏单污染已收下的抄本。

use crate::manifest::{self, ParsedManifest};
use crate::refs;
use crate::remote::{self, RemoteRefs, SyncError};
use crate::sources::Sheets;
use crate::state::PeerError;
use crate::tracking::{Tracking, Updates};
use crate::{Repo, Result, now, short_id};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Default)]
pub struct PeerSyncOutcome {
    pub accepted: BTreeMap<String, String>,
    pub parsed_cache: BTreeMap<String, ParsedManifest>,
    pub peer_errors: Vec<PeerError>,
}

pub(crate) fn plan_seen(
    remote: &str,
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
    updates: &mut Updates,
) {
    for (machine, oid) in old {
        if !new.contains_key(machine) {
            updates.set(
                &refs::local_seen_machine_ref(remote, machine),
                Some(oid),
                None,
            );
        }
    }
    for (machine, oid) in new {
        updates.set(
            &refs::local_seen_machine_ref(remote, machine),
            old.get(machine).map(String::as_str),
            Some(oid),
        );
    }
}

pub(crate) fn belongs_to(sheet: &ParsedManifest, machine: &str) -> bool {
    match sheet {
        ParsedManifest::Active(sheet) => sheet.machine == machine,
        ParsedManifest::Forgotten(sheet) => sheet.machine == machine,
        ParsedManifest::UnsupportedFormat { .. } => true,
    }
}

pub(crate) fn read_sheets<'a>(
    repo: &Repo,
    incoming: &'a BTreeMap<String, String>,
    accepted: &'a BTreeMap<String, String>,
    own: impl Iterator<Item = &'a String>,
    sheets: &mut Sheets,
) -> Result<()> {
    let ids: Vec<_> = incoming
        .values()
        .chain(accepted.values())
        .chain(own)
        .filter(|oid| !sheets.contains_key(*oid))
        .cloned()
        .collect();
    sheets.extend(manifest::read_commits_map(repo, &ids)?);
    Ok(())
}

/// 注销等独立入口也走同样的 seen、身份和序号核对。
pub fn sync_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> std::result::Result<PeerSyncOutcome, SyncError> {
    let mut tracking = Tracking::read(repo, remote_name, None, true)?;
    tracking.seen.remove(self_machine);
    tracking.accepted.remove(self_machine);
    let mut machines = remote_refs.machines.clone();
    machines.remove(self_machine);
    let ids = machines
        .values()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let missing = repo.missing_commits(&ids.into_iter().collect::<Vec<_>>())?;
    remote::fetch_round(repo, remote_name, &missing, timeout)?;
    let mut seen = Updates::default();
    plan_seen(remote_name, &tracking.seen, &machines, &mut seen);
    seen.write(repo)?;
    let mut sheets = Sheets::new();
    read_sheets(
        repo,
        &machines,
        &tracking.accepted,
        std::iter::empty(),
        &mut sheets,
    )?;
    let mut accepted = Updates::default();
    let peers = accept_peers(
        repo,
        remote_name,
        &machines,
        tracking.accepted,
        sheets,
        &mut accepted,
    );
    accepted.write(repo)?;
    Ok(peers)
}

pub(crate) fn accept_peers(
    repo: &Repo,
    remote_name: &str,
    incoming_refs: &BTreeMap<String, String>,
    mut accepted: BTreeMap<String, String>,
    read_results: Sheets,
    updates: &mut Updates,
) -> PeerSyncOutcome {
    let mut parsed_cache = BTreeMap::new();
    let mut peer_errors = Vec::new();
    let ts = now();
    let candidates = incoming_refs
        .iter()
        .filter(|(machine, oid)| accepted.get(*machine) != Some(*oid))
        .filter_map(|(machine, oid)| match read_results.get(oid) {
            Some(Ok(ParsedManifest::Active(record))) if &record.machine == machine => {
                Some(record.as_ref())
            }
            _ => None,
        });
    let mut facts = manifest::FactReader::for_manifests(repo, candidates);
    for (m, r_oid) in incoming_refs {
        let incoming = match read_results.get(r_oid) {
            Some(Ok(p)) if belongs_to(p, m) => p,
            Some(Ok(_)) => {
                peer_errors.push(PeerError {
                    machine: m.clone(),
                    text: format!("机器 {} 的远端现状单归属不符", short_id(m)),
                    since: ts,
                    code: None,
                });
                continue;
            }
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
        if accepted.get(m) == Some(r_oid)
            || matches!(incoming, ParsedManifest::UnsupportedFormat { .. })
        {
            continue;
        }
        // 本地旧抄本损坏时允许合法新单替换，不永久卡死。
        let old = accepted.get(m);
        let current = old
            .and_then(|oid| read_results.get(oid)?.as_ref().ok())
            .filter(|sheet| belongs_to(sheet, m));
        if manifest::is_newer(incoming, current) {
            if let ParsedManifest::Active(record) = incoming
                && let Err(error) = facts.restore_all(record)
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
            updates.set(&acc_ref, old.map(String::as_str), Some(r_oid));
            accepted.insert(m.clone(), r_oid.clone());
        }
    }
    // 老抄本也要按机器号使用。同一份对象可以在正确的来源下继续用。
    accepted.retain(|machine, oid| {
        !read_results.get(oid).is_some_and(|result| {
            result
                .as_ref()
                .is_ok_and(|sheet| !belongs_to(sheet, machine))
        })
    });
    // 供后续按 accepted 查事实、草稿和统计，也让注销能判断 seen 是否是未知格式。
    for (oid, result) in read_results {
        if let Ok(sheet) = result {
            parsed_cache.insert(oid, sheet);
        }
    }
    PeerSyncOutcome {
        accepted,
        parsed_cache,
        peer_errors,
    }
}
