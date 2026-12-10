//! 收别的机器的新版本：筛选待拉列表、抗单条缺失批量拉取、验基线并记进本机中心。

use crate::manifest::{ChangeEntry, Manifest, ManifestDir};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteError};
use crate::state::PeerError;
use crate::theirs::{
    OpenInfo, PeerStepFlags, TheirsResult, delete_staging_for_change, find_closed_locally,
};
use crate::{CenterConn, Repo, now, short_id};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// 挑出对端现状单里需要拉取与接收的改动，跳过已最新和本机手动关闭的改动。
pub(crate) fn collect_to_receive<'a>(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    manifest: &'a Manifest,
    open_map: &BTreeMap<String, OpenInfo>,
    staging: &BTreeMap<String, String>,
) -> std::result::Result<Vec<(&'a String, &'a String, &'a ChangeEntry)>, RemoteError> {
    let mut candidates: Vec<(&'a String, &'a String, &'a ChangeEntry)> = Vec::new();
    let mut check_closed: Vec<String> = Vec::new();
    for (cid, entry) in &manifest.changes {
        let Some(ver) = &entry.latest else {
            continue;
        };
        if let Some(info) = open_map.get(cid) {
            if info.latest.as_deref() == Some(ver.as_str()) {
                delete_staging_for_change(repo, remote_name, cid, None, staging)
                    .map_err(|e| RemoteError::RemoteError(e.message))?;
                continue;
            }
            candidates.push((cid, ver, entry));
        } else {
            check_closed.push(cid.clone());
            candidates.push((cid, ver, entry));
        }
    }
    let closed_locally = find_closed_locally(center, &check_closed, false)
        .map_err(|e| RemoteError::RemoteError(e.message))?;
    let mut to_receive = Vec::new();
    for (cid, ver, entry) in candidates {
        if closed_locally.contains(cid) {
            delete_staging_for_change(repo, remote_name, cid, None, staging)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
            continue;
        }
        to_receive.push((cid, ver, entry));
    }
    Ok(to_receive)
}

/// 批量拉取缺失版本对象并逐条核对基线、记进本机中心；单条异常记为 `peer_errors` 不挡其它条目。
#[allow(clippy::too_many_arguments)]
pub(crate) fn receive_versions(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    local_main: &str,
    machine_id: &str,
    to_receive: &[(&String, &String, &ChangeEntry)],
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
) -> std::result::Result<PeerStepFlags, RemoteError> {
    let mut flags = PeerStepFlags::default();
    let all_commits: Vec<String> = to_receive.iter().map(|(_, v, _)| (*v).clone()).collect();
    let missing: BTreeSet<String> = repo
        .missing_commits(&all_commits)
        .map_err(|e| RemoteError::RemoteError(e.message))?
        .into_iter()
        .collect();
    let specs: Vec<FetchSpec> = to_receive
        .iter()
        .filter(|(_, v, _)| missing.contains(*v))
        .map(|(cid, v, _)| FetchSpec {
            remote_ref: refs::version_ref(cid, v),
            local_ref: refs::local_remote_version_ref(remote_name, cid, v),
        })
        .collect();
    if !specs.is_empty() {
        fetch_versions_resilient(repo, remote_name, &specs)?;
    }

    for &(cid, ver, entry) in to_receive {
        receive_one_version(
            repo,
            remote_name,
            center,
            local_main,
            machine_id,
            cid,
            ver,
            entry,
            staging,
            out,
            &mut flags,
        )?;
    }
    Ok(flags)
}

#[allow(clippy::too_many_arguments)]
fn receive_one_version(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    local_main: &str,
    machine_id: &str,
    cid: &str,
    ver: &str,
    entry: &ChangeEntry,
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
    flags: &mut PeerStepFlags,
) -> std::result::Result<(), RemoteError> {
    if !repo
        .has_commit(ver)
        .map_err(|e| RemoteError::RemoteError(e.message))?
    {
        flags.retry_next = true;
        return Ok(());
    }
    let st_ref = refs::local_remote_version_ref(remote_name, cid, ver);
    let Some(base) = read_single_parent(repo, machine_id, cid, ver, out, flags) else {
        return Ok(());
    };
    let base_ok = repo
        .has_commit(&base)
        .map_err(|e| RemoteError::RemoteError(e.message))?
        && repo
            .is_ancestor(&base, local_main)
            .map_err(|e| RemoteError::RemoteError(e.message))?;
    if !base_ok {
        repo.update_ref(&st_ref, ver)
            .map_err(|e| RemoteError::RemoteError(e.message))?;
        delete_staging_for_change(repo, remote_name, cid, Some(ver), staging)
            .map_err(|e| RemoteError::RemoteError(e.message))?;
        out.waiting += 1;
        flags.waiting_main = true;
        return Ok(());
    }
    publish_to_center(
        repo,
        remote_name,
        center,
        machine_id,
        cid,
        ver,
        entry,
        &st_ref,
        staging,
        out,
        flags,
    )
}

fn read_single_parent(
    repo: &Repo,
    machine_id: &str,
    cid: &str,
    ver: &str,
    out: &mut TheirsResult,
    flags: &mut PeerStepFlags,
) -> Option<String> {
    match repo.commit_parents(ver) {
        Ok(mut p) if p.len() == 1 => Some(p.remove(0)),
        Ok(p) => {
            out.peer_errors.push(PeerError {
                machine: machine_id.to_string(),
                text: format!(
                    "机器 {} 的改动 {} 版本 {} 有 {} 个父提交（应为 1 个），已跳过",
                    short_id(machine_id),
                    short_id(cid),
                    short_id(ver),
                    p.len()
                ),
                since: now(),
            });
            flags.retry_next = true;
            None
        }
        Err(e) => {
            out.peer_errors.push(PeerError {
                machine: machine_id.to_string(),
                text: format!(
                    "读取机器 {} 改动 {} 版本 {} 失败：{}",
                    short_id(machine_id),
                    short_id(cid),
                    short_id(ver),
                    e.message
                ),
                since: now(),
            });
            flags.retry_next = true;
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_to_center(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    machine_id: &str,
    cid: &str,
    ver: &str,
    entry: &ChangeEntry,
    st_ref: &str,
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
    flags: &mut PeerStepFlags,
) -> std::result::Result<(), RemoteError> {
    let mut req = json!({
        "op": "publish",
        "change": cid,
        "commit": ver,
        "dir": ManifestDir::to_publish_dir(entry.dir.as_ref(), machine_id),
    });
    if let Some(head) = &entry.head {
        req["head"] = json!(head);
    }
    match center
        .answer(&req)
        .map_err(|e| RemoteError::RemoteError(e.message))?
    {
        Ok(_) => {
            out.published.push((cid.to_string(), ver.to_string()));
            repo.delete_ref(st_ref)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
            delete_staging_for_change(repo, remote_name, cid, None, staging)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
        }
        Err(r) if r.code == "closed" => {
            repo.delete_ref(st_ref)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
            delete_staging_for_change(repo, remote_name, cid, None, staging)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
        }
        Err(r) if r.code == "invalid" && r.data["base"].is_string() => {
            repo.update_ref(st_ref, ver)
                .map_err(|e| RemoteError::RemoteError(e.message))?;
            out.waiting += 1;
            flags.waiting_main = true;
        }
        Err(r) => {
            out.peer_errors.push(PeerError {
                machine: machine_id.to_string(),
                text: format!(
                    "收机器 {} 的改动 {} 失败（{}）：{}",
                    short_id(machine_id),
                    short_id(cid),
                    r.code,
                    r.message
                ),
                since: now(),
            });
            flags.retry_next = true;
        }
    }
    Ok(())
}

/// 优先整批拉取；只有遇到“远端某个引用已消失（`MissingRef`）”且批量大于 1 时才退回逐条跳过。
fn fetch_versions_resilient(
    repo: &Repo,
    remote_name: &str,
    specs: &[FetchSpec],
) -> std::result::Result<(), RemoteError> {
    match remote::fetch(repo, remote_name, specs) {
        Ok(()) => Ok(()),
        Err(RemoteError::MissingRef(_)) => {
            if specs.len() <= 1 {
                return Ok(());
            }
            for spec in specs {
                match remote::fetch(repo, remote_name, std::slice::from_ref(spec)) {
                    Ok(()) | Err(RemoteError::MissingRef(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}
