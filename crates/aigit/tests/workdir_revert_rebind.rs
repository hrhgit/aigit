//! Reopened changes after `aigit revert` must not be rebound by `worked_here()`
//! into work directories that already finished and forgot them (review #1).
mod common;

use common::{LINES, Lab, landed};
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn reopened_multi_version_change_is_not_rebound_or_corrupted_on_sync() {
    let lab = Lab::new("revert-rebind-v2");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Publish v1 (line 2), then v2 (line 4), then land and let w1 close/forget c1.
    lab.set_line(&w1, "f.txt", 2, "two-v1");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    lab.set_line(&w1, "f.txt", 4, "four-v2");
    lab.ok(&w1, &["publish"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert!(lab.ok(&w1, &["status"])["status"].is_null());

    // Revert the landing so c1 reopens on the center, and let w1 catch up to the revert.
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    assert_eq!(lab.read(&w1, "f.txt"), LINES);

    // Status and sync in w1 must NOT rebind w1 to c1 or corrupt f.txt with a partial diff.
    let st = lab.ok(&w1, &["status"]);
    assert!(
        st["status"].is_null(),
        "status must not rebind forgotten reopened change: {st}"
    );
    let synced = lab.ok(&w1, &["sync"]);
    assert!(
        synced["status"].is_null(),
        "sync must not rebind forgotten reopened change: {synced}"
    );
    assert!(synced["published"].is_null(), "{synced}");
    assert!(synced["closed"].is_null(), "{synced}");
    assert_eq!(
        lab.read(&w1, "f.txt"),
        LINES,
        "sync must not silently corrupt clean files with v2-v1"
    );

    // c1 remains open on the center; new edits in w1 start a fresh change instead of hijacking c1.
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    lab.write(&w1, "fresh.txt", "brand new\n");
    let pub_new = lab.ok(&w1, &["publish"]);
    let c2 = pub_new["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        c2, c1,
        "new work in w1 must open a new change, not hijack reopened c1"
    );
}

#[test]
fn reopened_single_version_change_is_not_closed_as_empty_by_sync() {
    let lab = Lab::new("revert-rebind-v1");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two-v1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&repo, &["queue", "run"]);
    let shown = lab.ok(&repo, &["ls", "--all"]);
    let c1 = shown["changes"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(shown["changes"][0]["state"], "closed", "{shown}");

    // Revert reopens c1 and brings w1 back to original LINES.
    let rev = lab.request(json!({"op": "revert", "change": c1}));
    assert_eq!(rev.code, 0, "{}", rev.out);
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.read(&w1, "f.txt"), LINES);

    // Syncing w1 must not rebind c1 and auto-close it as "empty".
    let synced = lab.ok(&w1, &["sync"]);
    assert!(
        synced["closed"].is_null(),
        "sync must not close reopened change as empty: {synced}"
    );
    assert!(synced["status"].is_null(), "{synced}");
    let open = lab.ok(&repo, &["ls"])["changes"].as_array().unwrap().len();
    assert_eq!(open, 1, "reopened change c1 must stay open in ls");
}

#[test]
fn reopened_change_is_not_rebound_even_if_work_state_file_is_lost_nor_closed_when_gone() {
    let lab = Lab::new("revert-rebind-lost-state");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two-v1");
    let landed_r = lab.ok(&w1, &["land"]);
    let c1 = landed_r["entry"]["change"].as_str().unwrap().to_string();
    lab.settle();

    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();

    // Even if aigit-work.json is subsequently lost, w1 must not rebind reopened c1.
    let gitdir = lab.git(&w1, &["rev-parse", "--absolute-git-dir"]);
    let _ = fs::remove_file(Path::new(&gitdir).join("aigit-work.json"));
    let st = lab.ok(&w1, &["status"]);
    assert!(
        st["status"].is_null(),
        "missing state file must not rebind already-closed-and-reopened change: {st}"
    );

    // w1 is not at work on reopened c1 (`origins.attached`, the one record
    // `worked_here` and `close_gone` both read): removing w1 leaves it open
    // for whoever takes it up (review M5).
    lab.git(
        &repo,
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
}
