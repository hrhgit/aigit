//! 版本提供方的两次交接。网络只在此端访问，版本插件只查、写本机中心。
use crate::{
    Repo, Result, refs,
    remote::{self, FetchSpec, SyncError},
};
use crate::{
    facts,
    manifest::{self, ParsedManifest},
    peer_sync::PeerSyncOutcome,
    round::RoundCtx,
};
use aigit_multi_kit::versions::{Offer, TheirsResult};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

pub(crate) fn offer(ctx: &RoundCtx<'_>, local_main: &str, shared: Option<&str>) -> Result<Offer> {
    let Some(provider) = &ctx.cfg.drafts else {
        return Ok(Offer::default());
    };
    let request = json!({
        "protocol":1,"op":"offer","machine":ctx.main_info.machine,"main":local_main,
        "shared":shared,"keep_days":ctx.cfg.keep_days,"now":ctx.started_at,
    });
    Ok(serde_json::from_value(facts::invoke(
        ctx, provider, &request,
    )?)?)
}

/// 只为本轮有新单的对端按来源合并取对象。是否导入、暂存、关闭由版本提供方决定。
pub(crate) fn receive(
    ctx: &RoundCtx<'_>,
    local_main: &str,
    targets: &[(String, String)],
    peers: &mut PeerSyncOutcome,
) -> std::result::Result<TheirsResult, SyncError> {
    let Some(provider) = &ctx.cfg.drafts else {
        return Ok(TheirsResult::default());
    };
    if targets.is_empty() {
        return Ok(TheirsResult::default());
    }
    let missing = targets
        .iter()
        .map(|(_, oid)| oid)
        .filter(|oid| !peers.parsed_cache.contains_key(*oid))
        .cloned()
        .collect::<Vec<_>>();
    for (oid, record) in manifest::read_commits_map(ctx.repo, &missing)? {
        if let Ok(parsed) = record {
            peers.parsed_cache.insert(oid, parsed);
        }
    }
    let mut batches: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    let pin_groups: BTreeMap<_, _> = targets
        .iter()
        .map(|(machine, _)| (machine.as_str(), refs::pin_group(machine)))
        .collect();
    for (machine, oid) in targets {
        let Some(ParsedManifest::Active(sheet)) = peers.parsed_cache.get(oid) else {
            continue;
        };
        let source = ctx
            .routes
            .get(machine)
            .map_or(ctx.remote_name, String::as_str);
        let items = batches.entry(source).or_default();
        items.extend(
            sheet
                .changes
                .iter()
                .filter_map(|(cid, entry)| entry.latest.as_deref().map(|ver| (cid.as_str(), ver))),
        );
        let group = pin_groups[machine.as_str()].as_str();
        items.extend(
            sheet
                .pinned_versions()
                .map(|version| (group, version.as_str())),
        );
    }
    for (source, items) in batches {
        fetch_missing_versions(ctx.repo, source, ctx.remote_name, &items, ctx.timeout())?;
    }
    let request = json!({
        "protocol":1,"op":"receive","machine":ctx.main_info.machine,"main":local_main,
        "remote":ctx.remote_name,"sources":peers.accepted,"targets":targets,
    });
    let result = facts::invoke(ctx, provider, &request)?;
    serde_json::from_value(result).map_err(|e| SyncError::Local(e.into()))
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

/// 把本轮所有对端机器缺失的版本合并成一次 `git fetch` 拉下来（遇 `MissingRef` 退回逐条跳过）。
pub(crate) fn fetch_missing_versions(
    repo: &Repo,
    source: &str,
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
    remote::fetch_resilient(repo, source, &specs, timeout)?;
    Ok(())
}
