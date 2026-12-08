//! 内核主干历史核对属性测试（B01，docs/core/acceptance.md #14, #33）。

mod common;

use common::{Lab, MAIN};
use proptest::prelude::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug)]
enum HistoryOp {
    Land(usize),
    GitCommit(usize),
    ResetBack,
    MergeSecondParent,
}

fn arb_history_op() -> impl Strategy<Value = HistoryOp> {
    prop_oneof![
        (1usize..=8).prop_map(HistoryOp::Land),
        (1usize..=8).prop_map(HistoryOp::GitCommit),
        Just(HistoryOp::ResetBack),
        Just(HistoryOp::MergeSecondParent),
    ]
}

fn first_parent_landed_versions(lab: &Lab) -> BTreeSet<String> {
    let raw = lab.git(
        &lab.repo(),
        &["log", "--first-parent", "--format=%B%x1e", MAIN],
    );
    let mut out = BTreeSet::new();
    for msg in raw.split('\u{1e}') {
        let trimmed = msg.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        // 只认最后一个段落里的 trailer。
        let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
        for line in last_para.lines() {
            if let Some(ver) = line.strip_prefix("Aigit-Version:") {
                out.insert(ver.trim().to_string());
            }
        }
    }
    out
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B01：主干被改写、退回或原主干放到合并提交第二父提交时，核对必须按第一父提交线完整重读
    // （来源：215fc81、904bcdc、2a42643 H1/H4）。
    // 不变量：无论主干经历落地、普通提交、reset 退回还是二父合并，核对后各改动的 landed 集合
    // 严格等于当前主干第一父提交线上出现的 Aigit-Version 集合。
    #[test]
    fn b01_first_parent_reconcile_tracks_rewrites_and_merges(
        first_line in 1usize..=8,
        rest in prop::collection::vec(arb_history_op(), 1..=4),
    ) {
        let lab = Lab::new("prop-b01");
        lab.no_follow();
        let repo = lab.repo();
        let mut tracked_changes: Vec<String> = Vec::new();
        let mut ops = Vec::with_capacity(1 + rest.len());
        ops.push(HistoryOp::Land(first_line));
        ops.extend(rest);

        for (i, op) in ops.iter().enumerate() {
            match op {
                HistoryOp::Land(line) => {
                    let w = lab.connect(&format!("w{i}"));
                    lab.set_line(&w, "f.txt", *line, &format!("land-{i}"));
                    let r = lab.ok(&w, &["land"]);
                    lab.settle();
                    if r["entry"]["state"] == "landed"
                        && let Some(ch) = r["entry"]["change"].as_str()
                    {
                        tracked_changes.push(ch.to_string());
                    }
                }
                HistoryOp::GitCommit(n) => {
                    lab.write(&repo, "g.txt", &format!("git-{i}-{n}\n"));
                    lab.git(&repo, &["add", "g.txt"]);
                    lab.git(&repo, &["commit", "-q", "-m", &format!("git {i}")]);
                    lab.ok(&repo, &["status"]);
                }
                HistoryOp::ResetBack => {
                    let count = lab.commits_on_main();
                    if count > 1 {
                        let target = lab.git(&repo, &["rev-parse", &format!("{MAIN}~1")]);
                        lab.git(&repo, &["update-ref", MAIN, &target]);
                        lab.git(&repo, &["reset", "--hard", "-q", &target]);
                        lab.ok(&repo, &["status"]);
                    }
                }
                HistoryOp::MergeSecondParent => {
                    // 把当前主干放到合并提交的第二父提交那一侧，新主干的第一个父提交是根提交。
                    let root = lab
                        .git(&repo, &["rev-list", "--max-parents=0", MAIN])
                        .lines()
                        .next()
                        .unwrap()
                        .to_string();
                    let cur = lab.main();
                    if root != cur {
                        let tree = lab.git(&repo, &["rev-parse", &format!("{cur}^{{tree}}")]);
                        let merged = lab.git(
                            &repo,
                            &[
                                "commit-tree",
                                &tree,
                                "-p",
                                &root,
                                "-p",
                                &cur,
                                "-m",
                                "second-parent-merge",
                            ],
                        );
                        lab.git(&repo, &["update-ref", MAIN, &merged]);
                        lab.git(&repo, &["reset", "--hard", "-q", &merged]);
                        lab.ok(&repo, &["status"]);
                    }
                }
            }
        }

        // 核对每个记录过的改动：show 报告的 landed 版本集合必须严格等于主干第一父提交线上的集合。
        let on_line = first_parent_landed_versions(&lab);
        let mut reported = BTreeSet::new();
        for ch in tracked_changes {
            let show = lab.ok(&repo, &["show", &ch]);
            for l in show["landed"].as_array().cloned().unwrap_or_default() {
                if let Some(v) = l["version"].as_str() {
                    reported.insert(v.to_string());
                }
            }
        }
        prop_assert_eq!(reported, on_line);
    }
}
