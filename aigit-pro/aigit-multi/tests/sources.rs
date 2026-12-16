//! 主远端、只拉来源和工作机直连共用一份现状单序列。
mod common;
use common::{Cluster, Machine};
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
