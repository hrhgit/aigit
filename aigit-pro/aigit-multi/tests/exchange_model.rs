//! Replay the finite segments emitted by formal/AigitFormal/Multi/Golden.lean.
mod common;

use aigit_plugin_kit::git::trailers;
use common::{Cluster, Machine};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
struct Trace {
    files: Vec<u32>,
    live: Vec<u32>,
    withdrawn: Vec<u32>,
    batches: Vec<u32>,
}

fn path(file: u32) -> String {
    if file == 0 {
        "shared.txt".into()
    } else {
        format!("local-{file}.txt")
    }
}

fn assert_ancestor(machine: &Machine, before: &str, after: &str) {
    let result = machine.inner.git_try(
        machine.repo(),
        &["merge-base", "--is-ancestor", before, after],
    );
    assert_eq!(result.code, 0, "{before} -> {after}: {}", result.err);
}

fn round(machine: &Machine) -> Value {
    let before = machine.main_commit();
    let result = machine.run_once_ok();
    assert_ancestor(machine, &before, &machine.main_commit());
    result
}

fn snapshot(machine: &Machine) -> Value {
    let events = machine.request(&json!({"op":"events","since":0}))["events"].clone();
    let rows = events.as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(
        rows.windows(2)
            .all(|w| w[0]["seq"].as_i64().unwrap() < w[1]["seq"].as_i64().unwrap())
    );
    assert_eq!(
        machine.request(&json!({"op":"queue"}))["entries"],
        json!([])
    );
    json!({
        "main": machine.main_commit(),
        "events": events,
        "open": machine.open_changes(),
        "versions": machine.local_refs("refs/aigit/v/"),
        "reverted": machine.status_json()["recent_yields"],
    })
}

fn replay(trace: Trace) {
    let cluster = Cluster::new("exchange", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let start = a.main_commit();
    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "winner\nbase line 2\n");
    a.land(&wa);
    let first = a.main_commit();
    assert_eq!(round(a)["pushed_main"], true);

    let wb = b.connect("wb");
    let mut landed = BTreeMap::new();
    for &file in &trace.files {
        b.write(&wb, &path(file), "other\nbase line 2\n");
        b.land(&wb);
        landed.insert(file, b.main_commit());
    }
    let recorded = b.local_refs("refs/aigit/v/");
    assert!(!recorded.is_empty());
    if !trace.withdrawn.is_empty() {
        assert_eq!(round(b)["yielded"], true);
        let msg = b
            .inner
            .git(b.repo(), &["log", "-1", "--format=%B", "refs/aigit/main"]);
        let reverted = trailers(&msg, "Aigit-Revert");
        assert_eq!(reverted.len(), trace.withdrawn.len());
        for file in &trace.withdrawn {
            assert!(reverted.contains(&landed[file]), "{trace:?}: {msg}");
        }
    }
    assert_eq!(round(b)["merged_main"], true);
    let final_tip = cluster.remote_refs()["refs/heads/main"].clone();
    assert_ancestor(a, &start, &first);
    assert_ancestor(b, &first, &final_tip);
    for sha in landed.values() {
        assert_ancestor(b, sha, &final_tip);
    }
    assert_eq!(round(a)["advanced_main"], true);
    let steps = a.inner.git(
        a.repo(),
        &[
            "rev-list",
            "--reverse",
            "--first-parent",
            &format!("{start}..{final_tip}"),
        ],
    );
    let batches: Vec<_> = steps
        .lines()
        .map(|sha| {
            if sha == first {
                1
            } else {
                assert_eq!(sha, final_tip);
                2
            }
        })
        .collect();
    assert_eq!(batches, trace.batches);
    for m in [a, b] {
        assert_eq!(m.main_commit(), final_tip);
        assert_eq!(
            m.inner
                .git(m.repo(), &["show", "refs/aigit/main:shared.txt"]),
            "winner\nbase line 2"
        );
        for &file in trace.files.iter().filter(|&&n| n != 0) {
            let spec = format!("refs/aigit/main:{}", path(file));
            let present = m.inner.git_try(m.repo(), &["cat-file", "-e", &spec]).code == 0;
            assert_eq!(present, trace.live.contains(&file), "{trace:?}");
        }
        round(m);
        let before = snapshot(m);
        round(m);
        assert_eq!(snapshot(m), before, "repeated round: {trace:?}");
    }
    let versions = b.local_refs("refs/aigit/v/");
    assert!(recorded.iter().all(|(k, v)| versions.get(k) == Some(v)));
}

#[test]
fn model_segments_and_retried_push_agree_with_real_centers() {
    for line in include_str!("../../../formal/multi-golden.jsonl").lines() {
        replay(serde_json::from_str(line).unwrap());
    }
}
