//! Multi-step follow blocking notes, detached/virtual change closing, and per-path merges.
use crate::common::{self, Lab, write_exec};
use serde_json::json;
use std::fs;

#[test]
fn v16_step1_blocked_records_note_and_caches_error_against_trunk_main() {
    let lab = Lab::new("v16-step1-blocked");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.quiet(&repo, &["hold", "turn"]);
    lab.set_line(&repo, "f.txt", 2, "main-L1");
    let pub1 = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":pub1["status"]["change"]["id"],"version":pub1["published"]})).code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["revert", &l1]);
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();

    let counter = lab.root.join("fc-count");
    let script = lab.root.join("fail-fc.sh");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\necho x >> '{}'\necho 'fc boom' >&2\nexit 1\n",
            counter.display()
        ),
    );
    let line = format!("'{}'", script.display());
    lab.git(&repo, &["config", "aigit.followCommand", &line]);
    lab.quiet(&repo, &["hold", "turn", "--release"]);

    let st1 = lab.quiet(&repo, &["status"]);
    assert_eq!(st1["mirror"]["state"], "blocked", "{st1}");
    assert_eq!(st1["mirror"]["alarm"], true, "{st1}");
    assert!(
        st1["catch_up_error"]
            .as_str()
            .is_some_and(|s| s.contains("fc boom")),
        "{st1}"
    );
    // Repeated status calls at same trunk R1 must reuse cached error and not rerun followCommand.
    let st2 = lab.quiet(&repo, &["status"]);
    assert_eq!(st2["mirror"]["state"], "blocked", "{st2}");
    let calls = fs::read_to_string(&counter).unwrap().lines().count();
    assert_eq!(calls, 1, "followCommand must be cached against trunk {r1}");
}

#[test]
fn v18_v19_v20_missing_work_json_virtual_detached_and_queue_close() {
    let lab = Lab::new("v18-v19-v20");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");

    // V18: main checkout deletes aigit-work.json after landing -> status still follows and closes change.
    lab.quiet(&repo, &["hold", "turn"]);
    lab.set_line(&repo, "f.txt", 2, "main-L1");
    let pub1 = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":pub1["status"]["change"]["id"],"version":pub1["published"]})).code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let _ = fs::remove_file(repo.join(".git").join("aigit-work.json"));
    lab.quiet(&repo, &["hold", "turn", "--release"]);
    let st = lab.quiet(&repo, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(lab.line(&repo, "f.txt", 2), "main-L1");
    assert_eq!(
        lab.request(json!({"op":"changes","open":true})).json["changes"],
        json!([])
    );

    // V20: virtual detached change (no git_dir, attached=false) reverted -> closed as reverted.
    let base = lab.main();
    let machine = lab.request(json!({"op": "main"})).json["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let p_tree = {
        lab.set_line(&peer, "f.txt", 4, "virtual-line");
        let p = lab.quiet(&peer, &["publish"]);
        let t = p["status"]["version"]["tree"].as_str().unwrap().to_owned();
        lab.quiet(&peer, &["abandon"]);
        t
    };
    let v_cid = "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5";
    let msg = format!("virtual\n\nAigit-Change: {v_cid}\nAigit-Machine: {machine} testbox\n");
    let ver = lab.git(&repo, &["commit-tree", &p_tree, "-p", &base, "-m", &msg]);
    let pub_v = lab.request(json!({
        "op": "publish",
        "change": v_cid,
        "commit": ver,
        "title": "virtual",
        "dir": {"machine": machine, "path": "/nonexistent/virtual", "id": "virt0001"},
    }));
    assert_eq!(pub_v.code, 0, "{}", pub_v.out);
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":v_cid,"version":ver}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l_virt = lab.main();
    assert_eq!(
        lab.request(json!({"op":"close","change":v_cid,"reason":"landed"}))
            .code,
        0
    );
    lab.quiet(&peer, &["revert", &l_virt]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(
        lab.request(json!({"op":"changes","open":true})).json["changes"],
        json!([]),
        "virtual detached change must be closed after revert"
    );

    // V19: op:queue auto-land runs close_gone before spread.
    lab.set_line(&w, "f.txt", 6, "v19-land");
    let l_v19 = lab.quiet(&w, &["land"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_owned();
    let seen_open = lab.root.join("v19-open");
    let fc = lab.root.join("v19-fc.sh");
    write_exec(
        &fc,
        &format!(
            "#!/bin/sh\necho '{{\"protocol\":2,\"op\":\"changes\",\"open\":true}}' | '{}' request > '{}'\nexit 1\n",
            common::aigit_bin(),
            seen_open.display()
        ),
    );
    let fc_line = format!("'{}'", fc.display());
    lab.git(&repo, &["config", "aigit.followCommand", &fc_line]);
    lab.quiet(&peer, &["revert", "--no-wait", &l_v19]);
    lab.quiet(&repo, &["queue", "run"]);
    let snap: serde_json::Value = serde_json::from_slice(&fs::read(&seen_open).unwrap()).unwrap();
    assert_eq!(
        snap["changes"],
        json!([]),
        "close_gone must run before spread: {snap}"
    );
}

#[test]
fn v21_v22_v29_commit_base_per_path_merge_and_new_then_sync() {
    // V21 + V22: two own landings L1 (f.txt) and L2 (g.txt) with uncommitted edit on f.txt ->
    // Step 2 merges against L1 (commit_base) with no false conflict on g.txt.
    let lab = Lab::new("v21-v22-v29");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 2, "L1-f");
    let p1 = lab.quiet(&w, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    lab.write(&w, "g.txt", "L2-g\n");
    let p2 = lab.quiet(&w, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p2["status"]["change"]["id"],"version":p2["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l2 = lab.main();
    lab.set_line(&w, "f.txt", 8, "local-wip");
    lab.quiet(&w, &["hold", "turn", "--release"]);
    let sync = lab.quiet(&w, &["sync"]);
    assert_eq!(
        sync["pending"],
        json!([]),
        "no false conflict on own g.txt: {sync}"
    );
    assert_eq!(sync["base"], l2, "{sync}");

    // V29: `aigit new` while holding missed reverted L3, then `sync` -> no phantom change created.
    lab.quiet(&w, &["abandon"]);
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 3, "reverted-L3");
    let p3 = lab.quiet(&w, &["publish"]);
    let c3 = p3["status"]["change"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        lab.request(json!({"op":"enqueue","change":c3,"version":p3["published"]}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l3 = lab.main();
    lab.quiet(&w, &["new"]);
    lab.quiet(&peer, &["revert", &l3]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&w, &["hold", "turn", "--release"]);
    let s3 = lab.quiet(&w, &["sync"]);
    assert!(
        s3["published"].is_null(),
        "sync after new must follow first: {s3}"
    );
    assert!(s3["closed"].is_null(), "{s3}");
    let all = lab.request(json!({"op":"changes","all":true})).json;
    let open = lab.request(json!({"op":"changes","open":true})).json;
    assert_eq!(open["changes"], json!([]), "{open}");
    // No phantom extra change opened after c3!
    let c3_and_later: Vec<_> = all["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] != c3 && c["close_reason"] == "empty")
        .collect();
    assert!(
        c3_and_later.is_empty(),
        "must not create phantom empty change: {all}"
    );
}
