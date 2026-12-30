//! 在两个独立中心上重放多机模型的整段让路轨迹，直接复用内核模拟的六条检查。
use crate::common::Lab;
use crate::invariants::*;
use aigit_test_kit::build_bin;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn configure(lab: &Lab, hub: &Path) {
    let repo = lab.repo();
    lab.git(&repo, &["remote", "add", "shared", hub.to_str().unwrap()]);
    lab.git(&repo, &["config", "aigit-multi.remote", "shared"]);
    for name in ["multi", "versions"] {
        let program = format!("aigit-{name}");
        let binary = build_bin(
            Path::new(aigit_test_kit::cargo_bin!("aigit")),
            &program,
            &program,
        );
        lab.git(
            &repo,
            &[
                "config",
                &format!("aigit.{name}.program"),
                binary.to_str().unwrap(),
            ],
        );
    }
}

fn sync(lab: &Lab, history: &mut Vec<String>) -> Value {
    let result = lab.quiet(&lab.repo(), &["multi", "run", "--once"]);
    lab.settle();
    history.push(lab.main());
    result
}

fn land(lab: &Lab, dir: &Path, history: &mut Vec<String>) {
    lab.quiet(dir, &["land", "--no-wait"]);
    lab.settle();
    lab.quiet(dir, &["sync"]);
    history.push(lab.main());
}

fn evidence(lab: &Lab) -> (Vec<RecordedVersion>, Vec<ObservedEvent>) {
    let versions = capture_recovery_snapshot(lab, &[], true)
        .versions
        .into_iter()
        .map(|(commit, change, _, tree, _)| RecordedVersion {
            change,
            commit,
            tree,
        })
        .collect::<Vec<_>>();
    let events = lab
        .events()
        .into_iter()
        .map(|e| ObservedEvent {
            seq: e["seq"].as_i64().unwrap(),
            kind: e["kind"].as_str().unwrap().into(),
            change: e["change"].as_str().map(String::from),
            data: e["data"].clone(),
        })
        .collect::<Vec<_>>();
    assert!(!versions.is_empty() && !events.is_empty());
    (versions, events)
}

fn verify(
    lab: &Lab,
    dir: PathBuf,
    history: &mut Vec<String>,
    prior: (Vec<RecordedVersion>, Vec<ObservedEvent>),
) {
    let work = [("work".to_string(), dir)];
    lab.quiet(&work[0].1, &["sync"]);
    sync(lab, history);
    let first = capture_recovery_snapshot(lab, &work, true);
    sync(lab, history);
    let second = capture_recovery_snapshot(lab, &work, true);
    check_main_descendant_monotonic(lab, history).unwrap();
    check_landings_match_main(lab).unwrap();
    check_recorded_versions_not_lost(lab, &prior.0, &Default::default()).unwrap();
    check_event_seqs_monotonic_unique(lab, &prior.1).unwrap();
    check_recovery_idempotent(&first, &second).unwrap();
    check_queue_drains_when_hook_resolves(lab).unwrap();
}

#[test]
fn shared_history_after_yield_satisfies_all_six_center_invariants() {
    let a = Lab::new("multi-a");
    let b = Lab::empty("multi-b");
    let hub = a.root.join("hub.git");
    a.git(
        &a.root,
        &[
            "clone",
            "--bare",
            "-q",
            a.repo().to_str().unwrap(),
            hub.to_str().unwrap(),
        ],
    );
    b.git(
        &b.root,
        &[
            "clone",
            "-q",
            hub.to_str().unwrap(),
            b.repo().to_str().unwrap(),
        ],
    );
    b.quiet(&b.repo(), &["init"]);
    let mut first = vec![a.main()];
    let mut second = vec![b.main()];
    configure(&a, &hub);
    configure(&b, &hub);
    let wa = a.connect("work");
    let wb = b.connect("work");
    a.set_line(&wa, "f.txt", 1, "winner");
    land(&a, &wa, &mut first);
    sync(&a, &mut first);
    let trace = include_str!("../../../../formal/multi-golden.jsonl")
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .find(|t| t["files"] == serde_json::json!([1, 0, 2]))
        .unwrap();
    for file in trace["files"].as_array().unwrap() {
        match file.as_u64().unwrap() {
            0 => b.set_line(&wb, "f.txt", 1, "loser"),
            n => b.write(&wb, &format!("path{n}"), "other\n"),
        }
        land(&b, &wb, &mut second);
    }
    let old_a = evidence(&a);
    let old_b = evidence(&b);
    assert_eq!(sync(&b, &mut second)["yielded"], true);
    assert_eq!(sync(&b, &mut second)["merged_main"], true);
    assert_eq!(sync(&a, &mut first)["advanced_main"], true);
    assert_eq!(a.main(), b.main());
    for lab in [&a, &b] {
        assert_eq!(lab.main_line("f.txt", 1), "winner");
        for file in [1, 2] {
            let exists =
                lab.git_code(
                    &lab.repo(),
                    &["cat-file", "-e", &format!("refs/aigit/main:path{file}")],
                )
                .0 == 0;
            assert_eq!(
                exists,
                trace["live"].as_array().unwrap().iter().any(|f| *f == file)
            );
        }
    }
    verify(&a, wa, &mut first, old_a);
    verify(&b, wb, &mut second, old_b);
}
