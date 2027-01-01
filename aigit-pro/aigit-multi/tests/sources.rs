//! 主远端、只拉来源和工作机直连共用一份现状单序列。
use crate::common::{Cluster, Machine};
use serde_json::json;

fn direct(receiver: &Machine, sender: &Machine) {
    receiver.inner.git(
        receiver.repo(),
        &[
            "remote",
            "add",
            &sender.name,
            sender.repo().to_str().unwrap(),
        ],
    );
    receiver.inner.git(
        receiver.repo(),
        &["config", "--add", "aigit-multi.also", &sender.name],
    );
}

fn offline(m: &Machine) {
    let out = m.run_once();
    assert_ne!(out.code, 0, "{}", out.out);
    assert_eq!(m.status_json()["last_round"]["error_code"], "offline");
}

#[test]
fn offline_direct_publish_close_and_rejoin_use_one_sequence() {
    let c = Cluster::new("lan", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    for m in [a, b, g] {
        m.install_origin();
    }
    direct(b, a);
    direct(b, g);
    let wa = a.connect("wa");
    let wg = g.connect("wg");
    let before = b.main_commit();
    a.write(&wa, "shared.txt", "version 1\n");
    let id = a.publish_id(&wa);
    a.run_once_ok();
    b.run_once_ok();
    let old_sheet = c.remote_manifest_json(&a.machine_id());
    let original = c.remote_refs();
    let missing = c.root.join("temporarily-offline");
    for m in [a, b, g] {
        m.set_remote_url(missing.to_str().unwrap());
    }
    a.write(&wa, "shared.txt", "version 2\n");
    let newest = a.publish(&wa)["status"]["version"]["commit"].clone();
    g.write(&wg, "g.txt", "gamma\n");
    let g_id = g.publish_id(&wg);
    offline(a);
    offline(g);
    offline(b);
    assert_eq!(c.remote_refs(), original);
    let open = b.open_changes();
    assert!(
        open.iter()
            .any(|v| v["id"] == id && v["latest"]["commit"] == newest)
    );
    assert!(open.iter().any(|v| v["id"] == g_id));
    let sources = &b.status_json()["sources"];
    assert_eq!(sources["alpha"]["selected"], json!([a.machine_id()]));
    assert_eq!(sources["gamma"]["selected"], json!([g.machine_id()]));
    b.set_remote_url(c.remote.to_str().unwrap());
    b.run_once_ok();
    assert!(
        b.open_changes()
            .iter()
            .any(|v| v["latest"]["commit"] == newest)
    );
    // 主远端尚未收到落地，直连只能拿到对象。新基线先暂存，不能推进主干。
    a.land(&wa);
    a.write(&wa, "later.txt", "on new base\n");
    let later = a.publish_id(&wa);
    offline(a);
    b.run_once_ok();
    assert_eq!(b.main_commit(), before);
    assert!(
        b.status_json()["waiting"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["change"] == later)
    );
    assert!(b.open_changes().iter().any(|v| v["id"] == id));
    a.set_remote_url(c.remote.to_str().unwrap());
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    assert!(b.open_changes().iter().any(|v| v["id"] == later));
    assert!(!b.open_changes().iter().any(|v| v["id"] == id));
    assert!(c.remote_manifest_json(&a.machine_id())["seq"].as_i64() > old_sheet["seq"].as_i64());
    assert_eq!(b.status_json()["waiting"], json!([]));
}

#[test]
fn missing_source_is_visible_and_main_only_never_exchanges_sheets() {
    let c = Cluster::new("lan-main", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    direct(b, a);
    b.config("aigit-multi.also", "missing");
    b.install_origin();
    assert!(b.status_json()["sources"]["missing"]["error_code"].is_string());
    b.config("aigit-multi.also", "alpha");
    let out = b.multi(&["install", "origin", "--main-only", "--json"]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    b.stop_sync();
    let wa = a.connect("wa");
    a.write(&wa, "unfinished", "pending\n");
    a.publish(&wa);
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().is_empty());
    assert!(b.local_refs("refs/aigit/machines/").is_empty());
    assert_eq!(b.status_json()["sources"], json!({}));
}

#[test]
fn duplicate_sources_fetch_only_missing_objects_and_isolate_bad_sheets() {
    let c = Cluster::new("overlap", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    for m in [a, b, g] {
        m.install_origin();
    }
    b.run_once_ok();
    direct(b, a);
    direct(b, g);
    let id = a.machine_id();
    let other = g.machine_id();
    let mut sheet = c.remote_manifest_json(&id);
    sheet["seq"] = json!(sheet["seq"].as_i64().unwrap() + 1);
    let oid = c.set_remote_manifest_json(a, &id, &sheet);
    let bad = c.set_remote_manifest_bytes(g, &other, b"broken");
    let wrong = "wrong-machine";
    let wrong_ref = format!("refs/aigit/machines/{wrong}");
    a.inner.git(&c.remote, &["update-ref", &wrong_ref, &oid]);
    for sender in [a, g] {
        sender
            .inner
            .git(sender.repo(), &["fetch", "origin", &oid, &bad]);
        for (machine, commit) in [(id.as_str(), &oid), (other.as_str(), &bad), (wrong, &oid)] {
            sender.inner.git(
                sender.repo(),
                &[
                    "update-ref",
                    &format!("refs/aigit/machines/{machine}"),
                    commit,
                ],
            );
        }
    }
    // 本机已拿到其中一份，尚未写跟踪引用。
    b.inner.git(b.repo(), &["fetch", "origin", &oid]);
    let trace = c.root.join("trace");
    std::fs::create_dir(&trace).unwrap();
    let out = b.multi_env(
        &["run", "--once", "--json"],
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let commands = crate::common::collect_git_trace(&trace);
    assert_eq!(
        commands.iter().filter(|cmd| *cmd == "fetch").count(),
        1,
        "{commands:?}"
    );
    let accepted = b.local_refs("refs/aigit/remote/origin/machines/");
    let seen = b.local_refs("refs/aigit/remote/origin/seen/machines/");
    assert_eq!(
        accepted[&format!("refs/aigit/remote/origin/machines/{id}")],
        oid
    );
    assert_ne!(
        accepted[&format!("refs/aigit/remote/origin/machines/{other}")],
        bad
    );
    assert_eq!(
        seen[&format!("refs/aigit/remote/origin/seen/machines/{other}")],
        bad
    );
    assert!(!accepted.contains_key(&format!("refs/aigit/remote/origin/machines/{wrong}")));
    assert_eq!(
        seen[&format!("refs/aigit/remote/origin/seen/machines/{wrong}")],
        oid
    );
    c.delete_remote_ref(&format!("refs/aigit/machines/{id}"));
    for sender in [a, g] {
        sender.inner.git(
            sender.repo(),
            &["update-ref", "-d", &format!("refs/aigit/machines/{id}")],
        );
    }
    b.run_once_ok();
    assert!(
        b.local_refs(&format!("refs/aigit/remote/origin/seen/machines/{id}"))
            .is_empty()
    );
    assert_eq!(b.local_refs("refs/aigit/remote/origin/machines/"), accepted);
}

#[test]
fn unavailable_fetch_source_leaves_shared_missing_object_to_another_source() {
    let c = Cluster::new("failover", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (&c.machines[0], &c.machines[1], &c.machines[2]);
    a.install_origin();
    b.install_origin();
    direct(b, a);
    direct(b, g);
    let id = a.machine_id();
    let mref = format!("refs/aigit/machines/{id}");
    let mut sheet = c.remote_manifest_json(&id);
    sheet["seq"] = json!(sheet["seq"].as_i64().unwrap() + 1);
    let oid = crate::common::write_manifest_commit(a, &serde_json::to_vec(&sheet).unwrap());
    a.inner.git(a.repo(), &["update-ref", &mref, &oid]);
    g.inner
        .git(g.repo(), &["fetch", a.repo().to_str().unwrap(), &oid]);
    g.inner.git(g.repo(), &["update-ref", &mref, &oid]);
    let out = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "fetch:1=offline")],
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let sources = &b.status_json()["sources"];
    assert_eq!(sources["alpha"]["error_code"], "offline");
    assert_eq!(sources["gamma"]["selected"], json!([id]));
    let accepted = format!("refs/aigit/remote/origin/machines/{id}");
    assert_eq!(b.local_refs(&accepted)[&accepted], oid);
    assert_ne!(c.remote_refs()[&mref], oid);
}
