//! 三步推送步骤间/批次间中断恢复，以及每日孤儿清扫回归测试。

use crate::common::{Cluster, Machine};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;

fn clear_last_sweep(m: &Machine) {
    let path = m.data_dir().join("multi").join("state.json");
    if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(mut v) = serde_json::from_str::<Value>(&raw)
    {
        v["last_sweep_at"] = Value::Null;
        fs::write(&path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    }
}

fn assert_remote_matches_manifest_exactly(cluster: &Cluster, machine_id: &str) {
    let m = cluster.remote_manifest_json(machine_id);
    let mut expected = BTreeSet::new();
    for (cid, entry) in m["changes"].as_object().unwrap() {
        expected.insert(format!(
            "refs/aigit/v/{cid}/{}",
            entry["latest"].as_str().unwrap()
        ));
    }
    for entry in m["landed"].as_object().unwrap().values() {
        expected.insert(format!(
            "refs/aigit/v/{}/{}",
            entry["change"].as_str().unwrap(),
            entry["commit"].as_str().unwrap()
        ));
    }
    let actual: BTreeSet<String> = cluster
        .remote_refs()
        .into_keys()
        .filter(|r| r.starts_with("refs/aigit/v/"))
        .collect();
    assert_eq!(actual, expected, "remote version refs mismatch manifest");
}

#[test]
fn three_step_push_kill_and_lost_reply_between_steps() {
    let cluster = Cluster::new("3step-small", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "s.txt", "init\n");
    a.publish(&wa);
    a.run_once_ok();

    let faults = [
        "push:1=kill_before",
        "push:1=kill_after",
        "push:1=lost_reply",
        "push:2=kill_before",
        "push:2=kill_after",
        "push:2=lost_reply",
        "push:3=kill_before",
        "push:3=kill_after",
        "push:3=lost_reply",
    ];
    for (idx, fault) in faults.iter().enumerate() {
        a.write(&wa, "s.txt", &format!("round {idx}\n"));
        a.publish(&wa);
        let r = a.multi_env(
            &["run", "--once", "--json"],
            &[("AIGIT_TEST_ERRORPOINT", fault)],
        );
        if *fault == "push:3=lost_reply" {
            assert_eq!(r.code, 0, "step 3 lost_reply must be non-fatal: {}", r.out);
        } else {
            assert_ne!(r.code, 0, "fault {fault} should stop");
        }
        clear_last_sweep(a);
        a.run_once_ok();
        clear_last_sweep(a);
        a.run_once_ok();
        assert_remote_matches_manifest_exactly(&cluster, &a_id);
    }
}

#[test]
fn three_step_push_batched_over_150_refs_kill_and_lost_reply_between_batches() {
    let cluster = Cluster::new("3step-batch", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let a_id = a.machine_id();

    // 160 个改动 -> Step 1 分两批（150 + 10），Step 2 为 push:3。
    let batch1 = a.batch_publish("aa00000000000001", 160);
    let r1 = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:1=kill_after")],
    );
    assert_eq!(r1.code, 86);
    a.run_once_ok();
    assert_remote_matches_manifest_exactly(&cluster, &a_id);

    // 换 160 个新改动并关旧 160 个 -> Step 1(push:1,2), Step 2(push:3), Step 3(push:4,5)。
    let old_ids: Vec<String> = batch1.iter().map(|(c, _)| c.clone()).collect();
    a.batch_close(&old_ids);
    let batch2 = a.batch_publish("bb00000000000002", 160);
    let r2 = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:2=lost_reply")],
    );
    assert_ne!(r2.code, 0);
    clear_last_sweep(a);
    a.run_once_ok();
    assert_remote_matches_manifest_exactly(&cluster, &a_id);

    // 在 Step 3 删除两批之间（push:4=kill_after）强杀，重跑清扫后孤儿全清。
    let old_ids2: Vec<String> = batch2.iter().map(|(c, _)| c.clone()).collect();
    a.batch_close(&old_ids2);
    let _batch3 = a.batch_publish("cc00000000000003", 160);
    let r3 = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:4=kill_after")],
    );
    assert_eq!(r3.code, 86);
    clear_last_sweep(a);
    a.run_once_ok();
    assert_remote_matches_manifest_exactly(&cluster, &a_id);
}

#[test]
fn sweep_removes_self_orphans_but_keeps_unknown_and_other_machines() {
    let cluster = Cluster::new("sweep", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "a\n");
    let ca = a.publish_id(&wa);
    a.run_once_ok();

    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "b\n");
    let cb = b.publish_id(&wb);
    b.run_once_ok();
    a.run_once_ok();

    // 在远端直接种三条额外引用：甲的孤儿、乙的引用、中心不认识的改动引用。
    let main_oid = a.main_commit();
    let orphan_self = format!("refs/aigit/v/{ca}/{main_oid}");
    let peer_extra = format!("refs/aigit/v/{cb}/{main_oid}");
    let unknown_ref = format!("refs/aigit/v/deadbeef00001111/{main_oid}");
    for r in [&orphan_self, &peer_extra, &unknown_ref] {
        a.inner.git(&cluster.remote, &["update-ref", r, &main_oid]);
    }

    clear_last_sweep(a);
    let out = a.run_once_ok();
    assert_eq!(
        out["swept_refs"], 1,
        "only self orphan must be swept: {out}"
    );
    let refs = cluster.remote_refs();
    assert!(
        !refs.contains_key(&orphan_self),
        "self orphan must be deleted"
    );
    assert!(refs.contains_key(&peer_extra), "peer machine ref must stay");
    assert!(
        refs.contains_key(&unknown_ref),
        "unknown change ref must stay"
    );
}

fn checked_draft(cluster: &Cluster) -> (String, String, String) {
    let a = &cluster.machines[0];
    a.install_origin();
    a.inner.git(
        &cluster.remote,
        &["config", "receive.advertiseAtomic", "false"],
    );
    let tip = a.manual_commit_on_main("base", "checked\n", "candidate");
    let work = a.connect("draft");
    a.write(&work, "draft", "unpublished\n");
    let version = a.publish(&work);
    let id = version["status"]["change"]["id"].as_str().unwrap();
    let commit = version["status"]["version"]["commit"].as_str().unwrap();
    a.config("aigit-multi.check", "v1:gate");
    a.inner.write_exec(a.inner.bin_dir.join("aigit-gate"), r#"#!/usr/bin/env python3
import json, sys
req = json.load(sys.stdin)
answer = 'passed' if req['published'] else 'publish'
print(json.dumps(dict(protocol=1, op='check', ok=True, result=dict(commit=req['commit'], decision=answer))))
"#);
    (
        tip,
        format!("refs/heads/aigit-check/{}", a.machine_id()),
        format!("refs/aigit/v/{id}/{commit}"),
    )
}

#[test]
fn candidate_and_version_share_one_push_before_manifest() {
    let c = Cluster::new("check-batch", &["alpha"]);
    let a = &c.machines[0];
    let (tip, candidate, version) = checked_draft(&c);
    let old_main = c.remote_refs()["refs/heads/main"].clone();
    let trace = c.root.join("trace");
    fs::create_dir(&trace).unwrap();
    let out = a.multi_env(
        &["run", "--once", "--json"],
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["check"]["decision"], "pending");
    assert_eq!(out.json["pushed_versions"], 1);
    assert_eq!(out.json["pushed_manifest"], true);
    let refs = c.remote_refs();
    assert_eq!(refs[&candidate], tip);
    assert_eq!(refs["refs/heads/main"], old_main);
    assert_eq!(refs[&version], version.rsplit('/').next().unwrap());
    assert_remote_matches_manifest_exactly(&c, &a.machine_id());
    let commands = crate::common::collect_git_trace(&trace);
    assert_eq!(
        commands.iter().filter(|cmd| *cmd == "push").count(),
        2,
        "{commands:?}"
    );
    assert_eq!(a.run_once_ok()["pushed_main"], true);
    assert_eq!(c.remote_refs()["refs/heads/main"], tip);
}

#[test]
fn partial_candidate_batch_never_confirms_a_missing_ref() {
    for reject_candidate in [true, false] {
        let c = Cluster::new("check-partial", &["alpha"]);
        let a = &c.machines[0];
        let (tip, candidate, version) = checked_draft(&c);
        let sheet = format!("refs/aigit/machines/{}", a.machine_id());
        let before = c.remote_refs();
        let hook = c.remote.join("hooks/update");
        let refused = if reject_candidate {
            &candidate
        } else {
            &version
        };
        aigit_test_kit::write_exec(&hook, &format!("#!/bin/sh\ntest \"$1\" != '{refused}'\n"));
        let failure = a.run_once();
        assert_ne!(failure.code, 0, "{failure:?}");
        let partial = c.remote_refs();
        assert_eq!(partial[&sheet], before[&sheet]);
        // 候选未确认时保留原直连单。只有版本被拒时，仍按原规则先供直连。
        assert_eq!(
            a.local_refs(&sheet)[&sheet] == before[&sheet],
            reject_candidate
        );
        assert_eq!(partial["refs/heads/main"], before["refs/heads/main"]);
        assert_eq!(partial.contains_key(&candidate), !reject_candidate);
        assert_eq!(partial.contains_key(&version), reject_candidate);
        fs::remove_file(hook).unwrap();
        let retry = a.run_once_ok();
        assert_eq!(retry["pushed_main"], !reject_candidate);
        assert_eq!(retry["pushed_manifest"], true);
        if reject_candidate {
            assert_eq!(retry["check"]["decision"], "pending");
            assert_eq!(a.run_once_ok()["pushed_main"], true);
        }
        let refs = c.remote_refs();
        assert_eq!(refs[&candidate], tip);
        assert_eq!(refs["refs/heads/main"], tip);
        assert_remote_matches_manifest_exactly(&c, &a.machine_id());
    }
}

#[test]
fn confirmed_candidate_survives_lost_reply_to_later_version_batch() {
    let c = Cluster::new("check-later-batch", &["alpha"]);
    let a = &c.machines[0];
    let (tip, candidate, _) = checked_draft(&c);
    a.batch_publish("dd00000000000004", 150);
    let sheet = format!("refs/aigit/machines/{}", a.machine_id());
    let old = c.remote_refs()[&sheet].clone();
    let failure = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:2=lost_reply")],
    );
    assert_eq!(failure.json["error"], "offline");
    let remote = c.remote_refs();
    assert_eq!(remote[&candidate], tip);
    assert_eq!(remote[&sheet], old);
    assert_ne!(a.local_refs(&sheet)[&sheet], old);
    let state: Value =
        serde_json::from_slice(&fs::read(a.data_dir().join("multi/state.json")).unwrap()).unwrap();
    assert_eq!(state["check"]["commit"], tip);
    assert_eq!(state["check"]["decision"], "pending");
    assert_eq!(a.run_once_ok()["pushed_main"], true);
    assert_remote_matches_manifest_exactly(&c, &a.machine_id());
}
