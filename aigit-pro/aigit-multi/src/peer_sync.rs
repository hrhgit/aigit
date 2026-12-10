//! 别人的现状单：收下才算数。
//!
//! 全包唯一一处拉取与校验对端现状单：
//! 1. 拉到 `refs/aigit/remote/<r>/seen/machines/<m>`（上次在远端上看见的）；
//! 2. 验过格式、`seq` 比手里已收下那份大，才挪进 `refs/aigit/remote/<r>/machines/<m>`（收下的）；
//! 3. 远端上没有了的删掉 `seen`，收下的留着不动；
//! 4. 没有“先覆盖再回滚”，任何中断都不会让旧单或坏单污染已收下的抄本。

use crate::manifest::{self, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteError, RemoteRefs};
use crate::state::PeerError;
use crate::{Repo, now, short_id};
use std::collections::BTreeMap;

/// 同步对端现状单后的结果。
#[derive(Debug, Default)]
pub struct PeerSyncOutcome {
    /// 已收下的对端现状单提交号映射（`machine_id -> accepted_oid`）。
    pub accepted: BTreeMap<String, String>,
    /// 远端现状单解析失败的机器错误（不挡其它机器）。
    pub peer_errors: Vec<PeerError>,
}

/// 同步全部对端机器的现状单：`round`、`forget` 等所有需要读对端现状单的路径统一调这一个函数。
pub fn sync_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
) -> std::result::Result<PeerSyncOutcome, RemoteError> {
    let seen_prefix = refs::local_seen_machines_prefix(remote_name);
    let acc_prefix = refs::local_remote_machines_prefix(remote_name);
    let seen_raw = repo
        .list_refs(&seen_prefix)
        .map_err(|e| RemoteError::RemoteError(e.message))?;
    let acc_raw = repo
        .list_refs(&acc_prefix)
        .map_err(|e| RemoteError::RemoteError(e.message))?;

    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in seen_raw {
        if let Some(m) = refs::parse_prefixed_machine(&seen_prefix, &refname) {
            seen.insert(m.to_string(), oid);
        }
    }
    let mut accepted: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in acc_raw {
        if let Some(m) = refs::parse_prefixed_machine(&acc_prefix, &refname) {
            accepted.insert(m.to_string(), oid);
        }
    }

    // 1. 远端上没有了的机器：删掉 seen，收下的留着不动。
    for m in seen.keys() {
        if m == self_machine || remote_refs.machines.contains_key(m) {
            continue;
        }
        let sref = refs::local_seen_machine_ref(remote_name, m);
        repo.delete_ref(&sref)
            .map_err(|e| RemoteError::RemoteError(e.message))?;
    }

    // 2. 远端上的值与 seen 不一样的（或本地缺提交对象的），拉进 seen。
    let mut specs = Vec::new();
    for (m, r_oid) in &remote_refs.machines {
        if m == self_machine {
            continue;
        }
        let same_seen = seen.get(m).map(String::as_str) == Some(r_oid.as_str());
        let has_obj = same_seen
            && repo
                .has_commit(r_oid)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
        if !has_obj {
            specs.push(FetchSpec {
                remote_ref: refs::machine_ref(m),
                local_ref: refs::local_seen_machine_ref(remote_name, m),
            });
        }
    }
    remote::fetch(repo, remote_name, &specs)?;

    // 3. 逐台校验格式与 seq，只把合法且更新的挪进 accepted。
    let peer_errors =
        promote_seen_peers(repo, remote_name, self_machine, remote_refs, &mut accepted)?;

    Ok(PeerSyncOutcome {
        accepted,
        peer_errors,
    })
}

fn promote_seen_peers(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    accepted: &mut BTreeMap<String, String>,
) -> std::result::Result<Vec<PeerError>, RemoteError> {
    let mut peer_errors = Vec::new();
    let ts = now();
    for (m, r_oid) in &remote_refs.machines {
        if m == self_machine || accepted.get(m).map(String::as_str) == Some(r_oid.as_str()) {
            continue;
        }
        let incoming = match manifest::read_commit(repo, r_oid) {
            Ok(p) => p,
            Err(e) => {
                peer_errors.push(PeerError {
                    machine: m.clone(),
                    text: format!(
                        "机器 {} 的远端现状单无法解析（已保留旧抄本）：{}",
                        short_id(m),
                        e.message
                    ),
                    since: ts,
                });
                continue;
            }
        };
        // 本地旧抄本损坏时允许合法新单替换，不永久卡死。
        let current: Option<ParsedManifest> = accepted
            .get(m)
            .and_then(|cur_oid| manifest::read_commit(repo, cur_oid).ok());
        if manifest::is_newer(&incoming, current.as_ref()) {
            let acc_ref = refs::local_remote_machine_ref(remote_name, m);
            repo.update_ref(&acc_ref, r_oid)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
            accepted.insert(m.clone(), r_oid.clone());
        }
    }
    Ok(peer_errors)
}
