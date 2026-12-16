//! 接入前核对主分支名、已知机器与共同历史。
use super::step_err;
use crate::manifest::{self, ParsedManifest};
use crate::remote::{self, FetchSpec, RemoteRefs};
use crate::{Error, MainInfo, Repo, Result, branch_check, err, refs, short_id};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub(super) fn check(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> Result<()> {
    let peer_manifests = load_peer_manifests_for_install(
        repo,
        remote_name,
        &main_info.machine,
        remote_refs,
        timeout,
    )?;
    branch_check::check_install_branch(
        &main_info.branch,
        &main_info.machine,
        remote_name,
        &peer_manifests,
        &remote_refs.heads,
    )
    .map_err(|e| step_err(3, "核对历史", e))?;

    let Some(remote_main) = &remote_refs.main else {
        return Ok(());
    };
    let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
    let already_has = repo
        .has_commit(remote_main)
        .map_err(|e| step_err(3, "核对历史", e))?;
    if !already_has {
        let main_ref = refs::remote_main_ref(&main_info.branch);
        remote::fetch(
            repo,
            remote_name,
            &[FetchSpec {
                remote_ref: main_ref,
                local_ref: shared_ref.clone(),
            }],
            timeout,
        )
        .map_err(|e| {
            Error::new(
                e.code(),
                format!("步骤 3（核对历史）失败：拉取远端主干失败：{}", e.message()),
            )
        })?;
    }
    let related = repo
        .merge_base_exists(&main_info.main, remote_main)
        .map_err(|e| step_err(3, "核对历史", e))?;
    if !related {
        return err(
            "unrelated",
            format!(
                "步骤 3（核对历史）失败：本机主干（{}）与远端 {}（{}）没有共同的提交，请先人工决定留哪一边",
                short_id(&main_info.main),
                main_info.branch,
                short_id(remote_main)
            ),
        );
    }
    if already_has {
        let local_shared = repo
            .read_ref(&shared_ref)
            .map_err(|e| step_err(3, "核对历史", e))?;
        if local_shared.as_deref() != Some(remote_main.as_str()) {
            repo.update_ref(&shared_ref, remote_main)
                .map_err(|e| step_err(3, "核对历史", e))?;
        }
    }
    Ok(())
}

/// 批量读取本地对象库中已存在的对端现状单（`install` 步骤 3 与 `--dry-run` 预检共用）。
pub(crate) fn read_local_peer_manifests(
    repo: &Repo,
    self_machine: &str,
    remote_refs: &RemoteRefs,
) -> Result<BTreeMap<String, ParsedManifest>> {
    let peers: Vec<(&String, &String)> = remote_refs
        .machines
        .iter()
        .filter(|(mid, _)| mid.as_str() != self_machine)
        .collect();
    if peers.is_empty() {
        return Ok(BTreeMap::new());
    }
    let oids: Vec<String> = peers.iter().map(|(_, oid)| (*oid).clone()).collect();
    let missing: BTreeSet<String> = repo.missing_commits(&oids)?.into_iter().collect();
    let present: Vec<String> = oids
        .into_iter()
        .filter(|oid| !missing.contains(oid))
        .collect();
    let batch = manifest::read_commits_map(repo, &present)?;
    let mut out = BTreeMap::new();
    for (mid, oid) in peers {
        if let Some(Ok(parsed)) = batch.get(oid) {
            out.insert(mid.clone(), parsed.clone());
        }
    }
    Ok(out)
}

/// 仅把缺失的对端现状单对象拉进对象库（不写本机引用与 `FETCH_HEAD`），供 `install` 步骤 3 核对主分支名。
fn load_peer_manifests_for_install(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> Result<BTreeMap<String, ParsedManifest>> {
    let peers: Vec<(&String, &String)> = remote_refs
        .machines
        .iter()
        .filter(|(mid, _)| mid.as_str() != self_machine)
        .collect();
    let oids: Vec<String> = peers.iter().map(|(_, oid)| (*oid).clone()).collect();
    let missing: BTreeSet<String> = repo
        .missing_commits(&oids)
        .map_err(|e| step_err(3, "核对历史", e))?
        .into_iter()
        .collect();
    let missing_refs: Vec<String> = peers
        .iter()
        .filter(|(_, oid)| missing.contains(*oid))
        .map(|(mid, _)| refs::machine_ref(mid))
        .collect();
    if !missing_refs.is_empty() {
        remote::fetch_objects_resilient(repo, remote_name, &missing_refs, timeout).map_err(
            |e| {
                Error::new(
                    e.code(),
                    format!(
                        "步骤 3（核对历史）失败：拉取对端现状单失败：{}",
                        e.message()
                    ),
                )
            },
        )?;
    }
    read_local_peer_manifests(repo, self_machine, remote_refs)
        .map_err(|e| step_err(3, "核对历史", e))
}
