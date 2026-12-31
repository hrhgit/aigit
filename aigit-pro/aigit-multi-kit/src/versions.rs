//! 版本提供方和 `aigit-multi` 共用的交接格式以及查询、关闭操作。
use crate::manifest::{ChangeEntry, LandedEntry};
use crate::{CenterConn, Repo, Result, refs, short_id};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize, Deserialize)]
pub struct Offer {
    pub changes: BTreeMap<String, ChangeEntry>,
    pub landed: BTreeMap<String, LandedEntry>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pins: BTreeSet<String>,
}

/// 一台对端机器在收/关或解析现状单时出的错（不挡其它机器，供 `status` 报警）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerError {
    pub machine: String,
    pub text: String,
    pub since: i64,
    /// 事实提供方给的错误码。`format` 表示那台机器发来的格式不受支持。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// 对端机器“上次把哪份现状单用到中心里”的记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedPeer {
    /// 已应用的现状单提交号。
    pub oid: String,
    /// 应用当时本机主干提交号。
    pub main: String,
    /// 是否完整用完（有基线未到或落地未到本机主干时为 `false`，本机主干前进后会重用）。
    pub complete: bool,
}

/// 这一步执行完的结果摘要。
#[derive(Debug, Default, Serialize, Deserialize)]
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
                delete_staging_for_change(repo, remote_name, cid, None, staging)?;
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

pub fn delete_staging_for_change(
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
