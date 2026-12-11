//! Peer-conflict hints for `aigit status` human-readable output: each peer's
//! live directory path and whether all of its latest version commits are
//! already contained in this directory's `HEAD`.
use super::{ask, origin};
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
        let resp = ask(
            center,
            json!({
                "op": "changes",
                "ids": chunk,
                "with": ["dir"],
                "on_disk": true,
            }),
        )?;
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
    if my_head.is_empty() || !latest.is_object() {
        return false;
    }
    let ver_commit = latest["commit"].as_str().filter(|s| !s.is_empty());
    let ver_tree = latest["tree"].as_str().filter(|s| !s.is_empty());
    let other_base = latest["base"].as_str().filter(|s| !s.is_empty());
    let other_head = latest["head"].as_str().filter(|s| !s.is_empty());

    let Some(head) = other_head else {
        let Some(commit) = ver_commit else {
            return false;
        };
        if other_base == Some(commit) {
            return false;
        }
        return center.git.is_ancestor(commit, my_head).unwrap_or(false);
    };

    if other_base == Some(head) {
        return false;
    }
    let Some(expected_tree) = ver_tree else {
        return false;
    };
    let Ok(Some(_)) = center.git.rev(head) else {
        return false;
    };
    let Ok(head_tree) = center.git.tree_of(head) else {
        return false;
    };
    if head_tree != expected_tree {
        return false;
    }
    if center.git.is_ancestor(head, my_head).unwrap_or(false) {
        return true;
    }
    all_commits_cherry_matched(center, my_head, head, other_base)
}

fn all_commits_cherry_matched(
    center: &Center,
    my_head: &str,
    other_head: &str,
    other_base: Option<&str>,
) -> bool {
    let mut args = vec!["cherry", my_head, other_head];
    if let Some(base) = other_base
        && center.git.rev(base).ok().flatten().is_some()
    {
        args.push(base);
    }
    match center.git.exec(&args, &[], None) {
        Ok(out) if out.code == 0 => parse_cherry_all_present(&out.stdout),
        Ok(out) => {
            eprintln!("aigit: 检查对方提交是否已并入失败：{}", out.stderr.trim());
            false
        }
        Err(e) => {
            eprintln!("aigit: 检查对方提交是否已并入失败：{}", e.message);
            false
        }
    }
}

/// True iff `git cherry` output lists at least one equivalent (`- `) commit and
/// zero missing (`+ `) commits.
pub(crate) fn parse_cherry_all_present(stdout: &str) -> bool {
    let mut saw_minus = false;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with("+ ") {
            return false;
        }
        if line.starts_with("- ") {
            saw_minus = true;
        } else {
            return false;
        }
    }
    saw_minus
}

#[cfg(test)]
mod tests {
    use super::parse_cherry_all_present;

    #[test]
    fn cherry_output_requires_at_least_one_minus_and_no_plus() {
        assert!(!parse_cherry_all_present(""));
        assert!(!parse_cherry_all_present("\n"));
        assert!(parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\n"
        ));
        assert!(parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\r\n- 2222222222222222222222222222222222222222\r\n"
        ));
        assert!(!parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\n+ 2222222222222222222222222222222222222222\n"
        ));
        assert!(!parse_cherry_all_present(
            "+ 1111111111111111111111111111111111111111\n"
        ));
        assert!(!parse_cherry_all_present("unexpected output\n"));
    }
}
