//! 别的机器的改动：收新版本、等基线到达、关对面已关的改动。

use crate::manifest::{self, ChangeEntry, Manifest, ManifestDir, ParsedManifest};
use crate::remote::{self, FetchSpec, RemoteError};
use crate::{CenterConn, Repo, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 这一步执行完的结果摘要（供 `round` 更新已处理现状单与 `daemon` 识别自己写出的事件）。
#[derive(Debug, Default)]
pub struct TheirsResult {
    /// 完整处理完毕的机器与现状单对象号（`machine -> oid`）。
    pub applied_manifests: Vec<(String, String)>,
    /// 本轮成功 `publish` 进本机中心的 `(change, commit)`。
    pub published: Vec<(String, String)>,
    /// 本轮成功 `close` 的 `change`。
    pub closed: Vec<String>,
    /// 仍有改动因基线未到在等待的个数。
    pub waiting: usize,
}

struct OpenInfo {
    latest: Option<String>,
    machine: Option<String>,
    landing_count: i64,
}

/// 处理指定一批远端机器（其现状单在远端上存在且本轮需要核对）。
#[allow(clippy::too_many_arguments)]
pub fn apply(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    local_main: &str,
    open_changes: &[Value],
    targets: &[(String, String)],
) -> std::result::Result<TheirsResult, RemoteError> {
    let mut out = TheirsResult::default();
    if targets.is_empty() {
        return Ok(out);
    }

    let mut open_map: BTreeMap<String, OpenInfo> = BTreeMap::new();
    for ch in open_changes {
        let Some(cid) = ch["id"].as_str() else {
            continue;
        };
        open_map.insert(
            cid.to_string(),
            OpenInfo {
                latest: ch["latest"]["commit"].as_str().map(str::to_string),
                machine: ch["dir"]["machine"].as_str().map(str::to_string),
                landing_count: ch["landing_count"].as_i64().unwrap_or(0),
            },
        );
    }

    let existing_staging = repo
        .list_refs(&remote::local_remote_versions_prefix(remote_name))
        .unwrap_or_default();

    for (machine_id, oid) in targets {
        let local_ref = remote::local_remote_machine_ref(remote_name, machine_id);
        let parsed = match manifest::read_ref(repo, &local_ref) {
            Ok(Some((_, p))) => p,
            Ok(None) => match manifest::read_commit(repo, oid) {
                Ok(p) => p,
                Err(_) => continue,
            },
            Err(_) => continue,
        };

        let complete = match parsed {
            ParsedManifest::UnsupportedFormat { .. } => {
                // 格式比本机认得的新：不读、不关，由 alarms 报 format。
                true
            }
            ParsedManifest::Forgotten(_) => apply_forgotten(
                repo,
                remote_name,
                center,
                machine_id,
                &open_map,
                &existing_staging,
                &mut out,
            )
            .map_err(|e| RemoteError::Other(e.message))?,
            ParsedManifest::Active(m) => apply_active(
                repo,
                remote_name,
                center,
                local_main,
                machine_id,
                &m,
                &open_map,
                &existing_staging,
                &mut out,
            )?,
        };

        if complete {
            out.applied_manifests
                .push((machine_id.clone(), oid.clone()));
        }
    }

    Ok(out)
}

/// 关闭被注销机器名下的全部开着改动（`expect.queued: false`）。
pub fn close_machine_changes(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    machine_id: &str,
    open_changes: &[Value],
) -> Result<Vec<String>> {
    let mut closed = Vec::new();
    let staging = repo
        .list_refs(&remote::local_remote_versions_prefix(remote_name))
        .unwrap_or_default();
    for ch in open_changes {
        if ch["dir"]["machine"].as_str() != Some(machine_id) {
            continue;
        }
        let Some(cid) = ch["id"].as_str() else {
            continue;
        };
        let req = json!({
            "op": "close",
            "change": cid,
            "reason": "closed",
            "expect": {"queued": false},
        });
        match center.answer(&req)? {
            Ok(_) => {
                closed.push(cid.to_string());
                delete_staging_for_change(repo, remote_name, cid, None, &staging);
            }
            Err(r) if r.code == "changed" => {}
            Err(r) => return crate::err(r.code, r.message),
        }
    }
    Ok(closed)
}

fn apply_forgotten(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    machine_id: &str,
    open_map: &BTreeMap<String, OpenInfo>,
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
) -> Result<bool> {
    let mut all_done = true;
    for (cid, info) in open_map {
        if info.machine.as_deref() != Some(machine_id) {
            continue;
        }
        let req = json!({
            "op": "close",
            "change": cid,
            "reason": "closed",
            "expect": {"queued": false},
        });
        match center.answer(&req)? {
            Ok(_) => {
                out.closed.push(cid.clone());
                delete_staging_for_change(repo, remote_name, cid, None, staging);
            }
            Err(r) if r.code == "changed" => {
                // 本机正排着它的落地：先不关，留到下一轮再看。
                all_done = false;
            }
            Err(r) => return crate::err(r.code, r.message),
        }
    }
    Ok(all_done)
}

#[allow(clippy::too_many_arguments)]
fn apply_active(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    local_main: &str,
    machine_id: &str,
    manifest: &Manifest,
    open_map: &BTreeMap<String, OpenInfo>,
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
) -> std::result::Result<bool, RemoteError> {
    let mut complete = true;
    let to_receive = collect_to_receive(repo, remote_name, center, manifest, open_map, staging)?;
    if !to_receive.is_empty()
        && !receive_versions(
            repo,
            remote_name,
            center,
            local_main,
            machine_id,
            &to_receive,
            staging,
            out,
        )?
    {
        complete = false;
    }
    if !close_gone_changes(
        repo,
        remote_name,
        center,
        machine_id,
        manifest,
        open_map,
        staging,
        out,
    )? {
        complete = false;
    }
    Ok(complete)
}

fn collect_to_receive<'a>(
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
                delete_staging_for_change(repo, remote_name, cid, None, staging);
                continue;
            }
            candidates.push((cid, ver, entry));
        } else {
            check_closed.push(cid.clone());
            candidates.push((cid, ver, entry));
        }
    }
    let closed_locally =
        find_closed_locally(center, &check_closed).map_err(|e| RemoteError::Other(e.message))?;
    let mut to_receive = Vec::new();
    for (cid, ver, entry) in candidates {
        if closed_locally.contains(cid) {
            delete_staging_for_change(repo, remote_name, cid, None, staging);
            continue;
        }
        to_receive.push((cid, ver, entry));
    }
    Ok(to_receive)
}

#[allow(clippy::too_many_arguments)]
fn receive_versions(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    local_main: &str,
    machine_id: &str,
    to_receive: &[(&String, &String, &ChangeEntry)],
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
) -> std::result::Result<bool, RemoteError> {
    let mut complete = true;
    let all_commits: Vec<String> = to_receive.iter().map(|(_, v, _)| (*v).clone()).collect();
    let missing: BTreeSet<String> = repo
        .missing_commits(&all_commits)
        .map_err(|e| RemoteError::Other(e.message))?
        .into_iter()
        .collect();
    let specs: Vec<FetchSpec> = to_receive
        .iter()
        .filter(|(_, v, _)| missing.contains(*v))
        .map(|(cid, v, _)| FetchSpec {
            remote_ref: remote::version_ref(cid, v),
            local_ref: remote::local_remote_version_ref(remote_name, cid, v),
        })
        .collect();
    if !specs.is_empty() {
        fetch_versions_resilient(repo, remote_name, &specs)?;
    }

    for &(cid, ver, entry) in to_receive {
        if !repo.has_commit(ver).unwrap_or(false) {
            complete = false;
            continue;
        }
        let st_ref = remote::local_remote_version_ref(remote_name, cid, ver);
        let Ok(parents) = repo.commit_parents(ver) else {
            continue;
        };
        if parents.len() != 1 {
            continue;
        }
        let base_ok = repo
            .is_ancestor(&parents[0], local_main)
            .map_err(|e| RemoteError::Other(e.message))?;
        if !base_ok {
            let _ = repo.update_ref(&st_ref, ver);
            delete_staging_for_change(repo, remote_name, cid, Some(ver), staging);
            out.waiting += 1;
            continue;
        }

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
            .map_err(|e| RemoteError::Other(e.message))?
        {
            Ok(_) => {
                out.published.push((cid.clone(), ver.clone()));
                let _ = repo.delete_ref(&st_ref);
                delete_staging_for_change(repo, remote_name, cid, None, staging);
            }
            Err(r) if r.code == "closed" => {
                let _ = repo.delete_ref(&st_ref);
                delete_staging_for_change(repo, remote_name, cid, None, staging);
            }
            Err(r) if r.code == "invalid" && r.data["base"].is_string() => {
                let _ = repo.update_ref(&st_ref, ver);
                out.waiting += 1;
            }
            Err(r) => return Err(RemoteError::Other(r.message)),
        }
    }
    Ok(complete)
}

#[allow(clippy::too_many_arguments)]
fn close_gone_changes(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    machine_id: &str,
    manifest: &Manifest,
    open_map: &BTreeMap<String, OpenInfo>,
    staging: &BTreeMap<String, String>,
    out: &mut TheirsResult,
) -> std::result::Result<bool, RemoteError> {
    let mut complete = true;
    for (cid, info) in open_map {
        if info.machine.as_deref() != Some(machine_id) || manifest.changes.contains_key(cid) {
            continue;
        }
        let reason = if info.landing_count > 0 {
            "landed"
        } else {
            "closed"
        };
        let req = json!({
            "op": "close",
            "change": cid,
            "reason": reason,
            "expect": {"queued": false},
        });
        match center
            .answer(&req)
            .map_err(|e| RemoteError::Other(e.message))?
        {
            Ok(_) => {
                out.closed.push(cid.clone());
                delete_staging_for_change(repo, remote_name, cid, None, staging);
            }
            Err(r) if r.code == "changed" => complete = false,
            Err(r) => return Err(RemoteError::Other(r.message)),
        }
    }
    Ok(complete)
}

fn find_closed_locally(center: &mut CenterConn, ids: &[String]) -> Result<BTreeSet<String>> {
    let mut closed = BTreeSet::new();
    if ids.is_empty() {
        return Ok(closed);
    }
    for item in center.changes_by_ids(ids, &[], true)? {
        if item["ok"] == true
            && item["state"].as_str() == Some("closed")
            && let Some(id) = item["id"].as_str()
        {
            closed.insert(id.to_string());
        }
    }
    Ok(closed)
}

/// 优先整批拉取；只有遇到“远端某个引用已消失”且批量大于 1 时才退回逐条拉取跳过消失的那条。
fn fetch_versions_resilient(
    repo: &Repo,
    remote_name: &str,
    specs: &[FetchSpec],
) -> std::result::Result<(), RemoteError> {
    match remote::fetch(repo, remote_name, specs) {
        Ok(()) => Ok(()),
        Err(RemoteError::RefRejected { .. }) => {
            if specs.len() <= 1 {
                return Ok(());
            }
            for spec in specs {
                match remote::fetch(repo, remote_name, std::slice::from_ref(spec)) {
                    Ok(()) | Err(RemoteError::RefRejected { .. }) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn delete_staging_for_change(
    repo: &Repo,
    remote_name: &str,
    change: &str,
    keep_commit: Option<&str>,
    staging: &BTreeMap<String, String>,
) {
    let prefix = format!(
        "{}{change}/",
        remote::local_remote_versions_prefix(remote_name)
    );
    for refname in staging.keys() {
        if let Some(commit) = refname.strip_prefix(&prefix)
            && keep_commit != Some(commit)
        {
            let _ = repo.delete_ref(refname);
        }
    }
}
