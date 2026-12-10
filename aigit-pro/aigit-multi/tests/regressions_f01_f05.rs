//! 审计报告 F-01…F-05（旧单覆盖、install 空单、非原子删除、版本拒收）回归测试。

mod common;
use common::{Cluster, MULTI, Machine, WAIT_LIMIT, wait_until, write_manifest_commit};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};

fn spawn_paused(m: &Machine, args: &[&str], pause_spec: &str) -> Child {
    let mut cmd = m.inner.command(MULTI, m.repo());
    cmd.args(args)
        .env("AIGIT_EXE", &m.inner.aigit)
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_TEST_PAUSE", pause_spec)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn().expect("spawn paused aigit-multi")
}

fn release_pause(dir: &Path) {
    fs::write(dir.join("go"), "").expect("write go");
}

#[test]
fn f01_fetch_killed_after_stale_manifest_does_not_close_peer_change() {
    let cluster = Cluster::new("f01", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();
    let mref = format!("refs/aigit/machines/{a_id}");

    let w1 = a.connect("w1");
    a.write(&w1, "f1.txt", "c1\n");
    let c1 = a.publish(&w1)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    let m1_oid = cluster.remote_refs()[&mref].clone();

    let w2 = a.connect("w2");
    a.write(&w2, "f2.txt", "c2\n");
    let c2 = a.publish(&w2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    let m2_oid = cluster.remote_refs()[&mref].clone();
    b.run_once_ok();
    assert_eq!(b.open_changes().len(), 2);

    // 远端回拨至旧现状单 M1，乙在 fetch 后被杀 / 丢回复，均不覆盖已收下抄本。
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &m1_oid]);
    let killed = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "fetch:1=kill_after")],
    );
    assert_eq!(killed.code, 86);
    b.inner.git(
        b.repo(),
        &[
            "update-ref",
            "-d",
            &format!("refs/aigit/remote/origin/seen/machines/{a_id}"),
        ],
    );
    let lost = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "fetch:1=lost_reply")],
    );
    assert_ne!(lost.code, 0);

    let r1 = b.run_once_ok();
    assert_eq!(r1["closed"], 0, "rollback must not close c2: {r1}");
    assert_eq!(b.open_changes().len(), 2);
    let acc_ref = format!("refs/aigit/remote/origin/machines/{a_id}");
    assert_eq!(
        b.local_refs(&acc_ref).get(&acc_ref).map(String::as_str),
        Some(m2_oid.as_str())
    );
    assert_eq!(
        b.run_once_ok()["noop"],
        true,
        "rollback must converge to idle"
    );

    // 恢复 M2 并对 c2 发新版，乙正常收进（绝不卡在 closed_here）。
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &m2_oid]);
    a.write(&w2, "f2.txt", "c2 v2\n");
    let v2 = a.publish(&w2)["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    let r2 = b.run_once_ok();
    assert_eq!(r2["received"], 1);
    assert_eq!(b.status_json()["closed_here"], json!([]));
    let b_c2 = b
        .open_changes()
        .into_iter()
        .find(|x| x["id"] == c2)
        .unwrap();
    assert_eq!(b_c2["latest"]["commit"], v2);
    assert!(b.open_changes().iter().any(|x| x["id"] == c1));
}

#[test]
fn f02_forget_other_after_stale_rollback_does_not_overwrite_accepted() {
    let cluster = Cluster::new("f02", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();
    let mref = format!("refs/aigit/machines/{a_id}");

    let w1 = a.connect("w1");
    a.write(&w1, "f1.txt", "c1\n");
    a.publish(&w1);
    a.run_once_ok();
    let m1_oid = cluster.remote_refs()[&mref].clone();

    let w2 = a.connect("w2");
    a.write(&w2, "f2.txt", "c2\n");
    a.publish(&w2);
    a.run_once_ok();
    let m2_oid = cluster.remote_refs()[&mref].clone();
    b.run_once_ok();
    assert_eq!(b.open_changes().len(), 2);

    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &m1_oid]);
    let fg = b.multi(&["forget", "nonexistent", "--json"]);
    assert_ne!(fg.code, 0);
    assert_eq!(fg.json["error"], "not_found");

    let acc_ref = format!("refs/aigit/remote/origin/machines/{a_id}");
    assert_eq!(
        b.local_refs(&acc_ref).get(&acc_ref).map(String::as_str),
        Some(m2_oid.as_str())
    );
    let r = b.run_once_ok();
    assert_eq!(r["closed"], 0);
    assert_eq!(b.open_changes().len(), 2);
}

#[test]
fn f03_install_with_missing_remote_manifest_does_not_push_empty_or_close_peer() {
    let cluster = Cluster::new("f03", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "keep open\n");
    let c1 = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|x| x["id"] == c1));

    // 删远端本机现状单后重跑 install：第一份现状单直接含 c1，绝不先推空单。
    cluster.delete_remote_ref(&format!("refs/aigit/machines/{a_id}"));
    let ins = a.multi(&["install", "origin", "--json"]);
    assert_eq!(ins.code, 0, "{} {}", ins.out, ins.err);
    let m = cluster.remote_manifest_json(&a_id);
    assert!(
        m["changes"].get(&c1).is_some(),
        "install must push c1 directly: {m}"
    );

    let rb = b.run_once_ok();
    assert_eq!(rb["closed"], 0, "beta must not close c1: {rb}");
    assert!(b.open_changes().iter().any(|x| x["id"] == c1));
}

#[test]
fn f04_round_push_cas_failure_never_deletes_old_ref() {
    let cluster = Cluster::new("f04-round", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "v1\n");
    let pa1 = a.publish(&wa);
    let ca = pa1["status"]["change"]["id"].as_str().unwrap().to_string();
    let va1 = pa1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    a.write(&wa, "a.txt", "v2\n");
    a.publish(&wa);
    let p1 = cluster.root.join("p-round");
    fs::create_dir_all(&p1).unwrap();
    let ch1 = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_push:2={}", p1.display()),
    );
    wait_until("round pause", WAIT_LIMIT, || p1.join("reached").exists());
    let mut dup = cluster.remote_manifest_json(&a_id);
    dup["site"] = json!("other-host:/elsewhere");
    dup["seq"] = json!(dup["seq"].as_i64().unwrap() + 10);
    let dup_oid = write_manifest_commit(a, &serde_json::to_vec(&dup).unwrap());
    a.inner.git(
        &cluster.remote,
        &["fetch", "-q", a.repo().to_str().unwrap(), &dup_oid],
    );
    a.inner.git(
        &cluster.remote,
        &[
            "update-ref",
            &format!("refs/aigit/machines/{a_id}"),
            &dup_oid,
        ],
    );
    release_pause(&p1);
    let out1 = aigit_plugin_kit::testing::wait_child_output("round cas", ch1, WAIT_LIMIT);
    assert!(!out1.status.success());
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{ca}/{va1}"))
    );
}

#[test]
fn f04_forget_cas_and_mutual_forget_keep_all_active_refs() {
    let cluster = Cluster::new("f04-forget", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );
    a.install_origin();
    b.install_origin();
    g.install_origin();

    // 1. forget 输 CAS（目标机 B 正常写单赢 CAS）：B 活跃引用一个都不被删，第三台机器正常收到。
    let wb1 = b.connect("wb1");
    b.write(&wb1, "b1.txt", "vb1\n");
    let pb1 = b.publish(&wb1);
    let cb1 = pb1["status"]["change"]["id"].as_str().unwrap().to_string();
    let vb1 = pb1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();
    a.run_once_ok();

    let p2 = cluster.root.join("p-forget");
    fs::create_dir_all(&p2).unwrap();
    let ch2 = spawn_paused(
        a,
        &["forget", "beta", "--json"],
        &format!("before_push:1={}", p2.display()),
    );
    wait_until("forget pause", WAIT_LIMIT, || p2.join("reached").exists());
    let wb2 = b.connect("wb2");
    b.write(&wb2, "b2.txt", "vb2\n");
    let pb2 = b.publish(&wb2);
    let cb2 = pb2["status"]["change"]["id"].as_str().unwrap().to_string();
    let vb2 = pb2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();
    release_pause(&p2);
    let out2 = aigit_plugin_kit::testing::wait_child_output("forget cas", ch2, WAIT_LIMIT);
    assert!(!out2.status.success());
    let refs = cluster.remote_refs();
    assert!(refs.contains_key(&format!("refs/aigit/v/{cb1}/{vb1}")));
    assert!(refs.contains_key(&format!("refs/aigit/v/{cb2}/{vb2}")));
    g.run_once_ok();
    assert!(g.open_changes().iter().any(|x| x["id"] == cb1));
    assert!(g.open_changes().iter().any(|x| x["id"] == cb2));

    // 2. 两台机器互忘并与正常写单并发：只要远端仍是活跃单，其提到的引用全都在。
    let wg = g.connect("wg");
    g.write(&wg, "g.txt", "vg1\n");
    g.publish(&wg);
    g.run_once_ok();
    b.run_once_ok();
    let p3 = cluster.root.join("p-mutual");
    fs::create_dir_all(&p3).unwrap();
    let ch3 = spawn_paused(
        b,
        &["forget", "gamma", "--json"],
        &format!("before_push:1={}", p3.display()),
    );
    wait_until("mutual pause", WAIT_LIMIT, || p3.join("reached").exists());
    g.write(&wg, "g.txt", "vg2\n");
    g.publish(&wg);
    let _ = g.run_once();
    release_pause(&p3);
    let _ = aigit_plugin_kit::testing::wait_child_output("mutual forget", ch3, WAIT_LIMIT);
    let refs_after = cluster.remote_refs();
    for mid in [b.machine_id(), g.machine_id()] {
        let m = cluster.remote_manifest_json(&mid);
        if m.get("forgotten").and_then(|v| v.as_bool()) != Some(true) {
            for (cid, entry) in m["changes"].as_object().unwrap() {
                let v = entry["latest"].as_str().unwrap();
                assert!(refs_after.contains_key(&format!("refs/aigit/v/{cid}/{v}")));
            }
        }
    }
}

#[test]
fn f05_remote_rejects_version_refs_does_not_push_manifest_or_clear_alarm() {
    let cluster = Cluster::new("f05", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let a_id = a.machine_id();

    let hook = cluster.remote.join("hooks").join("update");
    aigit_plugin_kit::testing::write_exec(
        &hook,
        "#!/bin/sh\ncase \"$1\" in\n  refs/aigit/v/*) echo \"no version refs\" >&2; exit 1 ;;\nesac\nexit 0\n",
    );

    let wa = a.connect("wa");
    a.write(&wa, "v.txt", "blocked\n");
    let p = a.publish(&wa);
    let cid = p["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver = p["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    for _ in 0..2 {
        let r = a.run_once();
        assert_ne!(r.code, 0);
        assert_eq!(r.json["error"], "refs_refused");
        assert!(
            cluster.remote_manifest_json(&a_id)["changes"]
                .get(&cid)
                .is_none()
        );
        assert!(
            a.status_json()["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["kind"] == "refs_refused")
        );
    }

    fs::remove_file(&hook).unwrap();
    let r3 = a.run_once_ok();
    assert_eq!(r3["pushed_versions"], 1);
    assert_eq!(r3["pushed_manifest"], true);
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{cid}/{ver}"))
    );
    assert_eq!(a.status_json()["alarms"], json!([]));
}
