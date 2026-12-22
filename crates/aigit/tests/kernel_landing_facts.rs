//! Kernel interfaces added for landing facts:
//! 1. Version records store workdir `head`, exposed on status/show/latest/queue entries,
//!    plus `last_landed: {version, head, main}` (latest unreverted landing of a change).
//! 2. `landed` events include `entry`.
//! 3. Catch-up merge commits carry `Aigit-Catch-Up: <full main sha>` trailer.
//! 4. `latest` `"queue": true` and `aigit dirs --status --json` batch-read directory status.

mod common;

use common::{Lab, MAIN};
use serde_json::{Value, json};

#[test]
fn version_head_last_landed_and_queue_entry_head() {
    let lab = Lab::new("version-head");
    lab.no_follow();
    let w = lab.connect("w1");
    let head0 = lab.git(&w, &["rev-parse", "HEAD"]);

    // Uncommitted edit: version records current HEAD (`head0`).
    lab.write(&w, "f.txt", "v1\n");
    let p1 = lab.ok(&w, &["publish"]);
    let change = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["published"].as_str().unwrap().to_string();
    assert_eq!(
        p1["status"]["version"]["head"].as_str(),
        Some(head0.as_str())
    );
    assert!(p1["status"]["last_landed"].is_null());

    // Local git commit without file edits: next publish updates the latest version's `head`
    // without minting a duplicate version.
    lab.git(&w, &["add", "f.txt"]);
    lab.git(&w, &["commit", "-qm", "local commit"]);
    let head1 = lab.git(&w, &["rev-parse", "HEAD"]);
    assert_ne!(head1, head0);
    let p1_after = lab.ok(&w, &["publish"]);
    assert!(p1_after["published"].is_null());
    assert_eq!(p1_after["status"]["versions"], 1);
    assert_eq!(
        p1_after["status"]["version"]["head"].as_str(),
        Some(head1.as_str())
    );

    // Enqueue v1: entry_json and status.queue (last_entry) both carry `head == head1`.
    let enq_run = lab.request(json!({
        "op": "enqueue",
        "change": change,
        "version": v1,
        "message": "land v1",
    }));
    assert_eq!(enq_run.code, 0, "{} {}", enq_run.out, enq_run.err);
    let enq = enq_run.json;
    let entry_id = enq["entry"].as_i64().unwrap();
    assert_eq!(enq["head"].as_str(), Some(head1.as_str()));
    lab.ok(&lab.repo(), &["queue", "run"]);
    let waited = lab.ok(&w, &["queue", "wait", &entry_id.to_string(), "--settled"]);
    assert_eq!(waited["entry"]["state"], "landed");
    assert_eq!(waited["entry"]["head"].as_str(), Some(head1.as_str()));

    let main1 = lab.git(&lab.repo(), &["rev-parse", MAIN]);
    let st = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(st["status"]["queue"]["entry"], entry_id);
    assert_eq!(st["status"]["queue"]["head"].as_str(), Some(head1.as_str()));
    assert_eq!(
        st["status"]["last_landed"],
        json!({"version": v1, "head": head1, "main": main1})
    );

    // `show` includes `head` on `all_versions` and `last_landed`.
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(
        shown["all_versions"][0]["head"].as_str(),
        Some(head1.as_str())
    );
    assert_eq!(
        shown["last_landed"],
        json!({"version": v1, "head": head1, "main": main1})
    );

    // Reverting the landing clears `last_landed` back to null.
    lab.ok(&lab.repo(), &["revert", &main1]);
    let after_revert = lab.ok(&lab.repo(), &["show", &change]);
    assert!(
        after_revert["last_landed"].is_null(),
        "reverted landing must not appear in last_landed: {after_revert}"
    );
}

#[test]
fn publish_without_head_yields_null_head() {
    let lab = Lab::new("publish-no-head");
    let repo = lab.repo();
    let main = lab.git(&repo, &["rev-parse", MAIN]);
    let tree = lab.git(&repo, &["rev-parse", &format!("{main}^{{tree}}")]);
    let change = "0123456789abcdef";
    let msg = format!("manual\n\nAigit-Change: {change}\n");
    let commit = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let resp_run = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(resp_run.code, 0, "{} {}", resp_run.out, resp_run.err);
    let resp = resp_run.json;
    assert!(resp["version"]["head"].is_null(), "{resp}");
    assert!(resp["last_landed"].is_null(), "{resp}");

    // Non-string `head` is rejected as usage error.
    let bad = lab.request(json!({
        "op": "publish",
        "change": change,
        "commit": commit,
        "head": 42,
    }));
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["ok"], false);
    assert_eq!(bad.json["error"], "usage");
}

#[test]
fn landed_event_includes_entry_id() {
    let lab = Lab::new("landed-entry");
    let w = lab.connect("w1");
    lab.write(&w, "f.txt", "hello\n");
    let landed = lab.ok(&w, &["land", "-m", "land hello"]);
    let entry_id = landed["entry"]["entry"].as_i64().unwrap();

    let evs = lab.ok(&lab.repo(), &["events", "--since", "0", "--kind", "landed"]);
    let landed_ev = evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "landed")
        .expect("landed event");
    assert_eq!(
        landed_ev["data"]["entry"].as_i64(),
        Some(entry_id),
        "landed event must carry entry id: {landed_ev}"
    );
}

#[test]
fn catch_up_merge_commit_carries_trailer_with_full_main_sha() {
    let lab = Lab::new("catch-up-trailer");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // w1 makes a local commit so catching up to w2's landing creates a two-parent merge commit.
    lab.write(&w1, "f.txt", "from w1\n");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-qm", "w1 commit"]);
    lab.ok(&w1, &["publish"]);

    // w2 lands an unrelated file.
    lab.write(&w2, "g.txt", "from w2\n");
    lab.ok(&w2, &["land", "-m", "w2 land"]);
    let main_after = lab.git(&lab.repo(), &["rev-parse", MAIN]);

    // Sync w1 to create the [head, main] catch-up merge commit.
    lab.ok(&w1, &["sync"]);
    let parents = lab.git(&w1, &["log", "-1", "--format=%P"]);
    let ps: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(ps.len(), 2, "expected merge commit, parents={parents}");
    assert_eq!(ps[1], main_after);
    let trailer = lab.git(
        &w1,
        &[
            "log",
            "-1",
            "--format=%(trailers:key=Aigit-Catch-Up,valueonly,separator=%x2c)",
        ],
    );
    assert_eq!(
        trailer.trim(),
        main_after,
        "catch-up merge must carry Aigit-Catch-Up: <full main sha>"
    );
}

#[test]
fn dirs_status_and_latest_queue_return_batch_state_in_one_read() {
    let lab = Lab::new("dirs-status");
    lab.no_follow();
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));

    // w1: landed v1, then edited v2 (still open)
    lab.write(&w1, "f.txt", "w1-v1\n");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-qm", "w1 v1"]);
    let h1 = lab.git(&w1, &["rev-parse", "HEAD"]);
    let p1 = lab.ok(&w1, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["published"].as_str().unwrap().to_string();
    let enq_run = lab.request(json!({
        "op": "enqueue",
        "change": c1,
        "version": v1,
        "message": "w1 v1",
    }));
    assert_eq!(enq_run.code, 0, "{} {}", enq_run.out, enq_run.err);
    let e1 = enq_run.json["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    lab.ok(&w1, &["queue", "wait", &e1.to_string(), "--settled"]);
    let main1 = lab.git(&lab.repo(), &["rev-parse", MAIN]);

    // w2: rejected landing via pre-land hook
    lab.hook("echo 'denied by test' >&2; exit 1");
    lab.write(&w2, "g.txt", "w2-v1\n");
    let p2 = lab.ok(&w2, &["publish"]);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["published"].as_str().unwrap().to_string();
    let enq2_run = lab.request(json!({
        "op": "enqueue",
        "change": c2,
        "version": v2,
        "message": "w2 v1",
    }));
    assert_eq!(enq2_run.code, 0, "{} {}", enq2_run.out, enq2_run.err);
    let e2 = enq2_run.json["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    let _ = lab.run(
        &w2,
        &["queue", "wait", &e2.to_string(), "--settled"],
        &[],
        None,
    );

    // w3: clean (no open change)
    let dirs = lab.ok(&lab.repo(), &["dirs", "--status"]);
    assert_eq!(dirs["main"].as_str(), Some(main1.as_str()));
    let list = dirs["dirs"].as_array().unwrap();
    let find = |p: &std::path::Path| -> &Value {
        let canonical = p.canonicalize().unwrap();
        let s = canonical.to_string_lossy();
        list.iter()
            .find(|d| d["dir"].as_str() == Some(s.as_ref()))
            .unwrap_or_else(|| panic!("missing dir {s} in {dirs}"))
    };

    let d1 = find(&w1);
    assert_eq!(d1["change"], c1);
    assert_eq!(d1["status"]["queue"]["entry"], e1);
    assert_eq!(d1["status"]["queue"]["state"], "landed");
    assert_eq!(d1["status"]["queue"]["head"].as_str(), Some(h1.as_str()));
    assert_eq!(
        d1["status"]["last_landed"],
        json!({"version": v1, "head": h1, "main": main1})
    );

    let d2 = find(&w2);
    assert_eq!(d2["change"], c2);
    assert_eq!(d2["status"]["queue"]["entry"], e2);
    assert_eq!(d2["status"]["queue"]["state"], "rejected");
    assert!(d2["status"]["last_landed"].is_null());

    let d3 = find(&w3);
    assert!(d3["change"].is_null());
    assert!(d3["status"].is_null());

    // Direct `changes` with `"with": ["queue"]` matches.
    let latest_run = lab.request(json!({"op": "changes", "ids": [c1, c2], "with": ["queue"]}));
    assert_eq!(latest_run.code, 0, "{} {}", latest_run.out, latest_run.err);
    let latest = latest_run.json;
    assert_eq!(latest["changes"][0]["queue"]["entry"], e1);
    assert_eq!(
        latest["changes"][0]["last_landing"],
        json!({"version": v1, "head": h1, "main_commit": main1})
    );
    assert_eq!(latest["changes"][1]["queue"]["entry"], e2);
    assert_eq!(latest["changes"][1]["queue"]["state"], "rejected");
}

#[test]
fn landing_message_lists_multiple_own_commits_in_order() {
    let lab = Lab::new("landing-multi-commits");
    let repo = lab.repo();

    // 1. Two commits in one directory landed together: first line unchanged,
    //    body lists both commit subjects oldest-first, trailers last.
    let w1 = lab.connect("w1");
    lab.write(&w1, "a.txt", "one\n");
    lab.git(&w1, &["add", "a.txt"]);
    lab.git(&w1, &["commit", "-qm", "W09: first step"]);
    lab.write(&w1, "b.txt", "two\n");
    lab.git(&w1, &["add", "b.txt"]);
    lab.git(&w1, &["commit", "-qm", "W17: second step"]);
    let landed = lab.ok(&w1, &["land", "-m", "W17: second step"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    lab.settle();
    let msg = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    let paras: Vec<&str> = msg.trim().split("\n\n").collect();
    assert_eq!(
        paras.len(),
        3,
        "expected subject + body + trailers: {msg:?}"
    );
    assert_eq!(paras[0], "W17: second step");
    assert_eq!(paras[1], "- W09: first step\n- W17: second step");
    assert!(paras[2].contains("Aigit-Change:"), "{msg:?}");
    assert!(paras[2].contains("Aigit-Version:"), "{msg:?}");

    // 2. After w1 closed its previous change via catch-up merge, a new single commit
    //    in w1 must NOT pull in w1's earlier already-landed commits.
    lab.write(&w1, "c.txt", "three\n");
    lab.git(&w1, &["add", "c.txt"]);
    lab.git(&w1, &["commit", "-qm", "new change single"]);
    let landed_next = lab.ok(&w1, &["land", "-m", "new change single"]);
    assert_eq!(landed_next["entry"]["state"], "landed", "{landed_next}");
    lab.settle();
    let msg_next = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    let paras_next: Vec<&str> = msg_next.trim().split("\n\n").collect();
    assert_eq!(
        paras_next.len(),
        2,
        "single commit on new change must stay unchanged: {msg_next:?}"
    );
    assert_eq!(paras_next[0], "new change single");
    assert!(!msg_next.contains("W09: first step"), "{msg_next:?}");

    // 3. Mid-change catch-up merge is skipped, keeping only the directory's own commits.
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    lab.write(&w2, "d.txt", "part1\n");
    lab.git(&w2, &["add", "d.txt"]);
    lab.git(&w2, &["commit", "-qm", "part one"]);
    lab.write(&w3, "other.txt", "main moved\n");
    lab.ok(&w3, &["land", "-m", "unrelated landing"]);
    lab.settle();
    lab.ok(&w2, &["sync"]); // creates an Aigit-Catch-Up merge commit
    lab.write(&w2, "e.txt", "part2\n");
    lab.git(&w2, &["add", "e.txt"]);
    lab.git(&w2, &["commit", "-qm", "part two"]);
    let landed2 = lab.ok(&w2, &["land", "-m", "part two"]);
    assert_eq!(landed2["entry"]["state"], "landed", "{landed2}");
    lab.settle();
    let msg2 = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    let paras2: Vec<&str> = msg2.trim().split("\n\n").collect();
    assert_eq!(paras2.len(), 3, "{msg2:?}");
    assert_eq!(paras2[0], "part two");
    assert_eq!(paras2[1], "- part one\n- part two");
    assert!(!msg2.contains("aigit: 并入主干"), "{msg2:?}");

    // 4. Same change landing a second time excludes commits already landed in the first landing.
    lab.no_follow();
    let w4 = lab.connect("w4");
    lab.write(&w4, "p1.txt", "1\n");
    lab.git(&w4, &["add", "p1.txt"]);
    lab.git(&w4, &["commit", "-qm", "already landed"]);
    let p1 = lab.ok(&w4, &["publish"]);
    let c4 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["published"].as_str().unwrap().to_string();
    let e1 = lab.request(
        json!({"op": "enqueue", "change": c4, "version": v1, "message": "already landed"}),
    );
    assert_eq!(e1.code, 0, "{}", e1.out);
    lab.ok(&repo, &["queue", "run"]);

    lab.write(&w4, "p2.txt", "2\n");
    lab.git(&w4, &["add", "p2.txt"]);
    lab.git(&w4, &["commit", "-qm", "follow-up one"]);
    lab.write(&w4, "p3.txt", "3\n");
    lab.git(&w4, &["add", "p3.txt"]);
    lab.git(&w4, &["commit", "-qm", "follow-up two"]);
    let p2 = lab.ok(&w4, &["publish"]);
    let v2 = p2["published"].as_str().unwrap().to_string();
    let e2 = lab
        .request(json!({"op": "enqueue", "change": c4, "version": v2, "message": "follow-up two"}));
    assert_eq!(e2.code, 0, "{}", e2.out);
    lab.ok(&repo, &["queue", "run"]);
    let msg4 = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    let paras4: Vec<&str> = msg4.trim().split("\n\n").collect();
    assert_eq!(paras4.len(), 3, "{msg4:?}");
    assert_eq!(paras4[0], "follow-up two");
    assert_eq!(paras4[1], "- follow-up one\n- follow-up two");
    assert!(!msg4.contains("already landed"), "{msg4:?}");
}

#[test]
fn landing_message_unchanged_for_single_commit() {
    let lab = Lab::new("landing-single-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.write(&w1, "single.txt", "hello\n");
    lab.git(&w1, &["add", "single.txt"]);
    lab.git(&w1, &["commit", "-qm", "single commit title"]);
    let p = lab.ok(&w1, &["publish"]);
    let change = p["status"]["change"]["id"].as_str().unwrap().to_string();
    let version = p["published"].as_str().unwrap().to_string();
    let machine_id = p["machine"].as_str().unwrap().to_string();
    let landed = lab.ok(&w1, &["land", "-m", "single commit title"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let msg = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    let machine_line = msg
        .lines()
        .find(|l| l.starts_with("Aigit-Machine: "))
        .expect("missing Aigit-Machine trailer");
    assert!(machine_line.starts_with(&format!("Aigit-Machine: {machine_id} ")));
    let expected = format!(
        "single commit title\n\nAigit-Change: {change}\nAigit-Version: {version}\n{machine_line}"
    );
    assert_eq!(msg.trim_end(), expected);
}
