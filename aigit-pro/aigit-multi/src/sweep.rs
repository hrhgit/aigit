//! 远端孤儿版本引用清扫：
//! - 每天一次（在同步一轮里，时间记在 `state.json`，丢了就再扫一次）；
//! - 每次 `forget`（包括目标机器已经处于已注销状态时）；
//! - 卸载清理远端时也顺带扫一遍本机名下遗留的孤儿引用。
//!
//! 只删中心明确归属目标机器、且目标机器现状单没提到的 `refs/aigit/v/*`；中心不认识的改动不动。

use crate::refs;
use crate::remote::{self, PushOp, RemoteError};
use crate::{CenterConn, Repo, change_owner};
use std::collections::BTreeSet;
use std::time::Duration;

/// 清扫结果。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepOutcome {
    pub deleted: usize,
    pub failed: usize,
}

/// 列出远端 `refs/aigit/v/*`，按改动号问中心归谁；归 `target_machine` 且不在 `keep_refs` 里的删掉。
#[allow(clippy::too_many_arguments)]
pub fn sweep_machine(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    self_machine: &str,
    target_machine: &str,
    keep_refs: &BTreeSet<String>,
    timeout: Option<Duration>,
) -> std::result::Result<SweepOutcome, RemoteError> {
    let all_remote = remote::list_version_refs(repo, remote_name, timeout)?;
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut change_ids: BTreeSet<String> = BTreeSet::new();
    for refname in all_remote {
        if keep_refs.contains(&refname) {
            continue;
        }
        if let Some((cid, _commit)) = refs::parse_version_ref(&refname) {
            let cid = cid.to_string();
            change_ids.insert(cid.clone());
            candidates.push((refname, cid));
        }
    }
    if candidates.is_empty() {
        return Ok(SweepOutcome::default());
    }

    let ids: Vec<String> = change_ids.into_iter().collect();
    let items = center
        .changes_by_ids(&ids, &["dir"], false)
        .map_err(|e| RemoteError::RemoteError(e.message))?;

    let mut owned_by_target: BTreeSet<String> = BTreeSet::new();
    for item in items {
        // 中心不认识的改动（ok != true）不动。
        if item["ok"] != true {
            continue;
        }
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        if change_owner(&item, self_machine) == target_machine {
            owned_by_target.insert(cid.to_string());
        }
    }

    let ops: Vec<PushOp> = candidates
        .into_iter()
        .filter(|(_, cid)| owned_by_target.contains(cid))
        .map(|(remote_ref, _)| PushOp::Delete { remote_ref })
        .collect();
    if ops.is_empty() {
        return Ok(SweepOutcome::default());
    }

    let report = remote::push(repo, remote_name, &ops, false, timeout)?;
    let mut deleted = 0usize;
    let mut failed = 0usize;
    for op in &ops {
        let PushOp::Delete { remote_ref } = op else {
            continue;
        };
        if report.status_of(remote_ref).is_some_and(|st| st.is_ok()) {
            deleted += 1;
        } else {
            failed += 1;
        }
    }
    Ok(SweepOutcome { deleted, failed })
}
