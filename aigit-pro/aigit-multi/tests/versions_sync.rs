//! 在做的版本同步：冲突发现（1）、换新版删旧引用、基线未到（9）、关闭规则（11 前半）、
//! `landed` 保留期与 `keepDays=0`、本机手动关掉远端改动、远端换空恢复（12）。

use crate::common::Cluster;
use serde_json::json;

#[test]
fn two_machines_edit_same_file_and_both_detect_conflict() {
    let cluster = Cluster::new("conflict", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    assert_ne!(a.machine_id(), b.machine_id());

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "shared.txt", "alpha edit\nbase line 2\n");
    b.write(&wb, "shared.txt", "beta edit\nbase line 2\n");

    let pa = a.publish(&wa);
    let pb = b.publish(&wb);
    let ca = pa["status"]["change"]["id"].as_str().unwrap().to_string();
    let cb = pb["status"]["change"]["id"].as_str().unwrap().to_string();

    a.run_once_ok();
    b.run_once_ok();
    a.run_once_ok();

    let a_open = a.open_changes();
    let b_open = b.open_changes();
    let a_cb = a_open
        .iter()
        .find(|c| c["id"] == cb)
        .expect("alpha sees cb");
    let b_ca = b_open.iter().find(|c| c["id"] == ca).expect("beta sees ca");
    assert_eq!(a_cb["dir"]["machine"], b.machine_id());
    assert_eq!(b_ca["dir"]["machine"], a.machine_id());

    let a_conf = a.events("conflict_found");
    let b_conf = b.events("conflict_found");
    assert!(
        a_conf.iter().any(|e| {
            e["data"]["paths"]
                .as_array()
                .is_some_and(|p| p.iter().any(|x| x == "shared.txt"))
        }),
        "alpha conflict_found={a_conf:?}"
    );
    assert!(
        b_conf.iter().any(|e| {
            e["data"]["paths"]
                .as_array()
                .is_some_and(|p| p.iter().any(|x| x == "shared.txt"))
        }),
        "beta conflict_found={b_conf:?}"
    );

    // 换新版：只留最新一版，远端旧版本引用被删掉，对端暂存引用也清干净。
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
    assert!(
        b.local_refs(&format!("refs/aigit/remote/origin/v/{ca}/"))
            .is_empty(),
        "staging refs should be cleaned after publish"
    );
}

#[test]
fn waiting_for_base_when_remote_landed_and_continued() {
    let cluster = Cluster::new("waiting", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 乙先落地并推进共有主干，甲在 main 上手工提交冲突改动（触发 main_conflict），
    // 使甲主干暂未进共有主干而版本照推；随后甲在本地落地并基于本地主干发新版 c2。
    let wb = b.connect("wb");
    b.write(&wb, "shared.txt", "beta shared\nbase line 2\n");
    b.land(&wb);
    b.run_once_ok();

    a.manual_commit_on_main("shared.txt", "alpha manual\nbase line 2\n", "alpha manual");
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

    let ra = a.run_once_ok();
    assert_eq!(ra["pushed_main"], false);
    let rb = b.run_once_ok();
    assert_eq!(rb["waiting"], 1);

    // 暂存引用留在乙本地；status 现算 waiting，无警报，JSON 无 summary 字段。
    let staging = b.local_refs(&format!("refs/aigit/remote/origin/v/{c2}/"));
    assert!(staging.contains_key(&format!("refs/aigit/remote/origin/v/{c2}/{v2}")));

    let st = b.status_json();
    assert!(st.get("summary").is_none(), "summary removed: {st}");
    assert_eq!(st["trunk"]["relation"], "same");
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

    // 整张现状单不在远端时：乙一个都不关，status 标出 missing_on_remote。
    let a_id = a.machine_id();
    let a_mref = format!("refs/aigit/machines/{a_id}");
    cluster.delete_remote_ref(&a_mref);
    b.run_once_ok();
    assert_eq!(b.open_changes().len(), 2);
    let st_missing = b.status_json();
    let a_row = st_missing["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == a_id)
        .expect("alpha row in beta status");
    assert_eq!(a_row["missing_on_remote"], true, "{a_row}");
    assert!(aigit_multi::status::render(&st_missing).contains("远端上不见了"));

    // 恢复甲的现状单。
    a.run_once_ok();

    // 在乙给 c2 排一个 pending 落地条目。
    let hook = b.data_dir().join("hooks").join("pre-land");
    aigit_test_kit::write_exec(
        &hook,
        "#!/bin/sh\nprintf '{\"decision\":\"pending\",\"message\":\"hold for test\"}\\n'\nexit 0\n",
    );
    let enq = b.request(&json!({"op": "enqueue", "change": c2, "version": v2}));
    assert_eq!(enq["ok"], true, "{enq}");

    a.batch_close(&[c1.clone(), c2.clone()]);
    a.run_once_ok();

    b.run_once_ok();
    let b_open: Vec<String> = b
        .open_changes()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!b_open.contains(&c1), "c1 should be closed on beta");
    assert!(b_open.contains(&c2), "queued c2 must stay open on beta");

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
fn landed_version_stays_in_landed_and_keep_days_zero_drops_shared() {
    let cluster = Cluster::new("landed-shared", &["alpha"]);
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
    let landing_sha = a.main_commit();
    a.run_once_ok();

    let kept_ref = format!("refs/aigit/v/{c0}/{v0}");
    let refs = cluster.remote_refs();
    assert!(
        refs.contains_key(&kept_ref),
        "landed version should be retained in landed when keepDays=14"
    );
    let a_id = a.machine_id();
    let m_json = cluster.remote_manifest_json(&a_id);
    assert!(
        m_json.get("kept").is_none(),
        "no legacy kept field: {m_json}"
    );
    assert_eq!(m_json["landed"][&landing_sha]["change"], c0);
    assert_eq!(m_json["landed"][&landing_sha]["commit"], v0);
    let direct = format!("refs/aigit/machines/{a_id}");
    assert_eq!(a.local_refs(&direct)[&direct], refs[&direct]);

    // keepDays = 0：进了共有主干就不留，下一轮自动删掉远端版本引用。
    a.config("aigit-multi.keepDays", "0");
    let r = a.run_once_ok();
    assert_eq!(r["deleted_refs"], 1);
    assert!(
        !cluster.remote_refs().contains_key(&kept_ref),
        "keepDays=0 must drop shared landed version ref"
    );
    let m2 = cluster.remote_manifest_json(&a.machine_id());
    assert!(m2["landed"].as_object().unwrap().is_empty(), "m2={m2}");
}

#[test]
fn change_with_unshared_landing_is_not_closed_on_other_machine() {
    let cluster = Cluster::new("landing-diverged", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa3 = a.connect("wa3");
    a.write(&wa3, "f3.txt", "alpha landing\n");
    let p3 = a.publish(&wa3);
    let c3 = p3["status"]["change"]["id"].as_str().unwrap().to_string();
    let v3 = p3["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|c| c["id"] == c3));

    let wb = b.connect("wb");
    b.write(&wb, "shared.txt", "beta main\nbase line 2\n");
    b.land(&wb);
    b.run_once_ok();

    // 甲先落地 c3（版本仍是 v3），再在 main 上做冲突手工提交，使甲主干停在分叉态但现状单照推。
    a.land(&wa3);
    let landing_sha = a.main_commit();
    a.manual_commit_on_main("shared.txt", "alpha manual\nbase line 2\n", "alpha manual");
    a.run_once_ok();

    // 核验甲的远端现状单确实把 c3 记在 landed（而不是 changes），且乙不会关掉 c3。
    let am = cluster.remote_manifest_json(&a.machine_id());
    assert!(am["changes"].get(&c3).is_none(), "am={am}");
    assert_eq!(am["landed"][&landing_sha]["change"], c3);
    assert_eq!(am["landed"][&landing_sha]["commit"], v3);

    let st_a = a.status_json();
    assert_eq!(st_a["trunk"]["relation"], "diverged");
    assert_eq!(st_a["trunk"]["unshared_landings"], 1);
    assert!(
        st_a["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "main_conflict"),
        "alarms={}",
        st_a["alarms"]
    );
    assert!(aigit_multi::status::render(&st_a).contains("分叉"));

    let rb = b.run_once_ok();
    assert_eq!(rb["noop"], false);
    assert_eq!(rb["closed"], 0);
    assert!(
        b.open_changes().iter().any(|c| c["id"] == c3),
        "change with unseen landing in landed must not be closed on beta"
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

    b.request(&json!({"op": "close", "change": c1, "reason": "closed"}));
    assert!(!b.open_changes().iter().any(|c| c["id"] == c1));

    a.write(&wa, "file.txt", "v2\n");
    a.publish(&wa);
    a.run_once_ok();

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

    let expected_main = a.main_commit();
    cluster.replace_remote_with_empty();
    assert!(cluster.remote_refs().is_empty());

    a.run_once_ok();
    b.run_once_ok();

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
    assert!(a_ids.contains(&ca) && a_ids.contains(&cb));
    assert!(b_ids.contains(&ca) && b_ids.contains(&cb));

    let refs = cluster.remote_refs();
    assert_eq!(
        refs.get("refs/heads/main").map(String::as_str),
        Some(expected_main.as_str())
    );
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

#[test]
fn draft_pin_changes_alone_wake_an_idle_round() {
    let cluster = Cluster::new("pin-event", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let work = a.connect("edit");
    a.write(&work, "file", "version");
    let published = a.publish(&work);
    let version = published["status"]["version"]["commit"].as_str().unwrap();
    assert_eq!(a.run_once_ok()["pushed_manifest"], true);
    assert_eq!(a.run_once_ok()["noop"], true);

    let remote = format!("refs/aigit/v/pin-{}/{version}", a.machine_id());
    let pin = "refs/aigit/draft-pins/card/1";
    a.inner.git(a.repo(), &["update-ref", pin, version]);
    assert_eq!(a.run_once_ok()["pushed_manifest"], true);
    assert_eq!(cluster.remote_refs()[&remote], version);
    a.inner.git(a.repo(), &["update-ref", "-d", pin]);
    assert_eq!(a.run_once_ok()["deleted_refs"], 1);
    assert!(!cluster.remote_refs().contains_key(&remote));
}

#[test]
fn shared_handoff_version_survives_pause_offline_and_late_release() {
    let cluster = Cluster::new("shared-pin", &["alpha", "beta", "gamma"]);
    let [a, b, c] = cluster.machines.as_slice() else {
        unreachable!()
    };
    for m in [a, b, c] {
        m.install_origin();
    }

    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "first edit\nbase line 2\n");
    let first = a.publish(&wa);
    let change = first["status"]["change"]["id"].as_str().unwrap();
    let wb = b.connect("wb");
    b.write(&wb, "shared.txt", "beta edit\nbase line 2\n");
    b.publish(&wb);
    a.run_once_ok();
    b.run_once_ok();

    a.write(&wa, "shared.txt", "second edit\nbase line 2\n");
    let second = a.publish(&wa);
    let version = second["status"]["version"]["commit"].as_str().unwrap();
    let stale_pin = "refs/aigit/draft-pins/card-a/1";
    let card_a = "refs/aigit/draft-pins/card-a/2";
    let card_b = "refs/aigit/draft-pins/card-b/1";
    for pin in [stale_pin, card_a, card_b] {
        a.inner.git(a.repo(), &["update-ref", pin, version]);
    }
    a.run_once_ok();
    b.run_once_ok();
    c.run_once_ok();
    let source = a.machine_id();
    let remote_pin = format!("refs/aigit/v/pin-{source}/{version}");
    let local_pin = format!("refs/aigit/remote/origin/v/pin-{source}/{version}");
    let sheet_ref = format!("refs/aigit/machines/{source}");
    let stale = cluster.remote_refs()[&sheet_ref].clone();
    let check = || {
        assert_eq!(
            b.local_refs(&local_pin).get(&local_pin).map(String::as_str),
            Some(version)
        );
        assert_eq!(
            b.inner
                .git(b.repo(), &["show", &format!("{version}:shared.txt")]),
            "second edit\nbase line 2"
        );
        assert!(
            b.open_changes()
                .iter()
                .any(|ch| ch["id"] == change && ch["latest"]["commit"] == version)
        );
    };
    check();
    assert!(
        b.events("conflict_found")
            .iter()
            .any(|e| e["data"]["paths"] == json!(["shared.txt"]))
    );

    a.inner.git(a.repo(), &["update-ref", "-d", stale_pin]);
    a.inner.git(a.repo(), &["update-ref", "-d", card_b]);
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(cluster.remote_refs()[&remote_pin], version);
    check();

    a.config("aigit-multi.drafts", "off");
    a.run_once_ok();
    assert_eq!(cluster.remote_manifest_json(&source)["drafts_paused"], true);
    assert!(!cluster.remote_refs().contains_key(&remote_pin));
    b.run_once_ok();
    check();

    // 丢掉整张远端单，并让另一台机器触发本轮清理。
    cluster.delete_remote_ref(&sheet_ref);
    let other_card = "refs/aigit/draft-pins/card-c/1";
    c.inner.git(c.repo(), &["update-ref", other_card, version]);
    c.run_once_ok();
    b.run_once_ok();
    let other_pin = format!(
        "refs/aigit/remote/origin/v/pin-{}/{version}",
        c.machine_id()
    );
    assert_eq!(b.local_refs(&other_pin)[&other_pin], version);
    check();

    // 旧单重新出现也不能顶掉已经接受的暂停单。
    a.inner
        .git(&cluster.remote, &["update-ref", &sheet_ref, &stale]);
    b.run_once_ok();
    check();

    a.config("aigit-multi.drafts", "v1:versions");
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(cluster.remote_refs()[&remote_pin], version);
    check();

    a.inner.git(a.repo(), &["update-ref", "-d", card_a]);
    a.run_once_ok();
    b.run_once_ok();
    assert!(!cluster.remote_refs().contains_key(&remote_pin));
    assert!(b.local_refs(&local_pin).is_empty());
    assert_eq!(b.local_refs(&other_pin)[&other_pin], version);
    assert!(
        b.open_changes()
            .iter()
            .any(|ch| ch["id"] == change && ch["latest"]["commit"] == version)
    );
    c.inner.git(c.repo(), &["update-ref", "-d", other_card]);
    c.run_once_ok();
    b.run_once_ok();
    assert!(b.local_refs(&other_pin).is_empty());
}
