//! 三步推送步骤间/批次间中断恢复，以及每日孤儿清扫回归测试。

mod common;
use common::{Cluster, Machine};
use serde_json::{Value, json};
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

/// 批量发布 `count` 个独立改动（经单次 `aigit request --stream` 加速）。
fn batch_publish(m: &Machine, prefix: &str, count: usize) -> Vec<(String, String)> {
    let git = aigit_plugin_kit::platform::git_program();
    let base = m.main_commit();
    let base_tree = m
        .inner
        .git(m.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
    let mid = m.machine_id();
    let mut created = Vec::with_capacity(count);
    let mut reqs = String::new();
    for i in 0..count {
        let cid = format!("{prefix}{i:016x}");
        let cid = cid[..32.min(cid.len())].to_string();
        let msg = format!(
            "batch {prefix} {i}\n\nAigit-Change: {cid}\nAigit-Machine: {mid} {}\n",
            m.name
        );
        let c = m.inner.exec(
            git,
            m.repo(),
            &["commit-tree", base_tree.trim(), "-p", &base],
            &[],
            Some(msg.as_bytes()),
        );
        assert_eq!(c.code, 0, "commit-tree {i}: {}", c.err);
        let oid = c.out.trim().to_string();
        reqs.push_str(
            &json!({"protocol": 2, "op": "publish", "change": cid, "commit": oid, "dir": null})
                .to_string(),
        );
        reqs.push('\n');
        created.push((cid, oid));
    }
    let out = m.inner.aigit_plain(
        m.repo(),
        &["request", "--stream"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(reqs.as_bytes()),
    );
    assert_eq!(out.code, 0, "batch publish stream: {} {}", out.out, out.err);
    for line in out.out.lines() {
        let ans: Value = serde_json::from_str(line).unwrap();
        assert_eq!(ans["ok"], true, "batch publish line failed: {ans}");
    }
    created
}

fn batch_close(m: &Machine, cids: &[String]) {
    let mut reqs = String::new();
    for cid in cids {
        reqs.push_str(
            &json!({"protocol": 2, "op": "close", "change": cid, "reason": "closed"}).to_string(),
        );
        reqs.push('\n');
    }
    let out = m.inner.aigit_plain(
        m.repo(),
        &["request", "--stream"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(reqs.as_bytes()),
    );
    assert_eq!(out.code, 0, "batch close stream: {} {}", out.out, out.err);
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
    let batch1 = batch_publish(a, "aa00000000000001", 160);
    let r1 = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:1=kill_after")],
    );
    assert_eq!(r1.code, 86);
    a.run_once_ok();
    assert_remote_matches_manifest_exactly(&cluster, &a_id);

    // 换 160 个新改动并关旧 160 个 -> Step 1(push:1,2), Step 2(push:3), Step 3(push:4,5)。
    let old_ids: Vec<String> = batch1.iter().map(|(c, _)| c.clone()).collect();
    batch_close(a, &old_ids);
    let batch2 = batch_publish(a, "bb00000000000002", 160);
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
    batch_close(a, &old_ids2);
    let _batch3 = batch_publish(a, "cc00000000000003", 160);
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
    let ca = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "b\n");
    let cb = b.publish(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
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
