//! 收别的机器的新版本：筛选待拉列表、抗单条缺失批量拉取、验基线并记进本机中心。

use crate::manifest::{self, ChangeEntry, Manifest, ManifestDir, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, SyncError};
use crate::state::PeerError;
use crate::theirs::{PeerApplyCtx, PeerStepFlags, TheirsResult, find_closed_locally};
use crate::{CenterConn, Repo, Result, now, short_id};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// 待接收的一条对端版本（已拥有数据，便于跨多台对端合并成一次 `git fetch`）。
pub(crate) struct PendingVersion {
    pub(crate) cid: String,
    pub(crate) ver: String,
    pub(crate) entry: ChangeEntry,
}

/// 核对版本提交的唯一基线是否已在本机主干历史里（`theirs_receive` 与 `status` 共用）：
/// - `Ok(Some(base))`：是单父提交但基线 `base` 尚未进入 `local_main`（即 `waiting`）；
/// - `Ok(None)`：基线已在主干里，或非单父提交。
pub(crate) fn waiting_base_on_main(
    repo: &Repo,
    local_main: &str,
    commit: &str,
) -> Result<Option<String>> {
    let parents = repo.commit_parents(commit)?;
    if parents.len() != 1 {
        return Ok(None);
    }
    let base = parents.into_iter().next().expect("single parent");
    if repo.is_reachable_ancestor(&base, local_main)? {
        Ok(None)
    } else {
        Ok(Some(base))
    }
}

/// 挑出对端现状单里需要拉取与接收的改动，跳过已最新和本机手动关闭的改动。
pub(crate) fn collect_to_receive(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    manifest: &Manifest,
) -> Result<Vec<PendingVersion>> {
    let mut candidates: Vec<PendingVersion> = Vec::new();
    let mut check_closed: Vec<String> = Vec::new();
    for (cid, entry) in &manifest.changes {
        let Some(ver) = &entry.latest else {
            continue;
        };
        if let Some(info) = pctx.open_map.get(cid) {
            if info.latest.as_deref() == Some(ver.as_str()) {
                delete_staging_for_change(pctx.repo, pctx.remote_name, cid, None, &pctx.staging)?;
                continue;
            }
            candidates.push(PendingVersion {
                cid: cid.clone(),
                ver: ver.clone(),
                entry: entry.clone(),
            });
        } else {
            check_closed.push(cid.clone());
            candidates.push(PendingVersion {
                cid: cid.clone(),
                ver: ver.clone(),
                entry: entry.clone(),
            });
        }
    }
    let closed_locally = find_closed_locally(center, &check_closed, false)?;
    let mut to_receive = Vec::new();
    for item in candidates {
        if closed_locally.contains(&item.cid) {
            delete_staging_for_change(pctx.repo, pctx.remote_name, &item.cid, None, &pctx.staging)?;
            continue;
        }
        to_receive.push(item);
    }
    Ok(to_receive)
}

/// 把本轮所有对端机器缺失的版本合并成一次 `git fetch` 拉下来（遇 `MissingRef` 退回逐条跳过）。
pub(crate) fn fetch_missing_versions(
    repo: &Repo,
    remote_name: &str,
    items: &[(&str, &str)],
    timeout: Option<Duration>,
) -> std::result::Result<(), SyncError> {
    if items.is_empty() {
        return Ok(());
    }
    let all_commits: Vec<String> = items.iter().map(|(_, v)| (*v).to_string()).collect();
    let missing: BTreeSet<String> = repo.missing_commits(&all_commits)?.into_iter().collect();
    let mut seen_refs: BTreeSet<String> = BTreeSet::new();
    let mut specs = Vec::new();
    for &(cid, ver) in items {
        if !missing.contains(ver) {
            continue;
        }
        let remote_ref = refs::version_ref(cid, ver);
        if seen_refs.insert(remote_ref.clone()) {
            specs.push(FetchSpec {
                remote_ref,
                local_ref: refs::local_remote_version_ref(remote_name, cid, ver),
            });
        }
    }
    remote::fetch_resilient(repo, remote_name, &specs, timeout)?;
    Ok(())
}

/// 逐条核对已拉取版本的基线并记进本机中心；单条异常记为 `peer_errors` 不挡其它条目。
pub(crate) fn apply_received_versions(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    to_receive: &[PendingVersion],
    out: &mut TheirsResult,
) -> Result<PeerStepFlags> {
    let mut flags = PeerStepFlags::default();
    for item in to_receive {
        receive_one_version(pctx, center, machine_id, item, out, &mut flags)?;
    }
    Ok(flags)
}

fn receive_one_version(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    item: &PendingVersion,
    out: &mut TheirsResult,
    flags: &mut PeerStepFlags,
) -> Result<()> {
    let cid = item.cid.as_str();
    let ver = item.ver.as_str();
    if !pctx.repo.has_commit(ver)? {
        flags.retry_next = true;
        return Ok(());
    }
    let st_ref = refs::local_remote_version_ref(pctx.remote_name, cid, ver);
    let Some(base) = read_single_parent(pctx.repo, machine_id, cid, ver, out, flags) else {
        return Ok(());
    };
    if !pctx.repo.is_reachable_ancestor(&base, pctx.local_main)? {
        pctx.repo.update_ref(&st_ref, ver)?;
        delete_staging_for_change(pctx.repo, pctx.remote_name, cid, Some(ver), &pctx.staging)?;
        out.waiting += 1;
        flags.waiting_main = true;
        return Ok(());
    }
    publish_to_center(pctx, center, machine_id, item, &st_ref, out, flags)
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

fn publish_to_center(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    item: &PendingVersion,
    st_ref: &str,
    out: &mut TheirsResult,
    flags: &mut PeerStepFlags,
) -> Result<()> {
    let cid = item.cid.as_str();
    let ver = item.ver.as_str();
    let mut req = json!({
        "op": "publish",
        "change": cid,
        "commit": ver,
        "dir": ManifestDir::to_publish_dir(item.entry.dir.as_ref(), machine_id),
    });
    if let Some(head) = &item.entry.head {
        req["head"] = json!(head);
    }
    match center.answer(&req)? {
        Ok(_) => {
            out.published.push((cid.to_string(), ver.to_string()));
            pctx.repo.delete_ref(st_ref)?;
            delete_staging_for_change(pctx.repo, pctx.remote_name, cid, None, &pctx.staging)?;
        }
        Err(r) if r.code == "closed" => {
            pctx.repo.delete_ref(st_ref)?;
            delete_staging_for_change(pctx.repo, pctx.remote_name, cid, None, &pctx.staging)?;
        }
        Err(r) if r.code == "invalid" && r.data["base"].is_string() => {
            pctx.repo.update_ref(st_ref, ver)?;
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

pub(crate) fn delete_staging_for_change(
    repo: &Repo,
    remote_name: &str,
    change: &str,
    keep_commit: Option<&str>,
    staging: &BTreeMap<String, String>,
) -> Result<()> {
    let prefix = refs::local_remote_change_versions_prefix(remote_name, change);
    for refname in staging.keys() {
        if let Some(commit) = refname.strip_prefix(&prefix)
            && keep_commit != Some(commit)
        {
            repo.delete_ref(refname)?;
        }
    }
    Ok(())
}

/// 清理已不再被任何已收下活跃对端现状单引用的暂存版本引用（防止 waiting 改动被对面关或注销后泄露）。
pub(crate) fn cleanup_orphan_staging_refs(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    all_accepted: &BTreeMap<String, String>,
    parsed_cache: &mut BTreeMap<String, ParsedManifest>,
) -> Result<()> {
    let staging = repo.list_refs(&refs::local_remote_versions_prefix(remote_name))?;
    if staging.is_empty() {
        return Ok(());
    }
    let uncached: Vec<&str> = all_accepted
        .iter()
        .filter(|(mid, oid)| mid.as_str() != self_machine && !parsed_cache.contains_key(*oid))
        .map(|(_, oid)| oid.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !uncached.is_empty() {
        for (oid, res) in uncached
            .iter()
            .zip(manifest::read_commits_batch(repo, &uncached)?)
        {
            match res {
                Ok(parsed) => {
                    parsed_cache.insert((*oid).to_string(), parsed);
                }
                // 已收下抄本损坏时保守不误删暂存。
                Err(_) => return Ok(()),
            }
        }
    }

    let mut keep: BTreeSet<String> = BTreeSet::new();
    for (mid, oid) in all_accepted {
        if mid == self_machine {
            continue;
        }
        let Some(parsed) = parsed_cache.get(oid) else {
            return Ok(());
        };
        if let ParsedManifest::Active(m) = parsed {
            for (cid, entry) in &m.changes {
                if let Some(ver) = &entry.latest {
                    keep.insert(refs::local_remote_version_ref(remote_name, cid, ver));
                }
            }
        }
    }
    for refname in staging.keys() {
        if !keep.contains(refname) {
            repo.delete_ref(refname)?;
        }
    }
    Ok(())
}
