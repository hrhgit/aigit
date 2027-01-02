//! Peer-conflict hints for `aigit status` human-readable output: each peer's
//! live directory path and whether all of its latest version commits are
//! already contained in this directory's `HEAD`.
use super::origin;
use crate::center::Center;
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

const CHANGES_BATCH: usize = 200;

/// Display hints for one conflicting peer change in `aigit status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerHint {
    /// Peer workdir path when known and not gone (`None` when gone or unknown).
    pub dir: Option<String>,
    /// True when the peer's latest version has no uncommitted edits and every
    /// commit in it is already in this workdir's `HEAD`.
    pub contained_in_head: bool,
}

/// Collect display hints keyed by peer change id for every peer conflict in
/// `report["status"]["conflicts"]`. Zero extra queries when there are no peer
/// conflicts. Read-only (`on_disk: true`).
pub fn peer_conflict_hints(center: &Center, report: &Value) -> Result<HashMap<String, PeerHint>> {
    let Some(my_head) = report["head"].as_str().filter(|h| !h.is_empty()) else {
        return Ok(HashMap::new());
    };
    let Some(list) = report["status"]["conflicts"].as_array() else {
        return Ok(HashMap::new());
    };
    let peer_ids: Vec<String> = list
        .iter()
        .filter_map(|c| c["with"].as_str().filter(|id| !id.is_empty()))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if peer_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let mut out = HashMap::with_capacity(peer_ids.len());
    for chunk in peer_ids.chunks(CHANGES_BATCH) {
        let resp = center.ask(json!({
            "op": "changes",
            "ids": chunk,
            "with": ["dir"],
            "on_disk": true,
        }))?;
        for mut item in resp["changes"].as_array().cloned().unwrap_or_default() {
            if item["ok"] != true {
                continue;
            }
            let Some(id) = item["id"].as_str().map(str::to_string) else {
                continue;
            };
            origin::tell_gone(center, &mut item);
            let dir = (item["dir"]["gone"] != true)
                .then(|| item["dir"]["path"].as_str())
                .flatten()
                .filter(|p| !p.is_empty())
                .map(str::to_string);
            let contained_in_head = peer_commits_in_head(center, my_head, &item["latest"]);
            out.insert(
                id,
                PeerHint {
                    dir,
                    contained_in_head,
                },
            );
        }
    }
    Ok(out)
}

/// Whether the peer's latest version has no uncommitted edits beyond its `head`
/// commit AND every commit of that version is already in `my_head` (either as a
/// direct ancestor or matched by `git cherry` patch-id).
fn peer_commits_in_head(center: &Center, my_head: &str, latest: &Value) -> bool {
    aigit_git::containment::contains(
        Some(my_head),
        |key| latest[key].as_str(),
        |a, b| center.git.is_ancestor(a, b).unwrap_or(false),
        |head, tree| {
            center.git.rev(head).ok().flatten().is_some()
                && center.git.tree_of(head).is_ok_and(|id| id == tree)
        },
        |base| center.git.rev(base).ok().flatten().is_some(),
        |args| match center.git.exec(args, &[], None) {
            Ok(out) if out.code == 0 => Some(out.stdout),
            Ok(out) => {
                complain!("aigit: 检查对方提交是否已并入失败：{}", out.stderr.trim());
                None
            }
            Err(e) => {
                complain!("aigit: 检查对方提交是否已并入失败：{}", e.message);
                None
            }
        },
    )
}
