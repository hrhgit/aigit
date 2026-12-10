//! 在做的版本同步：冲突发现（1）、换新版删旧引用、基线未到（9）、关闭规则（11 前半）、
//! 本机手动关掉远端改动、远端换空恢复（12）、主干 behind/diverged 照实报告。

mod common;
use common::Cluster;
use serde_json::json;

#[test]
fn two_machines_edit_same_file_and_both_detect_conflict() {
    let cluster = Cluster::new("conflict", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "shared.txt", "alpha edit\nbase line 2\n");
    b.write(&wb, "shared.txt", "beta edit\nbase line 2\n");

    let pa = a.publish(&wa);
    let pb = b.publish(&wb);
    let ca = pa["status"]["change"]["id"].as_str().unwrap().to_string();
    let cb = pb["status"]["change"]["id"].as_str().unwrap().to_string();

    // 互相跑一轮：两边都看到对方的改动，且两边中心都记了 conflict_found（场景 1）。
    a.run_once_ok();
    b.run_once_ok();
    a.run_once_ok();

    let a_ids: Vec<String> = a
        .open_changes()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    let b_ids: Vec<String> = b
        .open_changes()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        a_ids.contains(&ca) && a_ids.contains(&cb),
        "a_ids={a_ids:?}"
    );
    assert!(
        b_ids.contains(&ca) && b_ids.contains(&cb),
        "b_ids={b_ids:?}"
    );

    let a_conf = a.events("conflict_found");
    let b_conf = b.events("conflict_found");
    assert!(!a_conf.is_empty(), "alpha should record conflict_found");
    assert!(!b_conf.is_empty(), "beta should record conflict_found");

    // 换新版：只留最新一版，远端旧版本引用被删掉。
    let v1 = pa["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.write(&wa, "shared.txt", "alpha edit v2\nbase line 2\n");
    let pa2 = a.publish(&wa);
    let v2 = pa2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(v1, v2);

    let r_a = a.run_once_ok();
    assert_eq!(r_a["pushed_versions"], 1);
    assert_eq!(r_a["deleted_refs"], 1);

    let remote_refs = cluster.remote_refs();
    assert!(!remote_refs.contains_key(&format!("refs/aigit/v/{ca}/{v1}")));
    assert!(remote_refs.contains_key(&format!("refs/aigit/v/{ca}/{v2}")));

    b.run_once_ok();
    let b_ch = b
        .open_changes()
        .into_iter()
        .find(|c| c["id"] == ca)
        .expect("beta sees alpha change");
    assert_eq!(b_ch["latest"]["commit"], v2);
}

#[test]
fn waiting_for_base_when_remote_landed_and_continued() {
    let cluster = Cluster::new("waiting", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 甲在本机落了地，在上面接着改并记版本（基线是甲的新主干）。
    let wa = a.connect("wa");
    a.write(&wa, "a_file.txt", "first landing\n");
    a.land(&wa);
    let landed_main = a.main_commit();

    a.write(&wa, "a_file.txt", "after landing\n");
    let p2 = a.publish(&wa);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    // 甲把主干（ahead）和 c2 推上去；乙在第一轮不会合 behind 主干，所以收不了 c2。
    let ra = a.run_once_ok();
    assert_eq!(ra["pushed_main"], true);
    let rb = b.run_once_ok();
    assert_eq!(rb["waiting"], 1);

    // 乙的 status：trunk.relation == "behind"，summary 写明主干落后，waiting 里有 c2，无警报（场景 9）。
    let st = b.status_json();
    assert_eq!(st["trunk"]["relation"], "behind");
    assert!(
        st["summary"]
            .as_str()
            .unwrap()
            .contains("主干落后，这一版的同步程序还不会合")
    );
    assert_eq!(st["alarms"], json!([]));
    let waiting = st["waiting"].as_array().unwrap();
    assert_eq!(waiting.len(), 1, "waiting={waiting:?}");
    assert_eq!(waiting[0]["change"], c2);
    assert_eq!(waiting[0]["machine"], a.machine_id());
    assert_eq!(waiting[0]["commit"], v2);
    assert_eq!(waiting[0]["base"], landed_main);
    assert!(
        !b.open_changes().iter().any(|c| c["id"] == c2),
        "beta center must not contain waiting change yet"
    );
}

#[test]
fn close_rules_absent_manifest_landing_and_queued_guard() {
    let cluster = Cluster::new("close-rules", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 1. 两个改动同步到乙：c_close（稍后关闭）、c_queued（稍后在乙排队落地）。
    let wa1 = a.connect("wa1");
    let wa2 = a.connect("wa2");
    a.write(&wa1, "f1.txt", "one\n");
    a.write(&wa2, "f2.txt", "two\n");
    let c1 = a.publish(&wa1)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let p2 = a.publish(&wa2);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(b.open_changes().len(), 2);

    // 2. 整张现状单不在远端时：乙一个都不关。
    let a_mref = format!("refs/aigit/machines/{}", a.machine_id());
    cluster.delete_remote_ref(&a_mref);
    b.run_once_ok();
    assert_eq!(
        b.open_changes().len(),
        2,
        "absent manifest must not close any change"
    );

    // 恢复甲的现状单。
    a.run_once_ok();

    // 3. 在乙安装一个返回 pending 的 pre-land hook，给 c2 排一个落地条目。
    let hook = b.data_dir().join("hooks").join("pre-land");
    aigit_plugin_kit::testing::write_exec(
        &hook,
        "#!/bin/sh\nprintf '{\"decision\":\"pending\",\"message\":\"hold for test\"}\\n'\nexit 0\n",
    );
    let enq = b.request(&json!({"op": "enqueue", "change": c2, "version": v2}));
    assert_eq!(enq["ok"], true, "{enq}");

    // 甲关掉 c1 和 c2。
    a.request(&json!({"op": "close", "change": c1, "reason": "closed"}));
    a.request(&json!({"op": "close", "change": c2, "reason": "closed"}));
    a.run_once_ok();

    // 乙跑一轮：c1 跟着关；c2 因为乙正排着落地，先不关（场景 11 前半）。
    b.run_once_ok();
    let b_open: Vec<String> = b
        .open_changes()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!b_open.contains(&c1), "c1 should be closed on beta");
    assert!(b_open.contains(&c2), "queued c2 must stay open on beta");

    // 取消乙的排队并移除 pending hook 后，下一轮 c2 跟着关掉。
    let entry_id = enq["entry"].as_i64().unwrap();
    b.request(&json!({"op": "cancel", "entry": entry_id}));
    std::fs::remove_file(&hook).unwrap();
    b.run_once_ok();
    assert!(
        !b.open_changes().iter().any(|c| c["id"] == c2),
        "c2 should close once no longer queued"
    );
}

#[test]
fn landed_version_moves_to_kept_after_shared_main() {
    let cluster = Cluster::new("kept-shared", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    let wa0 = a.connect("wa0");
    a.write(&wa0, "ok.txt", "shared landing\n");
    let p0 = a.publish(&wa0);
    let c0 = p0["status"]["change"]["id"].as_str().unwrap().to_string();
    let v0 = p0["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.land(&wa0);
    a.run_once_ok(); // 推主干并写现状单
    a.run_once_ok(); // 进了 shared_main，挪进 kept
    let kept_ref = format!("refs/aigit/v/{c0}/{v0}");
    assert!(
        cluster.remote_refs().contains_key(&kept_ref),
        "landed version should be retained in kept when keepDays=14"
    );
    let m_json: serde_json::Value = serde_json::from_str(&a.inner.git(
        a.repo(),
        &[
            "show",
            &format!("refs/aigit/machines/{}:manifest.json", a.machine_id()),
        ],
    ))
    .unwrap();
    assert!(m_json["kept"][&c0].is_object(), "manifest kept={m_json}");

    // keepDays = 0 表示“一直留”：再跑一轮仍保留在 kept 与远端。
    a.config("aigit-multi.keepDays", "0");
    let wa_nudge = a.connect("wa_nudge");
    a.write(&wa_nudge, "nudge.txt", "nudge\n");
    a.publish(&wa_nudge);
    a.run_once_ok();
    assert!(
        cluster.remote_refs().contains_key(&kept_ref),
        "keepDays=0 must keep landed version ref forever"
    );
}

#[test]
fn change_with_unshared_landing_is_not_closed_on_other_machine() {
    let cluster = Cluster::new("landing-diverged", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 先在相同主干上把 c3 同步到乙，再让乙推新提交到 shared_main，使甲分叉。
    let wa3 = a.connect("wa3");
    a.write(&wa3, "f3.txt", "alpha landing\n");
    let c3 = a.publish(&wa3)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|c| c["id"] == c3));

    let wb = b.connect("wb");
    b.write(&wb, "b_only.txt", "beta main\n");
    b.land(&wb);
    b.run_once_ok();

    a.land(&wa3);
    a.run_once_ok();
    let st_a = a.status_json();
    assert_eq!(st_a["trunk"]["relation"], "diverged");
    assert!(st_a["trunk"]["unshared_landings"].as_u64().unwrap() >= 1);
    assert!(
        st_a["summary"]
            .as_str()
            .unwrap()
            .contains("主干分叉，这一版的同步程序还不会合")
    );
    assert_eq!(st_a["alarms"], json!([]));

    b.run_once_ok();
    assert!(
        b.open_changes().iter().any(|c| c["id"] == c3),
        "change with landing in manifest must not be closed on beta"
    );
}

#[test]
fn closed_here_stops_receiving_and_appears_in_status() {
    let cluster = Cluster::new("closed-here", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "file.txt", "v1\n");
    let c1 = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();

    // 乙手动关掉甲的改动。
    b.request(&json!({"op": "close", "change": c1, "reason": "closed"}));
    assert!(!b.open_changes().iter().any(|c| c["id"] == c1));

    // 甲继续发新版。
    a.write(&wa, "file.txt", "v2\n");
    a.publish(&wa);
    a.run_once_ok();

    // 乙不再收它的新版本，status.closed_here 里列出它。
    b.run_once_ok();
    assert!(!b.open_changes().iter().any(|c| c["id"] == c1));
    let st = b.status_json();
    let closed_here = st["closed_here"].as_array().unwrap();
    assert_eq!(closed_here.len(), 1, "{closed_here:?}");
    assert_eq!(closed_here[0]["change"], c1);
    assert_eq!(closed_here[0]["machine"], a.machine_id());
}

#[test]
fn remote_replaced_with_empty_repo_recovers_all_refs_without_closing() {
    let cluster = Cluster::new("empty-remote", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "a.txt", "from a\n");
    b.write(&wb, "b.txt", "from b\n");
    let ca = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cb = b.publish(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    a.run_once_ok();
    b.run_once_ok();
    a.run_once_ok();
    assert_eq!(a.open_changes().len(), 2);
    assert_eq!(b.open_changes().len(), 2);

    // 远端换成一个全新的空裸仓库（场景 12）。
    cluster.replace_remote_with_empty();
    assert!(cluster.remote_refs().is_empty());

    // 两台各跑一轮：各自把自己名下的主干、现状单、版本引用全推回去，且没有任何改动被关。
    a.run_once_ok();
    b.run_once_ok();

    assert_eq!(
        a.open_changes().len(),
        2,
        "alpha must not close beta's change"
    );
    assert_eq!(
        b.open_changes().len(),
        2,
        "beta must not close alpha's change"
    );

    let refs = cluster.remote_refs();
    assert!(refs.contains_key("refs/heads/main"));
    assert!(refs.contains_key(&format!("refs/aigit/machines/{}", a.machine_id())));
    assert!(refs.contains_key(&format!("refs/aigit/machines/{}", b.machine_id())));
    assert!(
        refs.keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{ca}/")))
    );
    assert!(
        refs.keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{cb}/")))
    );
}
