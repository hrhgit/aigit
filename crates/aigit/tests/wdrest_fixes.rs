//! Regression tests for round-5 workdir review followups:
//! X21 (multi-step `queue run` `brought`), X22 (`status` never settles
//! `merging`/`following` or renames corrupt `aigit-work.json`), X38 (`abandon`
//! on main checkout with un-ingested commits), X43 (computed `caught_up_from`/
//! `to`), and X33 (`dirs --status` criss-cross base).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn commit_all(lab: &Lab, dir: &Path, msg: &str) {
    lab.git(dir, &["add", "-A"]);
    lab.git(dir, &["commit", "-q", "-m", msg]);
}

/// X21: multi-step automatic follow where Step 1 advances HEAD (own landing)
/// and Step 2 is blocked by local edits must still report the updated directory
/// in `queue run`'s `brought` for both linked worktrees and enlisted main checkouts.
#[test]
fn x21_multistep_follow_reports_brought_when_step1_moves_and_step2_blocks() {
    // (a) Linked worktree
    let lab = Lab::new("x21-linked");
    let repo = lab.repo();
    lab.no_follow();
    let w1 = lab.connect("w1");
    lab.quiet(&repo, &["connect", "."]);

    lab.set_line(&w1, "f.txt", 2, "L1-edit");
    lab.quiet(&w1, &["land", "--no-wait", "-m", "L1"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    lab.quiet(&repo, &["revert", &m1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    lab.set_line(&w1, "f.txt", 2, "L1-plus-more");
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    let qout = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(head(&lab, &w1), m1, "Step 1 must move w1 to M1");
    let brought: Vec<&str> = qout["brought"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let w1_canon = w1.canonicalize().unwrap();
    assert!(
        brought.iter().any(|p| Path::new(p) == w1_canon),
        "queue run brought omitted linked w1: {qout}"
    );

    // (b) Enlisted main checkout
    let lab2 = Lab::new("x21-main");
    let repo2 = lab2.repo();
    lab2.quiet(&repo2, &["connect", "."]);
    lab2.no_follow();

    lab2.set_line(&repo2, "f.txt", 2, "main-L1");
    lab2.quiet(&repo2, &["land", "--no-wait", "-m", "main L1"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    let m1_2 = lab2.main();
    lab2.quiet(&repo2, &["revert", &m1_2, "--no-wait"]);
    lab2.quiet(&repo2, &["queue", "run"]);

    lab2.set_line(&repo2, "f.txt", 2, "main-L1-more");
    lab2.git(&repo2, &["config", "aigit.follow", "true"]);
    let qout2 = lab2.quiet(&repo2, &["queue", "run"]);
    assert_eq!(head(&lab2, &repo2), m1_2, "Step 1 must move main to M1");
    let brought2: Vec<&str> = qout2["brought"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let repo2_canon = repo2.canonicalize().unwrap();
    assert!(
        brought2.iter().any(|p| Path::new(p) == repo2_canon),
        "queue run brought omitted main checkout: {qout2}"
    );
}

/// X22 (12b + 12c): `aigit status` must not settle pending `merging`/`following`
/// on the main checkout, and must report corrupt `aigit-work.json` without
/// renaming it to `.bad` (leaving renaming for the next writing command).
#[test]
fn x22_status_does_not_settle_merging_following_or_rename_corrupt_state() {
    // 12b: main checkout with pending `merging` (empty `unresolved`, no apply journal).
    let lab = Lab::new("x22-12b-merging");
    let repo = lab.repo();
    lab.quiet(&repo, &["connect", "."]);
    lab.no_follow();
    let peer = lab.connect("peer");
    lab.set_line(&peer, "f.txt", 2, "peer-M1");
    lab.quiet(&peer, &["land", "--no-wait", "-m", "M1"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m0 = head(&lab, &repo);
    let m1 = lab.main();

    lab.set_line(&repo, "f.txt", 2, "main-edit");
    lab.ok(&repo, &["merge"]);
    lab.set_line(&repo, "f.txt", 2, "resolved-edit");
    let wf = gitdir(&lab, &repo).join("aigit-work.json");
    let mut raw: Value = serde_json::from_slice(&fs::read(&wf).unwrap()).unwrap();
    raw["unresolved"] = json!([]);
    fs::write(&wf, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    let before_bytes = fs::read(&wf).unwrap();
    lab.git(&repo, &["config", "aigit.follow", "true"]);

    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(
        head(&lab, &repo),
        m0,
        "status must not settle merging on main"
    );
    assert_eq!(st["merging"], m1.as_str(), "{st}");
    assert_eq!(
        fs::read(&wf).unwrap(),
        before_bytes,
        "status must not rewrite work.json"
    );

    // 12c: corrupt `aigit-work.json` in linked worktree AND main checkout with follow=true.
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 3, "w1-edit");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let cid = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let gd1 = gitdir(&lab, &w1);
    let wf1 = gd1.join("aigit-work.json");
    let bad1 = gd1.join("aigit-work.json.bad");
    fs::write(&wf1, "{broken json").unwrap();

    let r = lab.run(
        &w1,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(
        r.err.contains("aigit-work.json"),
        "must report corrupt file: {}",
        r.err
    );
    assert_eq!(r.json["status"]["change"]["id"], cid.as_str(), "{}", r.out);
    assert!(
        wf1.is_file(),
        "status must keep corrupt aigit-work.json in place"
    );
    assert!(
        !bad1.exists(),
        "status must not rename corrupt file to .bad"
    );

    // Next writing command (`sync`) renames it to `.bad` and recovers.
    let s = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(s.code, 0, "{} {}", s.out, s.err);
    assert!(
        bad1.is_file(),
        "writing command must move corrupt file to .bad"
    );

    // 12c on main checkout behind trunk with `aigit.follow = true`: status must
    // not rename main checkout's corrupt `aigit-work.json` during `mirror::align`.
    let lab2 = Lab::new("x22-12c-main");
    let repo2 = lab2.repo();
    lab2.quiet(&repo2, &["connect", "."]);
    lab2.no_follow();
    let peer2 = lab2.connect("peer");
    lab2.set_line(&peer2, "f.txt", 4, "peer2");
    lab2.quiet(&peer2, &["land", "--no-wait", "-m", "M1"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    let wf2 = gitdir(&lab2, &repo2).join("aigit-work.json");
    let bad2 = gitdir(&lab2, &repo2).join("aigit-work.json.bad");
    fs::write(&wf2, "{broken json").unwrap();
    lab2.git(&repo2, &["config", "aigit.follow", "true"]);

    let r2 = lab2.run(
        &repo2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert!(r2.err.contains("aigit-work.json"), "{}", r2.err);
    assert!(
        wf2.is_file(),
        "status must not rename main checkout's corrupt work.json"
    );
    assert!(
        !bad2.exists(),
        "status must not create .bad on main checkout"
    );

    // 12b (following variant): main checkout with pending `following` record
    // must not be settled by `aigit status` even with `aigit.follow = true`.
    let lab3 = Lab::new("x22-12b-following");
    let repo3 = lab3.repo();
    lab3.quiet(&repo3, &["connect", "."]);
    lab3.no_follow();
    let m0_3 = head(&lab3, &repo3);
    let m0_tree = lab3.git(&repo3, &["rev-parse", "HEAD^{tree}"]);
    let peer3 = lab3.connect("peer");
    lab3.set_line(&peer3, "f.txt", 3, "peer3-M1");
    lab3.quiet(&peer3, &["land", "--no-wait", "-m", "M1"]);
    lab3.quiet(&repo3, &["queue", "run"]);
    let m1_3 = lab3.main();
    let m1_tree = lab3.git(&repo3, &["rev-parse", &format!("{m1_3}^{{tree}}")]);
    lab3.set_line(&repo3, "f.txt", 3, "peer3-M1");
    let wf3 = gitdir(&lab3, &repo3).join("aigit-work.json");
    let mut raw3: Value = serde_json::from_slice(&fs::read(&wf3).unwrap()).unwrap();
    raw3["following"] = json!({
        "main": m1_3, "base": m0_3, "head": m0_3,
        "branch": "refs/heads/main", "from": m0_tree, "to": m1_tree
    });
    fs::write(&wf3, serde_json::to_vec_pretty(&raw3).unwrap()).unwrap();
    let before3 = fs::read(&wf3).unwrap();
    lab3.git(&repo3, &["config", "aigit.follow", "true"]);

    let st3 = lab3.quiet(&repo3, &["status", "--no-plugins"]);
    assert_eq!(
        head(&lab3, &repo3),
        m0_3,
        "status must not settle following on main"
    );
    assert_eq!(st3["following"], m1_3.as_str(), "{st3}");
    assert_eq!(
        fs::read(&wf3).unwrap(),
        before3,
        "status must not rewrite work.json"
    );
}

/// X38: `aigit abandon` on the main checkout must never ingest an un-ingested
/// ordinary git commit into `refs/aigit/main`; it refuses explicitly (`apart`)
/// without touching trunk, branch, or files, even when background runners are enabled.
/// Main checkout behind trunk (no un-ingested commits) still abandons normally.
#[test]
fn x38_abandon_on_main_refuses_uningested_commit_without_ingesting() {
    let lab = Lab::new("x38-abandon-main");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    let m0 = lab.main();
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:f.txt"])
            .lines()
            .nth(1),
        Some("2")
    );

    // (a) Fast-forward un-ingested commit on `main`.
    lab.set_line(&repo, "f.txt", 2, "accident-commit");
    commit_all(&lab, &repo, "accidental commit on main");
    let c1 = head(&lab, &repo);
    assert_ne!(c1, m0);

    // Run `abandon` WITHOUT AIGIT_NO_RUNNER so any accidental runner kickoff is caught too.
    let res = lab.run(&repo, &["abandon"], &[], None);
    lab.wait_idle();
    assert_eq!(
        res.code, 1,
        "abandon must refuse un-ingested commit: {} {}",
        res.out, res.err
    );
    assert_eq!(res.json["error"], "apart", "{}", res.out);
    assert_eq!(lab.main(), m0, "refs/aigit/main must NOT ingest the commit");
    assert_eq!(
        head(&lab, &repo),
        c1,
        "refs/heads/main must stay at the un-ingested commit"
    );
    assert_eq!(lab.line(&repo, "f.txt", 2), "accident-commit");

    // (b) Diverged commit on `main` (trunk advances via raw `op: "advance"` without
    // touching `refs/heads/main`) is also refused without merging into trunk.
    lab.set_line(&peer, "f.txt", 5, "peer-5");
    commit_all(&lab, &peer, "trunk M1");
    let m1 = head(&lab, &peer);
    let adv = lab.request(json!({"op": "advance", "commit": m1}));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);
    assert_eq!(lab.main(), m1);
    let res2 = lab.run(&repo, &["abandon"], &[], None);
    lab.wait_idle();
    assert_eq!(res2.code, 1, "{} {}", res2.out, res2.err);
    assert_eq!(res2.json["error"], "apart", "{}", res2.out);
    assert_eq!(
        lab.main(),
        m1,
        "refs/aigit/main must not merge diverged commit"
    );
    assert_eq!(head(&lab, &repo), c1);

    // (c) After resetting `main` back to an ancestor of trunk (`m0`) with dirty
    // edits, `aigit abandon` succeeds and moves `main` to `m1` without error.
    lab.git(&repo, &["reset", "-q", "--hard", &m0]);
    lab.set_line(&repo, "f.txt", 3, "dirty-discard");
    let ok = lab.run(&repo, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(
        ok.code, 0,
        "abandon behind trunk should succeed: {} {}",
        ok.out, ok.err
    );
    assert_eq!(head(&lab, &repo), m1);
    assert_eq!(lab.line(&repo, "f.txt", 3), "3");
    assert_eq!(lab.line(&repo, "f.txt", 5), "peer-5");
}

/// X43: `aigit-work.json` does not persist redundant `caught_up_from` / `caught_up_to`,
/// while CLI JSON output computes them from `caught_up_steps`.
#[test]
fn x43_work_json_omits_redundant_caught_up_endpoints() {
    let lab = Lab::new("x43-computed-caught-up");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();

    let raw: Value =
        serde_json::from_slice(&fs::read(gitdir(&lab, &w2).join("aigit-work.json")).unwrap())
            .unwrap();
    assert!(
        raw.get("caught_up_from").is_none(),
        "must not persist caught_up_from: {raw}"
    );
    assert!(
        raw.get("caught_up_to").is_none(),
        "must not persist caught_up_to: {raw}"
    );
    assert_eq!(raw["caught_up_steps"].as_array().unwrap().len(), 1, "{raw}");

    let st = lab.quiet(&w2, &["status", "--no-plugins"]);
    assert_eq!(st["caught_up_from"], m0.as_str(), "{st}");
    assert_eq!(st["caught_up_to"], m1.as_str(), "{st}");
}

/// X33 / X43: `aigit dirs --status` computes the same trunk `base` as
/// `aigit status` on a criss-cross `Aigit-Catch-Up` merge commit.
#[test]
fn x33_dirs_status_matches_status_base_on_crisscross_catch_up() {
    let lab = Lab::new("x33-dirs-crisscross");
    let repo = lab.repo();
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));

    // w1 makes local commit C; peer lands M1.
    lab.write(&w1, "w1.txt", "c\n");
    commit_all(&lab, &w1, "w1 commit C");
    let c = head(&lab, &w1);
    lab.write(&peer, "peer.txt", "p\n");
    lab.quiet(&peer, &["land", "--no-wait", "-m", "M1"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();

    // w1 catches up onto M1 -> creates Aigit-Catch-Up merge commit [C, M1].
    lab.quiet(&w1, &["sync"]);
    let w1_head = head(&lab, &w1);
    assert_eq!(
        lab.quiet(&w1, &["status", "--no-plugins"])["base"],
        m1.as_str()
    );

    // Advance trunk by merging C into M1 (criss-cross: [M1, C] on trunk vs [C, M1] on w1).
    let merge_tree = lab.git(&repo, &["rev-parse", &format!("{w1_head}^{{tree}}")]);
    let m2 = lab.git(
        &repo,
        &[
            "commit-tree",
            &merge_tree,
            "-p",
            &m1,
            "-p",
            &c,
            "-m",
            "M2 criss-cross",
        ],
    );
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m2]);

    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    let dirs = lab.quiet(&repo, &["dirs", "--status"]);
    let w1_canon = w1.canonicalize().unwrap();
    let dir_entry = dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| Path::new(p) == w1_canon))
        .expect("w1 listed in dirs --status");
    assert_eq!(st["base"], m1.as_str(), "status base: {st}");
    assert_eq!(
        dir_entry["base"], st["base"],
        "dirs --status base must match status on criss-cross merge: {dir_entry}"
    );
}
