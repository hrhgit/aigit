//! 别的机器的改动：按机器隔离协调收新版本（`theirs_receive`）、等未进主干落地与关对面已关的改动。
//!
//! 关改动全包只有一个函数（`close_changes`），对面关了、被注销、`forget` 本机先关都调它。

use crate::manifest::{self, Manifest, ParsedManifest};
use crate::refs;
use crate::remote::SyncError;
use crate::state::{AppliedPeer, PeerError};
use crate::theirs_receive::{self, PendingVersion};
use crate::{CenterConn, Repo, Result, change_owner, now, short_id};
use aigit_plugin_kit::git::trailers;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// 这一步执行完的结果摘要。
#[derive(Debug, Default)]
pub struct TheirsResult {
    /// 每台处理过的机器对应的最新应用记录；`None` 表示因排队/缺失/出错未完成，下次活动轮重试。
    pub applied_updates: Vec<(String, Option<AppliedPeer>)>,
    pub published: Vec<(String, String)>,
    pub closed: Vec<String>,
    pub waiting: usize,
    pub peer_errors: Vec<PeerError>,
}

/// `close_changes` 批量关闭的结果。
#[derive(Debug, Default)]
pub struct CloseBatchResult {
    pub closed: Vec<String>,
    /// 是否有改动因本机正排着它的落地（`expect.queued: false` 返回 `changed`）而暂未关闭。
    pub had_queued: bool,
    /// 非 `changed` 的逐条出错说明（不阻断同批其它改动）。
    pub errors: Vec<String>,
}

pub(crate) struct OpenInfo {
    pub(crate) latest: Option<String>,
    pub(crate) owner: String,
    pub(crate) landing_count: i64,
}

#[derive(Default)]
pub(crate) struct PeerStepFlags {
    pub(crate) waiting_main: bool,
    pub(crate) retry_next: bool,
}

/// 一次 `theirs::apply` 内共用的只读上下文，避免把同一组参数层层传给每个辅助函数。
pub(crate) struct PeerApplyCtx<'a> {
    pub(crate) repo: &'a Repo,
    pub(crate) remote_name: &'a str,
    pub(crate) local_main: &'a str,
    pub(crate) open_map: BTreeMap<String, OpenInfo>,
    pub(crate) staging: BTreeMap<String, String>,
}

/// 唯一一处关闭对端改动的函数（对面关了、被注销、`forget` 本机先关都调它）。
pub fn close_changes(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    targets: &[(String, &'static str)],
    staging: &BTreeMap<String, String>,
) -> Result<CloseBatchResult> {
    let mut out = CloseBatchResult::default();
    for (cid, reason) in targets {
        let req = json!({
            "op": "close",
            "change": cid,
            "reason": reason,
            "expect": {"queued": false},
        });
        match center.answer(&req)? {
            Ok(_) => {
                out.closed.push(cid.clone());
                theirs_receive::delete_staging_for_change(repo, remote_name, cid, None, staging)?;
            }
            Err(r) if r.code == "changed" => out.had_queued = true,
            Err(r) => out
                .errors
                .push(format!("关闭改动 {} 失败：{}", short_id(cid), r.message)),
        }
    }
    Ok(out)
}

/// 批量查中心哪些改动在本机已关闭（`theirs` 与 `status` 共用，避免重复实现）。
pub fn find_closed_locally(
    center: &mut CenterConn,
    ids: &[String],
    on_disk: bool,
) -> Result<BTreeSet<String>> {
    let mut closed = BTreeSet::new();
    if ids.is_empty() {
        return Ok(closed);
    }
    for item in center.changes_by_ids(ids, &[], on_disk)? {
        if item["ok"] == true
            && item["state"].as_str() == Some("closed")
            && let Some(id) = item["id"].as_str()
        {
            closed.insert(id.to_string());
        }
    }
    Ok(closed)
}

enum PeerWork {
    Unsupported,
    Forgotten,
    Active {
        manifest: Box<Manifest>,
        to_receive: Vec<PendingVersion>,
    },
}

/// 调用 `theirs::apply` 所需的本轮输入（减少位置参数并复用已解析的现状单缓存）。
pub struct TheirsInput<'a> {
    pub remote_name: &'a str,
    pub self_machine: &'a str,
    pub local_main: &'a str,
    pub open_changes: &'a [Value],
    pub targets: &'a [(String, String)],
    pub all_accepted: &'a BTreeMap<String, String>,
    pub timeout: Option<Duration>,
}

/// 按机器隔离处理本轮需要核对的对端机器：先把各台缺失版本合并成一次 `git fetch`，再逐台记入中心与关改动。
pub fn apply(
    repo: &Repo,
    center: &mut CenterConn,
    input: &TheirsInput<'_>,
    parsed_cache: &mut BTreeMap<String, ParsedManifest>,
) -> std::result::Result<TheirsResult, SyncError> {
    let mut out = TheirsResult::default();
    let pctx = PeerApplyCtx {
        repo,
        remote_name: input.remote_name,
        local_main: input.local_main,
        open_map: build_open_map(input.open_changes, input.self_machine),
        staging: repo.list_refs(&refs::local_remote_versions_prefix(input.remote_name))?,
    };

    let planned = plan_peer_works(&pctx, center, input.targets, parsed_cache, &mut out)?;

    let fetch_items: Vec<(&str, &str)> = planned
        .iter()
        .filter_map(|(_, _, w)| match w {
            PeerWork::Active { to_receive, .. } => Some(to_receive),
            _ => None,
        })
        .flatten()
        .map(|item| (item.cid.as_str(), item.ver.as_str()))
        .collect();
    theirs_receive::fetch_missing_versions(repo, input.remote_name, &fetch_items, input.timeout)?;

    for (machine_id, acc_oid, work) in planned {
        let update = match work {
            PeerWork::Unsupported => Some(AppliedPeer {
                oid: acc_oid.to_string(),
                main: input.local_main.to_string(),
                complete: true,
            }),
            PeerWork::Forgotten => apply_forgotten(&pctx, center, machine_id, acc_oid, &mut out)?,
            PeerWork::Active {
                manifest: m,
                to_receive,
            } => apply_active(
                &pctx,
                center,
                machine_id,
                acc_oid,
                &m,
                &to_receive,
                &mut out,
            )?,
        };
        out.applied_updates.push((machine_id.to_string(), update));
    }

    theirs_receive::cleanup_orphan_staging_refs(
        repo,
        input.remote_name,
        input.self_machine,
        input.all_accepted,
        parsed_cache,
    )?;

    Ok(out)
}

fn plan_peer_works<'a>(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    targets: &'a [(String, String)],
    parsed_cache: &mut BTreeMap<String, ParsedManifest>,
    out: &mut TheirsResult,
) -> Result<Vec<(&'a str, &'a str, PeerWork)>> {
    // 批量读出尚未进缓存的目标对端现状单，避免每台起一次 cat-file。
    let uncached: Vec<&str> = targets
        .iter()
        .map(|(_, oid)| oid.as_str())
        .filter(|oid| !parsed_cache.contains_key(*oid))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut read_errs: BTreeMap<String, String> = BTreeMap::new();
    if !uncached.is_empty() {
        for (oid, res) in uncached
            .iter()
            .zip(manifest::read_commits_batch(pctx.repo, &uncached)?)
        {
            match res {
                Ok(parsed) => {
                    parsed_cache.insert((*oid).to_string(), parsed);
                }
                Err(e) => {
                    read_errs.insert((*oid).to_string(), e.message);
                }
            }
        }
    }

    let mut planned = Vec::with_capacity(targets.len());
    for (machine_id, acc_oid) in targets {
        let Some(parsed) = parsed_cache.get(acc_oid).cloned() else {
            let err_msg = read_errs
                .get(acc_oid)
                .cloned()
                .unwrap_or_else(|| "现状单缺失".to_string());
            out.peer_errors.push(PeerError {
                machine: machine_id.clone(),
                text: format!(
                    "读取机器 {} 已收下的现状单失败：{}",
                    short_id(machine_id),
                    err_msg
                ),
                since: now(),
            });
            out.applied_updates.push((machine_id.clone(), None));
            continue;
        };
        let work = match parsed {
            ParsedManifest::UnsupportedFormat { .. } => PeerWork::Unsupported,
            ParsedManifest::Forgotten(_) => PeerWork::Forgotten,
            ParsedManifest::Active(m) => {
                let to_receive = theirs_receive::collect_to_receive(pctx, center, &m)?;
                PeerWork::Active {
                    manifest: Box::new(m),
                    to_receive,
                }
            }
        };
        planned.push((machine_id.as_str(), acc_oid.as_str(), work));
    }
    Ok(planned)
}

fn build_open_map(open_changes: &[Value], self_machine: &str) -> BTreeMap<String, OpenInfo> {
    let mut map = BTreeMap::new();
    for ch in open_changes {
        let Some(cid) = ch["id"].as_str() else {
            continue;
        };
        map.insert(
            cid.to_string(),
            OpenInfo {
                latest: ch["latest"]["commit"].as_str().map(str::to_string),
                owner: change_owner(ch, self_machine).to_string(),
                landing_count: ch["landing_count"].as_i64().unwrap_or(0),
            },
        );
    }
    map
}

fn apply_forgotten(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    acc_oid: &str,
    out: &mut TheirsResult,
) -> Result<Option<AppliedPeer>> {
    let targets: Vec<(String, &'static str)> = pctx
        .open_map
        .iter()
        .filter(|(_, info)| info.owner == machine_id)
        .map(|(cid, _)| (cid.clone(), "closed"))
        .collect();
    let res = close_changes(pctx.repo, pctx.remote_name, center, &targets, &pctx.staging)?;
    out.closed.extend(res.closed);
    for msg in &res.errors {
        out.peer_errors.push(PeerError {
            machine: machine_id.to_string(),
            text: format!("机器 {}：{msg}", short_id(machine_id)),
            since: now(),
        });
    }
    if res.had_queued || !res.errors.is_empty() {
        Ok(None)
    } else {
        Ok(Some(AppliedPeer {
            oid: acc_oid.to_string(),
            main: pctx.local_main.to_string(),
            complete: true,
        }))
    }
}

fn apply_active(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    acc_oid: &str,
    manifest: &Manifest,
    to_receive: &[PendingVersion],
    out: &mut TheirsResult,
) -> Result<Option<AppliedPeer>> {
    let mut waiting_main = false;
    let mut retry_next = false;

    if !to_receive.is_empty() {
        let recv =
            theirs_receive::apply_received_versions(pctx, center, machine_id, to_receive, out)?;
        waiting_main |= recv.waiting_main;
        retry_next |= recv.retry_next;
    }

    let close_st = close_gone_changes(pctx, center, machine_id, manifest, out)?;
    waiting_main |= close_st.waiting_main;
    retry_next |= close_st.retry_next;

    if retry_next {
        Ok(None)
    } else {
        Ok(Some(AppliedPeer {
            oid: acc_oid.to_string(),
            main: pctx.local_main.to_string(),
            complete: !waiting_main,
        }))
    }
}

fn close_gone_changes(
    pctx: &PeerApplyCtx<'_>,
    center: &mut CenterConn,
    machine_id: &str,
    manifest: &Manifest,
    out: &mut TheirsResult,
) -> Result<PeerStepFlags> {
    let mut flags = PeerStepFlags::default();
    let gone: Vec<(&String, &OpenInfo)> = pctx
        .open_map
        .iter()
        .filter(|(cid, info)| info.owner == machine_id && !manifest.changes.contains_key(*cid))
        .collect();
    if gone.is_empty() {
        return Ok(flags);
    }

    // 等 1：本机主干还没包含那张现状单的 synced_shared，先等。
    if let Some(peer_synced) = manifest.synced_shared.as_deref()
        && !pctx
            .repo
            .is_reachable_ancestor(peer_synced, pctx.local_main)?
    {
        flags.waiting_main = true;
        return Ok(flags);
    }

    let gone_ids: Vec<String> = gone.iter().map(|(cid, _)| (*cid).clone()).collect();
    let reverts_by_change = load_reverted_commits(center, &gone_ids)?;
    let reverted_after_synced = match manifest.synced_shared.as_deref() {
        Some(ps) if ps != pctx.local_main && !manifest.landed.is_empty() => {
            collect_reverted_landings_since(pctx.repo, ps, pctx.local_main)?
        }
        _ => BTreeSet::new(),
    };

    let mut targets: Vec<(String, &'static str)> = Vec::new();
    for (cid, info) in gone {
        // 等 2：对面现状单的 landed 里有一条落地提交还不在本机主干历史里，先等。
        if has_unseen_landing(pctx.repo, pctx.local_main, manifest, cid)? {
            flags.waiting_main = true;
            continue;
        }
        // 等 3：本机主干上有它的撤回提交、而这个撤回还不在 synced_shared 历史里，先等。
        if has_unseen_revert(
            pctx.repo,
            pctx.local_main,
            manifest,
            cid,
            reverts_by_change.get(cid),
            &reverted_after_synced,
        )? {
            flags.waiting_main = true;
            continue;
        }
        let has_manifest_landing = manifest.landed.values().any(|e| e.change == *cid);
        let reason = if info.landing_count > 0 || has_manifest_landing {
            "landed"
        } else {
            "closed"
        };
        targets.push((cid.clone(), reason));
    }
    let res = close_changes(pctx.repo, pctx.remote_name, center, &targets, &pctx.staging)?;
    out.closed.extend(res.closed);
    if res.had_queued {
        flags.retry_next = true;
    }
    for msg in res.errors {
        out.peer_errors.push(PeerError {
            machine: machine_id.to_string(),
            text: format!("机器 {}：{msg}", short_id(machine_id)),
            since: now(),
        });
        flags.retry_next = true;
    }
    Ok(flags)
}

fn load_reverted_commits(
    center: &mut CenterConn,
    change_ids: &[String],
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in center.changes_by_ids(change_ids, &["landings"], false)? {
        if item["ok"] != true {
            continue;
        }
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        let revs: Vec<String> = item["landings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["reverted"].as_str().map(str::to_string))
            .collect();
        if !revs.is_empty() {
            map.insert(cid.to_string(), revs);
        }
    }
    Ok(map)
}

fn collect_reverted_landings_since(
    repo: &Repo,
    peer_synced: &str,
    local_main: &str,
) -> Result<BTreeSet<String>> {
    let range = format!("{peer_synced}..{local_main}");
    let records = repo.log_records(
        &["log", "--format=%B%x1e", &range],
        &format!("读取撤回历史 {range}"),
    )?;
    let mut reverted = BTreeSet::new();
    for msg in records {
        for sha in trailers(&msg, "Aigit-Revert") {
            if !sha.is_empty() {
                reverted.insert(sha);
            }
        }
    }
    Ok(reverted)
}

fn has_unseen_revert(
    repo: &Repo,
    local_main: &str,
    manifest: &Manifest,
    cid: &str,
    known_reverts: Option<&Vec<String>>,
    reverted_after_synced: &BTreeSet<String>,
) -> Result<bool> {
    if let Some(revs) = known_reverts {
        match manifest.synced_shared.as_deref() {
            None if !revs.is_empty() => return Ok(true),
            Some(peer_synced) if peer_synced != local_main => {
                for rev_sha in revs {
                    if !repo.is_reachable_ancestor(rev_sha, peer_synced)? {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
    }
    for (landing_sha, entry) in &manifest.landed {
        if entry.change == cid && reverted_after_synced.contains(landing_sha) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_unseen_landing(
    repo: &Repo,
    local_main: &str,
    manifest: &Manifest,
    cid: &str,
) -> Result<bool> {
    for (landing_sha, entry) in &manifest.landed {
        if entry.change != cid {
            continue;
        }
        if !repo.is_reachable_ancestor(landing_sha, local_main)? {
            return Ok(true);
        }
    }
    Ok(false)
}
