//! 机器身份与故障恢复：机器号重复（13）、注销与接回（14）、旧现状单后到（20）、
//! format/merge_rules 警报、每步之间被杀恢复（7）、推送成功回答丢失（8）、断网重连（6）。

mod common;
use aigit_multi::manifest::{self, Manifest, ParsedManifest};
use common::{Cluster, collect_git_trace};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[test]
fn duplicate_machine_stops_without_touching_remote_and_moved_recovers() {
    let cluster = Cluster::new("dup-machine", &["alpha", "clone"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "hello\n");
    a.publish(&wa);
    a.run_once_ok();

    let remote_before = cluster.remote_refs();

    // 把甲的 .git/aigit/ 拷到另一处（乙），制造相同机器号（场景 13）。
    copy_dir_all(&a.data_dir(), &b.data_dir());
    let _ = fs::remove_dir_all(b.data_dir().join("multi"));
    b.config("aigit-multi.remote", "origin");
    b.config("aigit-multi.pushInterval", "0");
    b.inner.aigit(
        b.repo(),
        &["plugin", "add", "multi", "--on-event", "--status"],
    );

    // 乙跑一轮：停下，报 duplicate_machine，远端上的现状单没被动。
    let r = b.run_once();
    assert_ne!(r.code, 0);
    assert_eq!(r.json["error"], "duplicate_machine");
    assert_eq!(
        cluster.remote_refs(),
        remote_before,
        "remote manifest must be untouched"
    );

    let st = b.status_json();
    let alarms = st["alarms"].as_array().unwrap();
    assert!(
        alarms.iter().any(|a| a["code"] == "duplicate_machine"),
        "expected duplicate_machine alarm: {alarms:?}"
    );

    // install --moved 之后接着写，警报清除。
    let moved = b.multi(&["install", "origin", "--moved", "--json"]);
    assert_eq!(moved.code, 0, "{} {}", moved.out, moved.err);
    b.config("aigit-multi.pushInterval", "0");
    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "after move\n");
    b.publish(&wb);
    b.run_once_ok();
    assert_eq!(b.status_json()["alarms"], json!([]));
}

#[test]
fn forget_closes_changes_blocks_forgotten_machine_and_reinstall_rejoins() {
    let cluster = Cluster::new("forget", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );
    a.install_origin();
    b.install_origin();
    g.install_origin();

    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "from beta\n");
    let cb = b.publish(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();
    a.run_once_ok();
    g.run_once_ok();
    assert!(a.open_changes().iter().any(|c| c["id"] == cb));
    assert!(g.open_changes().iter().any(|c| c["id"] == cb));

    // 同名歧义报错列出候选（两台机器名字相同时 forget 报错并把两台都列出来）。
    g.config("aigit.machineName", "beta");
    g.run_once_ok();
    let amb = a.multi(&["forget", "beta", "--json"]);
    assert_ne!(amb.code, 0, "ambiguous forget must fail");
    assert_eq!(amb.json["error"], "ambiguous");
    let amb_msg = amb.json["message"].as_str().unwrap();
    assert!(
        amb_msg.contains(&b.machine_id()) && amb_msg.contains(&g.machine_id()),
        "ambiguous message should list both machines: {amb_msg}"
    );
    // 改回 gamma 名字后再按名字注销 beta（场景 14）。
    g.config("aigit.machineName", "gamma");
    g.run_once_ok();

    let fg = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    assert_eq!(fg.json["machine"], b.machine_id());
    assert_eq!(fg.json["closed_changes"], 1);
    assert!(!a.open_changes().iter().any(|c| c["id"] == cb));

    // 远端上 beta 的版本引用被删掉。
    assert!(
        !cluster
            .remote_refs()
            .keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{cb}/")))
    );

    // gamma 同步后也把 beta 的改动关掉。
    g.run_once_ok();
    assert!(!g.open_changes().iter().any(|c| c["id"] == cb));

    // beta 自己再跑：停下，出 forgotten 警报。
    let rb = b.run_once();
    assert_ne!(rb.code, 0);
    assert_eq!(rb.json["error"], "forgotten");
    let st_b = b.status_json();
    assert!(
        st_b["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["code"] == "forgotten"),
        "expected forgotten alarm: {st_b}"
    );

    // beta 重跑 install 接回来，发一个新改动，alpha 认它新的现状单。
    let rejoin = b.multi(&["install", "origin", "--json"]);
    assert_eq!(rejoin.code, 0, "{} {}", rejoin.out, rejoin.err);
    b.config("aigit-multi.pushInterval", "0");
    assert_eq!(b.status_json()["alarms"], json!([]));

    let wb2 = b.connect("wb2");
    b.write(&wb2, "b2.txt", "rejoined\n");
    let cb2 = b.publish(&wb2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();
    a.run_once_ok();
    assert!(
        a.open_changes().iter().any(|c| c["id"] == cb2),
        "alpha should accept rejoined beta manifest"
    );
}

#[test]
fn stale_manifest_does_not_overwrite_newer_unit_and_end_to_end() {
    // 1. 直接给“比新旧”喂两份现状单（场景 20）。
    let mk = |seq: i64| {
        ParsedManifest::Active(Manifest {
            format: 1,
            machine: "m1".into(),
            name: "n1".into(),
            site: "h:/p".into(),
            written: 1_700_000_000 + seq,
            seq,
            main: "0000".into(),
            merge_rules: "1111".into(),
            changes: BTreeMap::new(),
            kept: BTreeMap::new(),
        })
    };
    let newer = mk(20);
    let older = mk(15);
    assert!(manifest::is_newer(&newer, Some(&older)));
    assert!(!manifest::is_newer(&older, Some(&newer)));

    // 2. 端到端：甲先后推了 v1（旧单子）和 v2（新单子），乙先看到 v2，
    //    再把远端甲的引用拨回旧单子，乙不接受旧单子，仍保留 v2。
    let cluster = Cluster::new("stale-e2e", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "x.txt", "v1\n");
    let c1 = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    let mref = format!("refs/aigit/machines/{}", a.machine_id());
    let old_manifest_oid = cluster.remote_refs()[&mref].clone();

    a.write(&wa, "x.txt", "v2\n");
    let v2 = a.publish(&wa)["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    let b_ver = b
        .open_changes()
        .into_iter()
        .find(|c| c["id"] == c1)
        .unwrap()["latest"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(b_ver, v2);

    // 模拟旧现状单后到。
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &old_manifest_oid]);
    b.run_once_ok();
    let b_ver_after = b
        .open_changes()
        .into_iter()
        .find(|c| c["id"] == c1)
        .unwrap()["latest"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(b_ver_after, v2, "stale manifest must not regress version");
}

fn write_fake_manifest_ref(m: &common::Machine, refname: &str, json_bytes: &[u8]) {
    let git = aigit_plugin_kit::platform::git_program();
    let blob = m
        .inner
        .exec(
            git,
            m.repo(),
            &["hash-object", "-w", "--stdin"],
            &[],
            Some(json_bytes),
        )
        .out
        .trim()
        .to_string();
    let tree = m
        .inner
        .exec(
            git,
            m.repo(),
            &["mktree"],
            &[],
            Some(format!("100644 blob {blob}\tmanifest.json\n").as_bytes()),
        )
        .out
        .trim()
        .to_string();
    let commit = m
        .inner
        .exec(
            git,
            m.repo(),
            &["commit-tree", &tree],
            &[],
            Some(b"manifest\n"),
        )
        .out
        .trim()
        .to_string();
    m.inner.git(m.repo(), &["update-ref", refname, &commit]);
}

#[test]
fn format_and_merge_rules_alarms_appear_in_status() {
    let cluster = Cluster::new("alarms", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    write_fake_manifest_ref(
        a,
        "refs/aigit/remote/origin/machines/future01",
        br#"{"format":99,"machine":"future01","written":1700000000,"seq":5}"#,
    );
    write_fake_manifest_ref(
        a,
        "refs/aigit/remote/origin/machines/other001",
        br#"{"format":1,"machine":"other001","name":"other","site":"h:/o","written":1700000000,"seq":2,"main":"0000","merge_rules":"deadbeef00000000","changes":{},"kept":{}}"#,
    );

    let st = a.status_json();
    let codes: Vec<&str> = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["code"].as_str())
        .collect();
    assert!(codes.contains(&"format"), "codes={codes:?}");
    assert!(codes.contains(&"merge_rules"), "codes={codes:?}");

    // 确认 `aigit status --json` 能汇总多机插件的警报（kind/text 与 code/message 均在）。
    let core_st = a.inner.aigit(a.repo(), &["status", "--json"]);
    let multi_entry = core_st["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "multi")
        .expect("multi plugin entry in aigit status --json");
    assert_eq!(multi_entry["ok"], true, "{multi_entry}");
    assert_eq!(multi_entry["alarm_count"], 2, "{multi_entry}");
}

#[test]
fn crash_between_every_step_recovers_identically() {
    // 逐步在 ask / fetch / push 前后用故障注入杀进程，重跑后与正常跑一模一样（场景 7）。
    for point in [
        "ask:1=kill_before",
        "ask:1=kill_after",
        "fetch:1=kill_before",
        "fetch:1=kill_after",
        "push:1=kill_before",
        "push:1=kill_after",
        "fetch:2=kill_before",
        "fetch:2=kill_after",
    ] {
        let cluster = Cluster::new("kill-step", &["alpha", "beta"]);
        let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
        a.install_origin();
        b.install_origin();

        let wa = a.connect("wa");
        let wb = b.connect("wb");
        a.write(&wa, "a.txt", "alpha v1\n");
        let ca = a.publish(&wa)["status"]["change"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let va = a.publish(&wa)["status"]["version"]["commit"]
            .as_str()
            .unwrap()
            .to_string();
        a.run_once_ok();

        b.write(&wb, "b.txt", "beta v1\n");
        let cb = b.publish(&wb)["status"]["change"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let vb = b.publish(&wb)["status"]["version"]["commit"]
            .as_str()
            .unwrap()
            .to_string();

        // 在乙的这一轮里同时需要拉甲的现状单（fetch:1）、推乙的新版本与现状单（push:1）、拉甲的版本（fetch:2）。
        let killed = b.multi_env(
            &["run", "--once", "--json"],
            &[("AIGIT_TEST_ERRORPOINT", point)],
        );
        assert_eq!(
            killed.code, 86,
            "point {point} should exit 86: {} {}",
            killed.out, killed.err
        );

        // 重跑恢复。
        b.run_once_ok();
        a.run_once_ok();

        let refs = cluster.remote_refs();
        assert!(
            refs.contains_key(&format!("refs/aigit/v/{ca}/{va}")),
            "point={point}: missing alpha ref"
        );
        assert!(
            refs.contains_key(&format!("refs/aigit/v/{cb}/{vb}")),
            "point={point}: missing beta ref"
        );
        assert_eq!(a.open_changes().len(), 2, "point={point}: alpha open");
        assert_eq!(b.open_changes().len(), 2, "point={point}: beta open");
    }
}

#[test]
fn push_succeeded_but_reply_lost_does_not_repush_or_redelete() {
    let cluster = Cluster::new("lost-reply", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "f.txt", "v1\n");
    let p1 = a.publish(&wa);
    let cid = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    // 换 v2，并在推送时注入 lost_reply（远端已收到，本机当失败，场景 8）。
    a.write(&wa, "f.txt", "v2\n");
    let v2 = a.publish(&wa)["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let lost = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:1=lost_reply")],
    );
    assert_ne!(lost.code, 0);
    assert_eq!(lost.json["error"], "offline");

    // 验证远端已经收到了 v2 并删掉了 v1。
    let refs = cluster.remote_refs();
    assert!(refs.contains_key(&format!("refs/aigit/v/{cid}/{v2}")));
    assert!(!refs.contains_key(&format!("refs/aigit/v/{cid}/{v1}")));

    // 下一轮用 GIT_TRACE2_EVENT 确认不重推、不多删（0 次 git push）。
    let trace_dir = cluster.root.join("trace-lost");
    fs::create_dir_all(&trace_dir).unwrap();
    let next = a.multi_env(
        &["run", "--once", "--json"],
        &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())],
    );
    assert_eq!(next.code, 0, "{} {}", next.out, next.err);
    assert_eq!(next.json["pushed_versions"], 0);
    assert_eq!(next.json["deleted_refs"], 0);
    assert_eq!(next.json["pushed_manifest"], false);

    let gits = collect_git_trace(&trace_dir);
    assert!(
        !gits.iter().any(|g| g == "push"),
        "next round after lost_reply must not run git push: {gits:?}"
    );
}

#[test]
fn offline_works_normally_without_alarms_and_catches_up_on_reconnect() {
    let cluster = Cluster::new("offline", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 断网：把远端地址指到不存在的目录（场景 6）。
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", "/no/such/offline/dir"],
    );

    let wa1 = a.connect("wa1");
    let wa2 = a.connect("wa2");
    a.write(&wa1, "landed.txt", "offline landing\n");
    a.land(&wa1);
    let local_main = a.main_commit();

    a.write(&wa2, "open.txt", "offline open\n");
    let open_cid = a.publish(&wa2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let off = a.run_once();
    assert_ne!(off.code, 0);
    assert_eq!(off.json["error"], "offline");

    // status 写离线、无警报。
    let st = a.status_json();
    assert!(st["offline_since"].is_i64(), "expected offline_since: {st}");
    assert_eq!(st["alarms"], json!([]));
    assert!(st["summary"].as_str().unwrap().contains("离线"));
    assert_eq!(st["trunk"]["unshared_landings"], 1);

    // 恢复网络：本机在前的主干和开着的改动一起推上去，离线标记清除。
    a.inner.git(
        a.repo(),
        &[
            "remote",
            "set-url",
            "origin",
            cluster.remote.to_str().unwrap(),
        ],
    );
    let back = a.run_once_ok();
    assert_eq!(back["pushed_main"], true);
    assert!(back["pushed_versions"].as_u64().unwrap() >= 1);

    let st2 = a.status_json();
    assert!(
        st2["offline_since"].is_null(),
        "offline_since should clear: {st2}"
    );
    assert_eq!(st2["alarms"], json!([]));
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(local_main.as_str())
    );
    assert!(
        cluster
            .remote_refs()
            .keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{open_cid}/")))
    );
}

fn copy_dir_all(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &to);
        } else if ty.is_file() {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}
