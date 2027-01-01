//! 机器身份与故障恢复：机器号重复（13）、注销与接回（14）、旧现状单后到（20）、
//! format/merge_rules 警报、每步之间被杀恢复（7）、推送成功回答丢失（8）、断网重连（6）。

use crate::common::{Cluster, collect_git_trace, write_manifest_commit};
use aigit_multi::manifest::{self, Manifest, ParsedManifest};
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

    copy_dir_all(&a.data_dir(), &b.data_dir());
    let _ = fs::remove_dir_all(b.data_dir().join("multi"));
    b.config("aigit-multi.remote", "origin");
    b.config("aigit-multi.pushInterval", "0");
    b.inner.aigit(
        b.repo(),
        &["plugin", "add", "multi", "--on-event", "--status"],
    );

    // 乙跑一轮：停下报 duplicate_machine，远端不动。
    let r = b.run_once();
    assert_ne!(r.code, 0);
    assert_eq!(r.json["error"], "duplicate_machine");
    assert_eq!(cluster.remote_refs(), remote_before);

    let st = b.status_json();
    let alarms = st["alarms"].as_array().unwrap();
    let dup = alarms
        .iter()
        .find(|x| x["kind"] == "duplicate_machine")
        .expect("duplicate_machine alarm");
    assert!(dup.get("code").is_none() && dup.get("message").is_none());
    let dup_text = dup["text"]
        .as_str()
        .unwrap()
        .replace(&a.repo().display().to_string(), "<repo>");
    assert!(
        !dup_text.contains("aigit-multi"),
        "unexpected text: {dup_text}"
    );

    // 不带 --moved 重跑 install 仍被挡住。
    let blocked = b.multi(&["install", "origin", "--json"]);
    assert_ne!(blocked.code, 0);
    assert_eq!(blocked.json["error"], "duplicate_machine");

    // install --moved 接管后，远端现状单更新为乙的 site 且推出乙的新版本。
    let moved = b.multi(&["install", "origin", "--moved", "--json"]);
    assert_eq!(moved.code, 0, "{} {}", moved.out, moved.err);
    b.config("aigit-multi.pushInterval", "0");
    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "after move\n");
    let pb = b.publish(&wb);
    let cb = pb["status"]["change"]["id"].as_str().unwrap().to_string();
    let vb = pb["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();
    assert_eq!(b.status_json()["alarms"], json!([]));
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{cb}/{vb}"))
    );
    let m_after = cluster.remote_manifest_json(&b.machine_id());
    assert!(
        m_after["site"]
            .as_str()
            .unwrap()
            .contains(&b.repo().file_name().unwrap().to_string_lossy().to_string())
            || m_after["changes"].get(&cb).is_some()
    );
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

    // 同名歧义列出两台对端机器（不含本机）；把本机也改成同名不引起假歧义。
    g.config("aigit.machineName", "beta");
    g.run_once_ok();
    let amb = a.multi(&["forget", "beta", "--json"]);
    assert_ne!(amb.code, 0);
    assert_eq!(amb.json["error"], "ambiguous");
    let amb_msg = amb.json["message"].as_str().unwrap();
    assert!(amb_msg.contains(&b.machine_id()) && amb_msg.contains(&g.machine_id()));

    g.config("aigit.machineName", "gamma");
    g.run_once_ok();
    a.config("aigit.machineName", "beta");
    a.run_once_ok();

    // 注销 beta（本机与 beta 同名，但排除本机后唯一命中 beta）。
    let fg = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    assert_eq!(fg.json["machine"], b.machine_id());
    assert_eq!(fg.json["name"], "beta");
    assert_eq!(fg.json["already_forgotten"], false);
    assert_eq!(fg.json["closed_changes"], 1);
    assert!(!a.open_changes().iter().any(|c| c["id"] == cb));

    let f_json = cluster.remote_manifest_json(&b.machine_id());
    assert_eq!(f_json["forgotten"], true);
    assert_eq!(f_json["name"], "beta");
    assert!(
        !cluster
            .remote_refs()
            .keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{cb}/")))
    );

    // 重复按原名 forget beta 返回 already_forgotten: true 且仍带 name 字段。
    let fg2 = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(fg2.code, 0, "{} {}", fg2.out, fg2.err);
    assert_eq!(fg2.json["already_forgotten"], true);
    assert_eq!(fg2.json["name"], "beta");
    // 不允许匹配字面量 "<已注销>"。
    let bad_lit = a.multi(&["forget", "<已注销>", "--json"]);
    assert_ne!(bad_lit.code, 0);
    assert_eq!(bad_lit.json["error"], "not_found");

    g.run_once_ok();
    assert!(!g.open_changes().iter().any(|c| c["id"] == cb));

    // beta 自己再跑停下报 forgotten，重跑 install 接回来后 alpha 与 gamma 都认新单。
    let rb = b.run_once();
    assert_ne!(rb.code, 0);
    assert_eq!(rb.json["error"], "forgotten");
    assert!(
        b.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "forgotten")
    );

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
    g.run_once_ok();
    assert!(a.open_changes().iter().any(|c| c["id"] == cb2));
    assert!(g.open_changes().iter().any(|c| c["id"] == cb2));
}

#[test]
fn stale_manifest_does_not_overwrite_newer_unit_and_end_to_end() {
    let mk = |seq: i64| {
        ParsedManifest::Active(Box::new(Manifest {
            format: aigit_multi_kit::MANIFEST_FORMAT,
            machine: "m1".into(),
            name: "n1".into(),
            site: "h:/p".into(),
            written: 1_700_000_000 + seq,
            seq,
            branch: "main".into(),
            main: "0000".into(),
            synced_shared: None,
            merge_rules: "1111".into(),
            changes: BTreeMap::new(),
            landed: BTreeMap::new(),
            pins: Default::default(),
            facts: BTreeMap::new(),
            parts: Default::default(),
            drafts_paused: false,
        }))
    };
    assert!(manifest::is_newer(&mk(20), Some(&mk(15))));
    assert!(!manifest::is_newer(&mk(15), Some(&mk(20))));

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
    let new_manifest_oid = cluster.remote_refs()[&mref].clone();
    b.run_once_ok();

    let acc_ref = format!("refs/aigit/remote/origin/machines/{}", a.machine_id());
    assert_eq!(b.local_refs(&acc_ref)[&acc_ref], new_manifest_oid);

    // 远端回拨成旧现状单：乙不覆写已收下抄本，不退回 v1，且下一轮能走空转快路径（F-32）。
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &old_manifest_oid]);
    b.run_once_ok();
    assert_eq!(b.local_refs(&acc_ref)[&acc_ref], new_manifest_oid);
    let b_ver_after = b
        .open_changes()
        .into_iter()
        .find(|c| c["id"] == c1)
        .unwrap()["latest"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(b_ver_after, v2);
    // 稳态后再跑一轮应命中空转快路径（seen 已记下回拨的 old_manifest_oid，不再反复重拉）。
    b.run_once_ok();
    let idle = b.run_once_ok();
    assert_eq!(idle["noop"], true, "idle={idle}");
}

#[test]
fn format_and_merge_rules_alarms_appear_in_status() {
    let cluster = Cluster::new("alarms", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    // 经真实远端写入两份对端现状单，再跑一轮由 peer_sync 收下并让 status 现算警报。
    let future_oid = write_manifest_commit(
        a,
        br#"{"format":99,"machine":"future01","written":1700000000,"seq":5}"#,
    );
    let diff_rules_oid = write_manifest_commit(
        a,
        br#"{"format":2,"machine":"other001","versions":[],"branch":"main","name":"other","site":"h:/o","written":1700000000,"seq":2,"main":"0000","merge_rules":"deadbeef00000000","changes":{},"landed":{}}"#,
    );
    a.inner.git(
        a.repo(),
        &[
            "push",
            "-q",
            "origin",
            &format!("{future_oid}:refs/aigit/machines/future01"),
            &format!("{diff_rules_oid}:refs/aigit/machines/other001"),
        ],
    );
    a.run_once_ok();

    let st = a.status_json();
    let alarms = st["alarms"].as_array().unwrap();
    let kinds: Vec<&str> = alarms.iter().filter_map(|x| x["kind"].as_str()).collect();
    assert!(kinds.contains(&"format"), "alarms={alarms:?}");
    assert!(kinds.contains(&"merge_rules"), "alarms={alarms:?}");
    for al in alarms {
        assert!(al.get("code").is_none() && al.get("message").is_none());
        assert!(
            !al["text"].as_str().unwrap().contains("aigit-multi"),
            "alarm text must not include plugin name: {al}"
        );
    }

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
    // 覆盖 ask / fetch(step2) / push:1(加版本) / push:2(换现状单) / push:3(删旧版) / fetch(theirs)。
    let points = [
        "ask:1=kill_before",
        "ask:1=kill_after",
        "fetch:1=kill_before",
        "fetch:1=kill_after",
        "seen:1=kill_after",
        "push:1=kill_before",
        "push:1=kill_after",
        "push:2=kill_before",
        "push:2=kill_after",
        "push:3=kill_before",
        "push:3=kill_after",
        "fetch:2=kill_before",
        "fetch:2=kill_after",
    ];
    Cluster::replay_cases(
        "kill-step",
        &["alpha", "beta"],
        points,
        prepare_faults,
        check_recovery,
    );
}

struct ExpectedRefs {
    present: [String; 3],
    removed: String,
}

fn prepare_faults(cluster: &Cluster) -> ExpectedRefs {
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "a.txt", "alpha v1\n");
    let pa = a.publish(&wa);
    let ca = pa["status"]["change"]["id"].as_str().unwrap().to_string();
    let va = pa["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    // 乙先推一版 v_old，再改 v_new，确保本轮同时有加版本(push:1)、换单(push:2)、删旧版(push:3)。
    b.write(&wb, "b.txt", "beta v0\n");
    let pb0 = b.publish(&wb);
    let cb = pb0["status"]["change"]["id"].as_str().unwrap().to_string();
    let vb0 = pb0["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    b.run_once_ok();

    // 甲推一个新改动让乙的 fetch:1 与 fetch:2 也都有活干。
    let wa2 = a.connect("wa2");
    a.write(&wa2, "a2.txt", "alpha2\n");
    let pa2 = a.publish(&wa2);
    let ca2 = pa2["status"]["change"]["id"].as_str().unwrap().to_string();
    let va2 = pa2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    b.write(&wb, "b.txt", "beta v1\n");
    let vb1 = b.publish(&wb)["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    ExpectedRefs {
        present: [
            format!("refs/aigit/v/{ca}/{va}"),
            format!("refs/aigit/v/{ca2}/{va2}"),
            format!("refs/aigit/v/{cb}/{vb1}"),
        ],
        removed: format!("refs/aigit/v/{cb}/{vb0}"),
    }
}

fn check_recovery(cluster: &Cluster, expected: &ExpectedRefs, point: &str) {
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    let killed = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", point)],
    );
    assert_eq!(
        killed.code, 86,
        "point={point}: {} {}",
        killed.out, killed.err
    );

    // 重跑恢复；删 state.json 顺带触发每日清扫，保证 push:2->3 被杀遗留的 vb0 也被清掉。
    let _ = fs::remove_file(b.data_dir().join("multi").join("state.json"));
    b.run_once_ok();
    a.run_once_ok();

    let refs = cluster.remote_refs();
    for name in &expected.present {
        assert!(refs.contains_key(name), "point={point}: missing {name}");
    }
    assert!(
        !refs.contains_key(&expected.removed),
        "point={point}: vb0 leaked"
    );
    assert_eq!(a.open_changes().len(), 3, "{point}");
    assert_eq!(b.open_changes().len(), 3, "{point}");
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

    // 换 v2，在 Step 2（换现状单，push:2）注入 lost_reply：远端已收到 v2 与新现状单。
    a.write(&wa, "f.txt", "v2\n");
    let v2 = a.publish(&wa)["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let lost = a.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:2=lost_reply")],
    );
    assert_ne!(lost.code, 0);
    assert_eq!(lost.json["error"], "offline");

    let refs = cluster.remote_refs();
    assert!(refs.contains_key(&format!("refs/aigit/v/{cid}/{v2}")));

    // 下一轮确认不重推（0 次 git push）。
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
    let _ = v1;
}

#[test]
fn offline_works_normally_without_alarms_and_catches_up_on_reconnect() {
    let cluster = Cluster::new("offline", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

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

    let st = a.status_json();
    assert!(st["offline_since"].is_i64(), "expected offline_since: {st}");
    assert_eq!(st["alarms"], json!([]));
    assert!(aigit_multi::status::render(&st).contains("离线"));
    assert_eq!(st["trunk"]["unshared_landings"], 1);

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
    assert!(st2["offline_since"].is_null());
    assert_eq!(st2["alarms"], json!([]));
    assert_eq!(st2["trunk"]["relation"], "same");
    assert_eq!(st2["trunk"]["unshared_landings"], 0);
    let refs = cluster.remote_refs();
    assert_eq!(
        refs.get("refs/heads/main").map(String::as_str),
        Some(local_main.as_str())
    );
    assert!(
        refs.keys()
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

#[test]
fn shared_main_fetch_uses_the_observed_commit_and_checks_the_local_old_value() {
    let c = Cluster::new("main-fetch-race", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    let run = ["run", "--once", "--json"];
    let shared = "refs/remotes/origin/main";
    let base = b.main_commit();
    let first = a.manual_commit_on_main("first", "1", "first");
    a.inner.git(a.repo(), &["push", "origin", "main"]);

    let paused =
        crate::common::PausedRun::spawn(b, &run, "before_fetch", c.root.join("ask-race"), &[]);
    paused.wait_ready("shared main observed");
    let second = a.manual_commit_on_main("second", "2", "second");
    a.inner.git(a.repo(), &["push", "origin", "main"]);
    let out = paused.release_and_wait("fetch the observed main");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(b.main_commit(), first);
    assert_eq!(b.local_refs(shared)[shared], first);

    let paused =
        crate::common::PausedRun::spawn(b, &run, "after_fetch", c.root.join("write-race"), &[]);
    paused.wait_ready("objects stored before writing tracking refs");
    assert_eq!(b.local_refs(shared)[shared], first);
    b.inner
        .git(b.repo(), &["update-ref", shared, &base, &first]);
    let out = paused.release_and_wait("reject stale expected value");
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(b.local_refs(shared)[shared], base);
    assert_eq!(b.main_commit(), first);

    b.run_once_ok();
    assert_eq!(b.local_refs(shared)[shared], second);
    assert_eq!(b.main_commit(), second);
    assert_eq!(c.remote_refs()["refs/heads/main"], second);
}
