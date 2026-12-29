//! 主分支名一致性核对：全包唯一一套规则，供 `install`（含 `--dry-run`）与 `alarms` 共用。
//!
//! 规则：
//! 1. 远端上仍活跃的其它机器的现状单里，若记录的主分支 `branch` 与本机不同，即为不一致；
//! 2. `install` 时，若远端还没有本机主分支 `refs/heads/<local>`、却已有其它 `refs/heads/*` 分支，
//!    同样视为不一致，在动手前停下，不悄悄劈成两条分支。

use crate::alarms::Alarm;
use crate::manifest::ParsedManifest;
use crate::{Result, err, short_id};
use std::collections::{BTreeMap, BTreeSet};

/// 一台对端机器的主分支与本机不一致的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerBranchMismatch {
    pub machine_id: String,
    pub name: String,
    pub branch: String,
    pub since: i64,
}

/// 找出远端上活跃对端机器里主分支与 `local_branch` 不一致的项。
/// `seen_machines` 为 `Some` 时只看当前仍在远端上能看见的对端，避免对已消失机器出幽灵警报。
pub fn collect_peer_mismatches(
    local_branch: &str,
    self_machine: &str,
    manifests: &BTreeMap<String, ParsedManifest>,
    seen_machines: Option<&BTreeSet<String>>,
) -> Vec<PeerBranchMismatch> {
    let mut out = Vec::new();
    for (machine_id, parsed) in manifests {
        if machine_id == self_machine {
            continue;
        }
        if seen_machines.is_some_and(|seen| !seen.contains(machine_id)) {
            continue;
        }
        let ParsedManifest::Active(m) = parsed else {
            continue;
        };
        let peer_branch = m.branch.as_str();
        if peer_branch != local_branch {
            out.push(PeerBranchMismatch {
                machine_id: machine_id.clone(),
                name: m.name.clone(),
                branch: peer_branch.to_string(),
                since: m.written,
            });
        }
    }
    out
}

/// `aigit multi install`（含 `--dry-run`）动手前的主分支一致性检查。
pub fn check_install_branch(
    local_branch: &str,
    self_machine: &str,
    remote_name: &str,
    peer_manifests: &BTreeMap<String, ParsedManifest>,
    remote_heads: &BTreeMap<String, String>,
) -> Result<()> {
    let mismatches = collect_peer_mismatches(local_branch, self_machine, peer_manifests, None);
    if !mismatches.is_empty() {
        let branches: BTreeSet<&str> = mismatches.iter().map(|m| m.branch.as_str()).collect();
        return err(
            "branch_mismatch",
            format_install_peer_mismatch(local_branch, remote_name, &branches),
        );
    }

    // 空仓库的第一次送检完成前，远端可能只有候选分支。
    if !remote_heads.contains_key(local_branch) {
        let branches: BTreeSet<&str> = remote_heads
            .keys()
            .map(String::as_str)
            .filter(|name| !crate::check::is_candidate(name))
            .collect();
        if branches.is_empty() {
            return Ok(());
        }
        return err(
            "branch_mismatch",
            format_install_heads_mismatch(local_branch, remote_name, &branches),
        );
    }
    Ok(())
}

/// 已经接上远端后，在 `status` / `alarms` 里现算主分支不一致警报。
pub fn peer_branch_alarms(
    local_branch: &str,
    self_machine: &str,
    accepted_manifests: &BTreeMap<String, ParsedManifest>,
    seen_machines: &BTreeSet<String>,
) -> Vec<Alarm> {
    collect_peer_mismatches(
        local_branch,
        self_machine,
        accepted_manifests,
        Some(seen_machines),
    )
    .into_iter()
    .map(|m| Alarm {
        kind: "branch_mismatch",
        text: format!(
            "机器 {}（{}）用的主分支是 {}，本机是 {}：两台不在同一分支上不会互相同步，请统一主分支（如 git checkout {} && git config aigit.main {}）",
            m.name,
            short_id(&m.machine_id),
            m.branch,
            local_branch,
            m.branch,
            m.branch
        ),
        since: m.since,
    })
    .collect()
}

fn format_install_peer_mismatch(
    local_branch: &str,
    remote_name: &str,
    peer_branches: &BTreeSet<&str>,
) -> String {
    if peer_branches.len() == 1 {
        let target = *peer_branches.iter().next().expect("single branch");
        format!(
            "远端上的机器用的是 {target}，本机是 {local_branch}；请先切到 {target}（git checkout {target} && git config aigit.main {target}）再重跑 aigit multi install {remote_name}"
        )
    } else {
        let list = peer_branches.iter().copied().collect::<Vec<_>>().join("、");
        format!(
            "远端上的机器用的是 {list}，本机是 {local_branch}；请先统一各台机器的主分支后再重跑 aigit multi install {remote_name}"
        )
    }
}

fn format_install_heads_mismatch(
    local_branch: &str,
    remote_name: &str,
    remote_branches: &BTreeSet<&str>,
) -> String {
    if remote_branches.len() == 1 {
        let target = *remote_branches.iter().next().expect("single branch");
        format!(
            "远端已有分支 {target}，没有 {local_branch}（本机是 {local_branch}）；请先切到 {target}（git checkout {target} && git config aigit.main {target}）再重跑 aigit multi install {remote_name}"
        )
    } else {
        let list = remote_branches
            .iter()
            .copied()
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "远端已有分支 {list}，没有 {local_branch}（本机是 {local_branch}）；请先切到要共用的分支并对齐 aigit.main 后再重跑 aigit multi install {remote_name}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ForgottenManifest, Manifest};

    fn active(machine: &str, name: &str, branch: &str) -> ParsedManifest {
        ParsedManifest::Active(Box::new(Manifest {
            format: aigit_multi_kit::MANIFEST_FORMAT,
            machine: machine.into(),
            name: name.into(),
            site: format!("{name}:/repo"),
            written: 1000,
            seq: 1000,
            branch: branch.to_string(),
            main: "1111".into(),
            synced_shared: None,
            merge_rules: "aaaa".into(),
            changes: BTreeMap::new(),
            landed: BTreeMap::new(),
            pins: Default::default(),
            drafts_paused: false,
            facts: BTreeMap::new(),
            parts: Default::default(),
        }))
    }

    #[test]
    fn install_check_blocks_peer_branch_mismatch_and_remote_other_heads() {
        let mut peers = BTreeMap::new();
        peers.insert("m1".into(), active("m1", "laptop", "master"));
        let mut heads = BTreeMap::new();
        heads.insert("master".into(), "1111".into());
        heads.insert("main".into(), "2222".into());

        // 即使远端同时存在 main 与 master，对端现状单明确声明 master -> 停下。
        let e = check_install_branch("main", "m2", "origin", &peers, &heads).unwrap_err();
        assert_eq!(e.code, "branch_mismatch");
        assert!(
            e.message.contains("远端上的机器用的是 master，本机是 main"),
            "{}",
            e.message
        );
        assert!(e.message.contains("git checkout master"), "{}", e.message);

        // 本机与对端同为 master -> 通过。
        check_install_branch("master", "m2", "origin", &peers, &heads).unwrap();

        // 无现状单（如 --main-only）且远端只有 master、无 main -> 停下。
        let mut only_master = BTreeMap::new();
        only_master.insert("master".into(), "1111".into());
        let e2 = check_install_branch("main", "m2", "origin", &BTreeMap::new(), &only_master)
            .unwrap_err();
        assert_eq!(e2.code, "branch_mismatch");
        assert!(e2.message.contains("远端已有分支 master"), "{}", e2.message);

        // 空远端 -> 通过。
        check_install_branch("main", "m1", "origin", &BTreeMap::new(), &BTreeMap::new()).unwrap();

        // 已注销机器不阻断，但远端仍有 master 分支时由 heads 规则兜底。
        let mut forgotten_peers = BTreeMap::new();
        forgotten_peers.insert(
            "m1".into(),
            ParsedManifest::Forgotten(ForgottenManifest::new("m1".into(), None, 900, 900)),
        );
        check_install_branch("main", "m2", "origin", &forgotten_peers, &BTreeMap::new()).unwrap();
    }

    #[test]
    fn alarms_report_only_visible_active_mismatched_peers() {
        let mut accepted = BTreeMap::new();
        accepted.insert("m1".into(), active("m1", "laptop", "master"));
        accepted.insert("m2".into(), active("m2", "desktop", "main"));
        accepted.insert("m3".into(), active("m3", "gone", "dev"));

        let mut seen = BTreeSet::new();
        seen.insert("m1".into());
        seen.insert("m2".into());

        let alarms = peer_branch_alarms("main", "m2", &accepted, &seen);
        assert_eq!(alarms.len(), 1);
        assert_eq!(alarms[0].kind, "branch_mismatch");
        assert!(alarms[0].text.contains("master"), "{}", alarms[0].text);
        assert!(alarms[0].text.contains("main"), "{}", alarms[0].text);
    }
}
