//! Kernel request extensions: `changes` filters (`attached`, `dir_id`, `heads`,
//! `dir.attached`), `merge` with `theirs`, `connect` (`dir_connected` + disk
//! durability), and per-request advisory `warnings`.
mod common;

use common::{Lab, helper_version, landed};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn read_events_durable(lab: &Lab) -> i64 {
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row(
        "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn dir_id_of(lab: &Lab, worktree: &std::path::Path) -> String {
    let gitdir = lab.git(worktree, &["rev-parse", "--absolute-git-dir"]);
    fs::read_to_string(std::path::Path::new(&gitdir).join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string()
}

fn change_ids(resp: &Value) -> Vec<String> {
    resp["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ok"] == true)
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn changes_attached_and_dir_id_filters_and_reverted_detached() {
    let lab = Lab::new("req-attached-dir");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.quiet(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let d1 = dir_id_of(&lab, &w1);

    lab.set_line(&w2, "f.txt", 8, "from w2");
    lab.quiet(&w2, &["publish"]);
    let c2 = lab.change(&w2);
    let d2 = dir_id_of(&lab, &w2);

    // Publish c3 directly without a `dir` (unattached).
    let c3 = "3333444455556666777788889999aaaa";
    let main = lab.main();
    let v3 = helper_version(&lab, c3, &main, &main, "extra.txt", "c3\n");
    assert_eq!(
        lab.request(json!({"op": "publish", "change": c3, "commit": v3}))
            .code,
        0
    );

    // `attached: true` returns only locally attached changes (c1, c2), with `dir.attached: true`.
    let att = lab.request(json!({"op": "changes", "attached": true, "with": ["dir"]}));
    assert_eq!(att.code, 0, "{}", att.out);
    let att_ids: HashSet<String> = change_ids(&att.json).into_iter().collect();
    assert_eq!(att_ids, HashSet::from([c1.clone(), c2.clone()]));
    for item in att.json["changes"].as_array().unwrap() {
        assert_eq!(item["dir"]["attached"], true, "{item}");
    }

    // `attached: true` + `dir_id` narrows to the exact directory; `open: true` combines as AND.
    let only_d1 = lab.request(json!({
        "op": "changes", "open": true, "attached": true, "dir_id": d1, "with": ["dir"],
    }));
    assert_eq!(change_ids(&only_d1.json), vec![c1.clone()]);
    assert_eq!(only_d1.json["changes"][0]["dir"]["attached"], true);

    // `ids` combined with `attached: true` or `dir_id` keeps only matching changes.
    let ids_att = lab.request(json!({"op": "changes", "ids": [&c1, &c2, c3], "attached": true}));
    assert_eq!(change_ids(&ids_att.json), vec![c1.clone(), c2.clone()]);
    let ids_d2 = lab.request(json!({"op": "changes", "ids": [&c1, &c2], "dir_id": d2}));
    assert_eq!(change_ids(&ids_d2.json), vec![c2.clone()]);

    // Land c2 (closes and detaches), then revert it so c2 reopens while staying detached (`attached: false`).
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    // Observe the kernel reopening before a work-directory command cleans up.
    let reverted = lab.request(json!({"op":"enqueue", "revert":lab.main()}));
    assert_eq!(reverted.json["state"], "landed", "{}", reverted.out);

    let c2_reopened = lab.request(json!({"op": "changes", "ids": [&c2], "with": ["dir"]}));
    assert_eq!(c2_reopened.code, 0, "{}", c2_reopened.out);
    assert_eq!(
        c2_reopened.json["changes"][0]["state"], "open",
        "{}",
        c2_reopened.out
    );
    assert_eq!(
        c2_reopened.json["changes"][0]["dir"]["attached"], false,
        "reverted-and-reopened change must keep dir.attached == false: {}",
        c2_reopened.out
    );

    // Reverted-and-reopened c2 is present under `open: true`, excluded under `attached: true`.
    let open_all: HashSet<String> =
        change_ids(&lab.request(json!({"op": "changes", "open": true})).json)
            .into_iter()
            .collect();
    assert!(open_all.contains(&c2), "{open_all:?}");

    let open_att = lab.request(json!({"op": "changes", "open": true, "attached": true}));
    assert_eq!(change_ids(&open_att.json), vec![c1.clone()]);

    let d2_att = lab.request(json!({"op": "changes", "attached": true, "dir_id": d2}));
    assert!(change_ids(&d2_att.json).is_empty(), "{}", d2_att.out);

    // `dir_id` without `attached` still finds c2 by origin dir_id.
    let d2_any = lab.request(json!({"op": "changes", "dir_id": d2, "with": ["dir"]}));
    assert_eq!(change_ids(&d2_any.json), vec![c2.clone()]);
    assert_eq!(d2_any.json["changes"][0]["dir"]["attached"], false);

    // Unknown keys and invalid filter values are rejected with `usage`.
    for bad in [
        json!({"op": "changes", "open": true, "bogus": 1}),
        json!({"op": "changes", "attached": false}),
        json!({"op": "changes", "open": true, "attached": false}),
        json!({"op": "changes", "dir_id": ""}),
        json!({"op": "changes", "dir_id": 42}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

#[test]
fn changes_heads_filter_mixes_unlanded_landed_and_reverted() {
    let lab = Lab::new("req-heads-filter");
    let repo = lab.repo();
    let w_open = lab.connect("open");
    let w_land = lab.connect("land");
    let w_rev = lab.connect("rev");

    // 1. Unlanded commit head.
    lab.set_line(&w_open, "f.txt", 2, "open edit");
    lab.git(&w_open, &["commit", "-qam", "open commit"]);
    let h_open = lab.git(&w_open, &["rev-parse", "HEAD"]);
    lab.quiet(&w_open, &["publish"]);
    let c_open = lab.change(&w_open);

    // 2. Live landed commit head.
    lab.set_line(&w_land, "f.txt", 5, "landed edit");
    lab.git(&w_land, &["commit", "-qam", "landed commit"]);
    let h_land = lab.git(&w_land, &["rev-parse", "HEAD"]);
    assert!(landed(&lab.ok(&w_land, &["land"])));
    lab.settle();
    let c_land = lab
        .request(json!({"op": "changes", "heads": [&h_land]}))
        .json["changes"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. Landed then reverted commit head.
    lab.set_line(&w_rev, "f.txt", 8, "reverted edit");
    lab.git(&w_rev, &["commit", "-qam", "reverted commit"]);
    let h_rev = lab.git(&w_rev, &["rev-parse", "HEAD"]);
    assert!(landed(&lab.ok(&w_rev, &["land"])));
    lab.settle();
    let c_rev = lab
        .request(json!({"op": "changes", "heads": [&h_rev]}))
        .json["changes"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    lab.ok(&repo, &["revert", &c_rev]);
    lab.settle();

    // 4. Query all four heads (including one unknown SHA) in a single request.
    let h_unknown = "0000000000000000000000000000000000000000";
    let mixed = lab.request(json!({
        "op": "changes",
        "heads": [&h_open, &h_land, &h_rev, h_unknown],
        "with": ["versions", "landings"],
    }));
    assert_eq!(mixed.code, 0, "{}", mixed.out);
    let matched_ids: HashSet<String> = change_ids(&mixed.json).into_iter().collect();
    assert_eq!(
        matched_ids,
        HashSet::from([c_open.clone(), c_land.clone(), c_rev.clone()])
    );

    // Compute live-landed heads solely from the single response (`versions` + `landings`).
    let mut live_heads = HashSet::new();
    for item in mixed.json["changes"].as_array().unwrap() {
        assert!(!item["versions"].as_array().unwrap().is_empty(), "{item}");
        for l in item["landings"].as_array().unwrap() {
            if l["reverted"].is_null()
                && let Some(h) = l["head"].as_str()
            {
                live_heads.insert(h.to_string());
            }
        }
    }
    assert_eq!(live_heads, HashSet::from([h_land.clone()]));

    // Only the unlanded change remains open after work-directory cleanup.
    let open_heads: HashSet<String> = change_ids(
        &lab.request(json!({"op": "changes", "open": true, "heads": [&h_open, &h_land, &h_rev]}))
            .json,
    )
    .into_iter()
    .collect();
    assert_eq!(open_heads, HashSet::from([c_open.clone()]));

    // Combining `heads` with `ids` intersects both.
    let ids_heads = lab.request(json!({
        "op": "changes", "ids": [&c_open, &c_land], "heads": [&h_land],
    }));
    assert_eq!(change_ids(&ids_heads.json), vec![c_land]);

    // Empty `heads` returns an empty list; bad shapes return `usage`.
    let empty = lab.request(json!({"op": "changes", "heads": []}));
    assert_eq!(empty.code, 0, "{}", empty.out);
    assert!(change_ids(&empty.json).is_empty());

    for bad in [
        json!({"op": "changes", "heads": "abc"}),
        json!({"op": "changes", "heads": [123]}),
        json!({"op": "changes", "heads": [""]}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

#[test]
fn merge_request_supports_arbitrary_theirs_commit_and_tree() {
    let lab = Lab::new("req-merge-theirs");
    let repo = lab.repo();
    let base = lab.main();
    let base_tree = lab.git(&repo, &["rev-parse", &format!("{base}^{{tree}}")]);

    let make_commit = |line: usize, text: &str, msg: &str| -> (String, String) {
        let mut lines: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
        lines[line - 1] = text.to_string();
        let content = lines.join("\n") + "\n";
        let commit = helper_version(
            &lab,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &base,
            &base,
            "f.txt",
            &content,
        );
        let tree = lab.git(&repo, &["rev-parse", &format!("{commit}^{{tree}}")]);
        let _ = msg;
        (commit, tree)
    };
    let (_ca, ta) = make_commit(2, "ours-2", "a");
    let (cb, tb) = make_commit(8, "theirs-8", "b");
    let (cc, _tc) = make_commit(2, "conflict-2", "c");

    // 1. Clean merge passing commit SHA for `theirs` and `base`.
    let m1 = lab.request(json!({"op": "merge", "base": base, "tree": ta, "theirs": cb}));
    assert_eq!(m1.code, 0, "{}", m1.out);
    assert_eq!(m1.json["conflicts"], json!([]), "{}", m1.out);
    assert_eq!(m1.json["theirs_tree"], tb, "{}", m1.out);
    assert_eq!(m1.json["base_tree"], base_tree, "{}", m1.out);
    let merged_tree = m1.json["tree"].as_str().unwrap().to_string();
    let content = lab.git(&repo, &["show", &format!("{merged_tree}:f.txt")]);
    assert!(
        content.contains("ours-2") && content.contains("theirs-8"),
        "{content}"
    );

    // 2. Clean merge passing tree SHAs for `base` and `theirs` produces identical tree.
    let m2 = lab.request(json!({"op": "merge", "base": base_tree, "tree": ta, "theirs": tb}));
    assert_eq!(m2.code, 0, "{}", m2.out);
    assert_eq!(m2.json["tree"], merged_tree);
    assert_eq!(m2.json["conflicts"], json!([]));

    // 3. Conflicting `theirs` reports conflicting path.
    let m3 = lab.request(json!({"op": "merge", "base": base, "tree": ta, "theirs": cc}));
    assert_eq!(m3.code, 0, "{}", m3.out);
    assert_eq!(m3.json["conflicts"], json!(["f.txt"]), "{}", m3.out);

    // 4. Omitting `theirs` still merges against current main.
    let m_default = lab.request(json!({"op": "merge", "base": base, "tree": ta}));
    assert_eq!(m_default.code, 0, "{}", m_default.out);
    assert_eq!(m_default.json["main"], base);
    assert_eq!(m_default.json["tree"], ta);

    // 5. Unknown parameter or invalid `theirs` rejected with `usage`.
    for bad in [
        json!({"op": "merge", "base": base, "tree": ta, "theirs": ""}),
        json!({"op": "merge", "base": base, "tree": ta, "theirs": 123}),
        json!({"op": "merge", "base": base, "tree": ta, "extra": true}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

#[test]
fn connect_request_records_dir_connected_and_flushes_seq_to_disk() {
    let lab = Lab::new("req-connect-op");
    let machine = lab.request(json!({"op": "main"})).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. First `connect` with dir_id and branch: returns durable seq.
    let r1 = lab.request(json!({
        "op": "connect",
        "dir": "/tmp/example-wt",
        "dir_id": "dir-id-1",
        "branch": "aigit/wt1",
    }));
    assert_eq!(r1.code, 0, "{}", r1.out);
    let seq1 = r1.json["seq"].as_i64().expect("connect returns seq");
    assert!(seq1 > 0, "{}", r1.out);
    assert!(
        read_events_durable(&lab) >= seq1,
        "connect seq must be durable on disk before returning"
    );

    // 2. Repeating the exact same connect records a second event (stateless, no dedup).
    let r2 = lab.request(json!({
        "op": "connect",
        "dir": "/tmp/example-wt",
        "dir_id": "dir-id-1",
        "branch": "aigit/wt1",
    }));
    assert_eq!(r2.code, 0, "{}", r2.out);
    let seq2 = r2.json["seq"].as_i64().unwrap();
    assert!(seq2 > seq1, "{seq1} vs {seq2}");
    assert!(read_events_durable(&lab) >= seq2);

    // 3. Detached HEAD without `dir_id` keeps data shape identical to existing `dir_connected`.
    let r3 = lab.request(json!({
        "op": "connect",
        "dir": "/tmp/detached-wt",
        "branch": null,
    }));
    assert_eq!(r3.code, 0, "{}", r3.out);
    let seq3 = r3.json["seq"].as_i64().unwrap();
    assert!(read_events_durable(&lab) >= seq3);

    let evs = lab
        .request(json!({"op": "events", "kinds": ["dir_connected"]}))
        .json["events"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(evs.len(), 3, "{evs:?}");
    assert_eq!(evs[0]["seq"], seq1);
    assert!(evs[0]["change"].is_null());
    assert_eq!(evs[0]["data"]["dir"], "/tmp/example-wt");
    assert_eq!(evs[0]["data"]["dir_id"], "dir-id-1");
    assert_eq!(evs[0]["data"]["branch"], "aigit/wt1");
    assert_eq!(evs[0]["data"]["machine"], machine);

    assert_eq!(evs[1]["seq"], seq2);
    assert_eq!(evs[2]["seq"], seq3);
    assert_eq!(evs[2]["data"]["dir"], "/tmp/detached-wt");
    assert!(evs[2]["data"]["branch"].is_null());
    assert!(evs[2]["data"].get("dir_id").is_none());
    assert_eq!(evs[2]["data"]["machine"], machine);

    // 4. Validation errors.
    for bad in [
        json!({"op": "connect"}),
        json!({"op": "connect", "dir": ""}),
        json!({"op": "connect", "dir": "/tmp/x", "dir_id": ""}),
        json!({"op": "connect", "dir": "/tmp/x", "branch": 7}),
        json!({"op": "connect", "dir": "/tmp/x", "expect": {"main": "abc"}}),
        json!({"op": "connect", "dir": "/tmp/x", "extra": 1}),
    ] {
        let r = lab.request(bad);
        assert_eq!(r.code, 1, "{}", r.out);
        assert_eq!(r.json["error"], "usage", "{}", r.out);
    }
}

#[test]
fn warnings_present_on_refresh_error_and_omitted_when_clean() {
    let lab = Lab::new("req-warnings");
    let main = lab.main();

    // 1. Clean requests omit the `warnings` key completely.
    let clean_main = lab.request(json!({"op": "main"}));
    assert_eq!(clean_main.code, 0, "{}", clean_main.out);
    assert!(
        clean_main.json.get("warnings").is_none(),
        "clean answer must omit warnings: {}",
        clean_main.out
    );

    let c1 = "11110000111100001111000011110000";
    let v1 = helper_version(&lab, c1, &main, &main, "a.txt", "a\n");
    let clean_pub = lab.request(json!({"op": "publish", "change": c1, "commit": v1}));
    assert_eq!(clean_pub.code, 0, "{}", clean_pub.out);
    assert!(
        clean_pub.json.get("warnings").is_none(),
        "clean publish must omit warnings: {}",
        clean_pub.out
    );

    // 2. Refresh error attaches `warnings` in JSON AND CLI prints it to stderr.
    let c2 = "22220000222200002222000022220000";
    let v2 = helper_version(&lab, c2, &main, &main, "b.txt", "b\n");
    let req2 = json!({"protocol": 2, "op": "publish", "change": c2, "commit": v2});
    let warned = lab.run(
        &lab.repo(),
        &["request"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_TEST_ERRORPOINT", "conflict_refresh"),
        ],
        Some(&req2.to_string()),
    );
    assert_eq!(warned.code, 0, "{} {}", warned.out, warned.err);
    let warnings = warned.json["warnings"]
        .as_array()
        .expect("refresh failure must attach warnings array");
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .unwrap_or("")
            .contains("没能重算冲突：测试用冲突重算错误")),
        "{}",
        warned.out
    );
    assert!(
        warned.err.contains("没能重算冲突：测试用冲突重算错误"),
        "{}",
        warned.err
    );

    // 3. On `--stream`, warnings belong only to the line that produced them and never leak.
    let c3 = "33330000333300003333000033330000";
    let v3 = helper_version(&lab, c3, &main, &main, "c.txt", "c\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_aigit"))
        .current_dir(lab.repo())
        .args(["request", "--stream"])
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_TEST_ERRORPOINT", "conflict_refresh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let line1 = json!({"protocol": 2, "op": "publish", "change": c3, "commit": v3});
    writeln!(stdin, "{line1}").unwrap();
    stdin.flush().unwrap();
    let mut out1 = String::new();
    stdout.read_line(&mut out1).unwrap();
    let ans1: Value = serde_json::from_str(&out1).unwrap();
    assert!(
        ans1["warnings"].is_array(),
        "line 1 must carry warnings: {ans1}"
    );

    let line2 = json!({"protocol": 2, "op": "main"});
    writeln!(stdin, "{line2}").unwrap();
    stdin.flush().unwrap();
    let mut out2 = String::new();
    stdout.read_line(&mut out2).unwrap();
    let ans2: Value = serde_json::from_str(&out2).unwrap();
    // The errorpoint is still active. The pending comparison really fails
    // again. Exactly one new warning must be returned, not the first batch.
    assert_eq!(
        ans2["warnings"],
        json!(["没能重算冲突：测试用冲突重算错误"]),
        "{ans2}"
    );

    // A separate healthy request finishes the outstanding comparison.
    // Read again through the same stream to rule out leaked warnings.
    let recovered = lab.request(json!({"op": "main"}));
    assert_eq!(recovered.code, 0, "{}", recovered.out);
    assert!(
        recovered.json.get("warnings").is_none(),
        "{}",
        recovered.out
    );
    writeln!(stdin, "{line2}").unwrap();
    stdin.flush().unwrap();
    let mut out3 = String::new();
    stdout.read_line(&mut out3).unwrap();
    let ans3: Value = serde_json::from_str(&out3).unwrap();
    assert_eq!(ans3["ok"], true, "{ans3}");
    assert!(
        ans3.get("warnings").is_none(),
        "cleared warning leaked: {ans3}"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}
