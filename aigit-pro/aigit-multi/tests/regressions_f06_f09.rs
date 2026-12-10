//! 审计报告 F-06…F-09（landed 现算、同改动多次落地、归属唯一规则、手工推 main）回归测试。

mod common;
use common::{Cluster, MULTI, Machine, WAIT_LIMIT, wait_until, write_manifest_commit};
use serde_json::json;
use std::fs;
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

fn enqueue_and_land(m: &Machine, cid: &str, ver: &str) -> String {
    let ans = m.request(&json!({"op": "enqueue", "change": cid, "version": ver}));
    assert_eq!(ans["ok"], true, "enqueue {cid}: {ans}");
    let q = m.inner.aigit_raw(
        m.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(q.code, 0, "queue run: {} {}", q.out, q.err);
    m.inner.settle();
    m.main_commit()
}

fn write_commit_on(m: &Machine, parent: &str, file: &str, content: &str, msg: &str) -> String {
    let git = aigit_plugin_kit::platform::git_program();
    let blob = m.inner.exec(
        git,
        m.repo(),
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(content.as_bytes()),
    );
    assert_eq!(blob.code, 0, "hash-object: {}", blob.err);
    let base_tree = m.inner.git(m.repo(), &["ls-tree", parent]);
    let mut lines: Vec<String> = base_tree
        .lines()
        .filter(|l| !l.ends_with(&format!("\t{file}")))
        .map(String::from)
        .collect();
    lines.push(format!("100644 blob {}\t{file}", blob.out.trim()));
    lines.push(String::new());
    let tree = m.inner.exec(
        git,
        m.repo(),
        &["mktree"],
        &[],
        Some(lines.join("\n").as_bytes()),
    );
    assert_eq!(tree.code, 0, "mktree: {}", tree.err);
    let commit = m.inner.exec(
        git,
        m.repo(),
        &["commit-tree", tree.out.trim(), "-p", parent],
        &[],
        Some(msg.as_bytes()),
    );
    assert_eq!(commit.code, 0, "commit-tree: {}", commit.err);
    commit.out.trim().to_string()
}

#[test]
fn f06_open_change_landed_then_new_version_then_closed_keeps_landed_version() {
    let cluster = Cluster::new("f06", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.keepDays", "7");
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "x.txt", "v1\n");
    let p1 = a.publish(&wa);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    // 在落地 v1 之前先发 v2，使 v1 落地后改动 c1 仍保持打开且 latest = v2。
    a.write(&wa, "x.txt", "v1\nv2 unlanded\n");
    let p2 = a.publish(&wa);
    assert_eq!(p2["status"]["change"]["id"], c1);
    let v2 = p2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let l1 = enqueue_and_land(a, &c1, &v1);
    a.run_once_ok();

    let m1 = cluster.remote_manifest_json(&a_id);
    assert_eq!(m1["changes"][&c1]["latest"], v2);
    assert_eq!(m1["landed"][&l1]["change"], c1);
    assert_eq!(m1["landed"][&l1]["commit"], v1);

    // 关掉 c1 后：未落地的 v2 删掉，真正落地的 v1 仍留在 landed 和远端上。
    a.request(&json!({"op": "close", "change": c1, "reason": "closed"}));
    a.run_once_ok();
    let m2 = cluster.remote_manifest_json(&a_id);
    assert!(m2["changes"].get(&c1).is_none());
    assert_eq!(m2["landed"][&l1]["commit"], v1);
    let refs = cluster.remote_refs();
    assert!(refs.contains_key(&format!("refs/aigit/v/{c1}/{v1}")));
    assert!(!refs.contains_key(&format!("refs/aigit/v/{c1}/{v2}")));

    // 后半：main 成功但现状单同 site CAS 失败，下一轮仍能从主干历史现算 landed。
    let wa2 = a.connect("wa2");
    a.write(&wa2, "y.txt", "c2\n");
    let pc2 = a.publish(&wa2);
    let c2 = pc2["status"]["change"]["id"].as_str().unwrap().to_string();
    let vc2 = pc2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let l2 = enqueue_and_land(a, &c2, &vc2);
    a.request(&json!({"op": "close", "change": c2, "reason": "landed"}));

    let pdir = cluster.root.join("p-f06");
    fs::create_dir_all(&pdir).unwrap();
    let ch = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_push:2={}", pdir.display()),
    );
    wait_until("f06 pause", WAIT_LIMIT, || pdir.join("reached").exists());
    let mut same = cluster.remote_manifest_json(&a_id);
    same["seq"] = json!(same["seq"].as_i64().unwrap() + 1);
    let oid = write_manifest_commit(a, &serde_json::to_vec(&same).unwrap());
    a.inner.git(
        &cluster.remote,
        &["fetch", "-q", a.repo().to_str().unwrap(), &oid],
    );
    a.inner.git(
        &cluster.remote,
        &["update-ref", &format!("refs/aigit/machines/{a_id}"), &oid],
    );
    fs::write(pdir.join("go"), "").unwrap();
    let out = aigit_plugin_kit::testing::wait_child_output("f06 cas", ch, WAIT_LIMIT);
    assert!(!out.status.success());

    a.run_once_ok();
    let m3 = cluster.remote_manifest_json(&a_id);
    assert_eq!(m3["landed"][&l2]["commit"], vc2);
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{c2}/{vc2}"))
    );
}

#[test]
fn f07_same_change_landed_twice_keeps_both_landed_versions() {
    let cluster = Cluster::new("f07", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.keepDays", "7");
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "twice.txt", "part 1\n");
    let p1 = a.publish(&wa);
    let cid = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    a.write(&wa, "twice.txt", "part 1\npart 2\n");
    let p2 = a.publish(&wa);
    assert_eq!(p2["status"]["change"]["id"], cid);
    let v2 = p2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let l1 = enqueue_and_land(a, &cid, &v1);
    a.run_once_ok();
    let l2 = enqueue_and_land(a, &cid, &v2);
    a.run_once_ok();

    let m = cluster.remote_manifest_json(&a_id);
    assert_eq!(m["landed"][&l1]["commit"], v1);
    assert_eq!(m["landed"][&l2]["commit"], v2);
    let refs = cluster.remote_refs();
    assert!(refs.contains_key(&format!("refs/aigit/v/{cid}/{v1}")));
    assert!(refs.contains_key(&format!("refs/aigit/v/{cid}/{v2}")));
}

#[test]
fn f08_peer_change_without_aigit_machine_landed_locally_not_owned_or_deleted() {
    let cluster = Cluster::new("f08", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();
    let b_id = b.machine_id();

    // 甲用 aigit request 发布不带 Aigit-Machine 的改动。
    let cid = "a1b2c3d4e5f60718";
    let base = a.main_commit();
    let vk = write_commit_on(
        a,
        &base,
        "no_machine.txt",
        "from alpha\n",
        &format!("no machine\n\nAigit-Change: {cid}\n"),
    );
    let pub_ans = a.request(&json!({"op": "publish", "change": cid, "commit": vk, "dir": null}));
    assert_eq!(pub_ans["ok"], true, "alpha publish: {pub_ans}");
    a.run_once_ok();

    // 乙收进后 dir.machine 记为甲，并在乙本机排队落地，跑两轮同步。
    b.run_once_ok();
    let b_ch = b
        .open_changes()
        .into_iter()
        .find(|x| x["id"] == cid)
        .expect("beta received cid");
    assert_eq!(b_ch["dir"]["machine"], a_id);
    enqueue_and_land(b, cid, &vk);
    b.run_once_ok();
    b.run_once_ok();

    let mb = cluster.remote_manifest_json(&b_id);
    assert!(
        mb["changes"].get(cid).is_none(),
        "beta must not claim alpha change: {mb}"
    );
    assert!(
        mb["landed"]
            .as_object()
            .unwrap()
            .values()
            .all(|e| e["change"] != cid)
    );

    // 乙卸载时绝不删远端上仍归甲的版本引用。
    let un = b.multi(&["uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{cid}/{vk}")),
        "beta uninstall must not delete alpha's active ref"
    );
}

#[test]
fn f09_manual_git_push_main_after_land_still_pushes_landed_version_ref() {
    let cluster = Cluster::new("f09", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.keepDays", "7");
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    a.write(&wa, "manual.txt", "landed then git pushed\n");
    let p = a.publish(&wa);
    let cid = p["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver = p["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.land(&wa);
    let landing = a.main_commit();

    // 用户先手工 git push main，再跑多机同步。
    a.inner.git(
        a.repo(),
        &["push", "origin", "refs/aigit/main:refs/heads/main"],
    );

    let r = a.run_once_ok();
    assert_eq!(r["pushed_main"], false);
    assert_eq!(r["pushed_versions"], 1);
    let m = cluster.remote_manifest_json(&a_id);
    assert_eq!(m["landed"][&landing]["change"], cid);
    assert_eq!(m["landed"][&landing]["commit"], ver);
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{cid}/{ver}"))
    );
}
