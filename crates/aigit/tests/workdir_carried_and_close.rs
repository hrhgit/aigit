//! Regression tests for carried-version bounding (X10), main-checkout
//! post-commit per-file effective base (X01), finish queue-pass ordering (X23),
//! stale merging cleanup on `try_open_at` (X24), state-based change closing
//! (X25, X39), and recovered `closed` reporting in `sync` (X39).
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

fn change_view(lab: &Lab, change: &str) -> Value {
    let r =
        lab.request(json!({"op": "changes", "ids": [change], "with": ["dir"], "on_disk": true}));
    assert_eq!(r.code, 0, "{}", r.out);
    r.json["changes"][0].clone()
}

/// Publish a collaborator `v2` (no `head`, no `dir`) that keeps `v1`'s tree
/// and updates `g.txt` to `g_content`.
fn publish_collab_v2(
    lab: &Lab,
    change: &str,
    v1: &str,
    v1_tree: &str,
    base: &str,
    g_content: &str,
) -> String {
    let repo = lab.repo();
    let idx = lab.root.join("collab.idx");
    let _ = fs::remove_file(&idx);
    let idx_s = idx.to_string_lossy().into_owned();
    let run_idx = |args: &[&str]| {
        let out = lab
            .command("git", &repo)
            .env("GIT_INDEX_FILE", &idx_s)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_idx(&["read-tree", v1_tree]);
    let mut hash_cmd = lab.command("git", &repo);
    let child = hash_cmd
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .as_ref()
            .unwrap()
            .write_all(g_content.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let blob = String::from_utf8_lossy(&out.stdout).trim().to_string();
    run_idx(&[
        "update-index",
        "--cacheinfo",
        &format!("100644,{blob},g.txt"),
    ]);
    let v2_tree = run_idx(&["write-tree"]);
    let msg = format!(
        "collab v2\n\nAigit-Change: {change}\nAigit-Previous: {v1}\nAigit-Machine: other-machine other-box\n"
    );
    let v2 = lab.git(&repo, &["commit-tree", &v2_tree, "-p", base, "-m", &msg]);
    let r = lab.request(json!({
        "op": "publish", "change": change, "commit": v2, "expect": {"latest": v1},
    }));
    assert_eq!(r.code, 0, "{}", r.out);
    v2
}

#[test]
fn unchanged_publish_reports_carried_and_latest_versions_separately() {
    let lab = Lab::new("publish-carried-stale");
    let work = lab.connect("work");
    lab.set_line(&work, "f.txt", 2, "own");
    let first = lab.quiet(&work, &["publish"]);
    let change = first["status"]["change"]["id"].as_str().unwrap();
    let peer = publish_collab_v2(
        &lab,
        change,
        first["published"].as_str().unwrap(),
        first["status"]["version"]["tree"].as_str().unwrap(),
        &lab.main(),
        "peer\n",
    );
    for args in [vec!["publish"], vec!["publish", "--agent-on-change"]] {
        let result = lab.run(&work, &args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(result.code, 0, "{}", result.out);
        assert!(result.json["published"].is_null());
        assert_eq!(result.json["carried_version"], first["published"]);
        assert_eq!(result.json["status"]["version"]["commit"], peer);
    }
    lab.quiet(&work, &["sync"]);
    assert_eq!(lab.read(&work, "g.txt"), "peer\n");
    let current = lab.quiet(&work, &["publish"]);
    assert!(current["published"].is_null());
    assert_eq!(
        current["carried_version"],
        current["status"]["version"]["commit"]
    );
}

/// X01: committing only unrelated `g.txt` on the main checkout while an own
/// uncommitted landing `L1` on `f.txt` is unfollowed must keep `L1` intact on
/// `refs/heads/main` and `refs/aigit/main`; committing a file touched by `L1`
/// still uses the effective base so W10 keeps working.
#[test]
fn x01_post_commit_partial_commit_preserves_uncommitted_own_landing() {
    let lab = Lab::new("x01-post-commit-partial");
    let repo = lab.repo();
    lab.write(&repo, "h.txt", "h1\nh2\nh3\nh4\nh5\n");
    lab.git(&repo, &["add", "h.txt"]);
    lab.git(&repo, &["commit", "-qm", "add h"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    lab.quiet(&repo, &["connect", "."]);
    let peer = lab.connect("peer");

    lab.quiet(&repo, &["hold", "work", "--for", "60"]);
    lab.set_line(&repo, "f.txt", 2, "LANDED-L1-FEATURE");
    lab.set_line(&repo, "h.txt", 2, "LANDED-H-LINE2");
    lab.quiet(&repo, &["land", "--no-wait", "-m", "L1"]);
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();

    // Peer edits h.txt line 5 on top of L1 so we also verify W10 on touched h.txt.
    lab.quiet(&peer, &["sync"]);
    lab.set_line(&peer, "h.txt", 5, "PEER-H-LINE5");
    lab.quiet(&peer, &["land", "--no-wait", "-m", "P1"]);
    lab.quiet(&repo, &["queue", "run"]);

    // Main checkout commits unrelated `g.txt` AND refines `h.txt` line 2, leaving
    // `f.txt` untouched in the commit (still uncommitted on disk).
    lab.write(&repo, "g.txt", "g-only-commit\n");
    lab.set_line(&repo, "h.txt", 2, "REFINED-H-LINE2");
    lab.git(&repo, &["add", "g.txt", "h.txt"]);
    lab.git(&repo, &["commit", "-qm", "commit g and refine h"]);

    let branch_f = lab.git(&repo, &["show", "main:f.txt"]);
    assert_eq!(branch_f.lines().nth(1), Some("LANDED-L1-FEATURE"));
    let branch_h = lab.git(&repo, &["show", "main:h.txt"]);
    assert_eq!(branch_h.lines().nth(1), Some("REFINED-H-LINE2"));
    assert_eq!(branch_h.lines().nth(4), Some("PEER-H-LINE5"));

    // Intake brings `refs/heads/main` onto `refs/aigit/main`; L1 must survive.
    lab.quiet(&repo, &["status", "--no-plugins"]);
    let trunk_f = lab.git(&repo, &["show", "refs/aigit/main:f.txt"]);
    assert_eq!(trunk_f.lines().nth(1), Some("LANDED-L1-FEATURE"));
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:g.txt"]),
        "g-only-commit"
    );
    assert_ne!(lab.main(), l1);
}

/// X10 (intact `aigit-work.json`): when a collaborator publishes and lands `v2`
/// while `w1` only holds `v1`, `spread` bounds `op:"merge"` with `version=v1`,
/// brings `v2` cleanly into `w1` without reverse dirty edits, closes the change,
/// and never resurrects `v2` after a revert.
#[test]
fn x10_spread_with_collaborator_v2_bounds_merge_and_closes_change() {
    let lab = Lab::new("x10-intact-collab");
    let repo = lab.repo();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "v1-own");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let v1_tree = pub1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();

    let v2 = publish_collab_v2(&lab, &c1, &v1, &v1_tree, &m0, "v2-collab\n");
    assert_eq!(
        lab.request(json!({"op": "enqueue", "change": c1, "version": v2}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l2 = lab.main();

    assert_eq!(head(&lab, &w1), l2);
    assert_eq!(lab.read(&w1, "g.txt"), "v2-collab\n");
    assert_eq!(lab.git(&w1, &["status", "--porcelain"]), "");
    let c1_live = change_view(&lab, &c1);
    assert_eq!(c1_live["state"], "closed", "{c1_live}");
    assert_eq!(c1_live["close_reason"], "landed", "{c1_live}");

    // Reverting L2 brings w1 back to clean R2; sync must not resurrect v2.
    lab.quiet(&peer, &["revert", &l2, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.read(&w1, "g.txt"), "g\n");
    assert_eq!(synced["merged"], false, "{synced}");
    assert_eq!(change_view(&lab, &c1)["state"], "closed");
}

/// X10 (lost `aigit-work.json`): `carried_version` recognizes collaborator `v2`
/// once its landing `L2` lies in `HEAD`'s history (even after `R2` reverts it),
/// so `adopt` neither resurrects reverted `v2` nor triggers a false conflict.
#[test]
fn x10_lost_work_json_recognizes_landed_collaborator_v2_without_resurrecting() {
    let lab = Lab::new("x10-lost-json-reverted");
    let repo = lab.repo();
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    let gd1 = gitdir(&lab, &w1);
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "v1-own");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();
    let v1_tree = pub1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();

    let v2 = publish_collab_v2(&lab, &c1, &v1, &v1_tree, &m0, "v2-reverted\n");
    assert_eq!(
        lab.request(json!({"op": "enqueue", "change": c1, "version": v2}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l2 = lab.main();
    lab.quiet(&peer, &["revert", &l2, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let r2 = lab.main();

    // Move w1 cleanly onto R2 and delete `aigit-work.json`.
    lab.git(&w1, &["reset", "--hard", "-q", &r2]);
    fs::remove_file(gd1.join("aigit-work.json")).unwrap();
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.read(&w1, "g.txt"), "g\n");
    assert_eq!(synced["closed"], "empty", "{synced}");
    assert_eq!(change_view(&lab, &c1)["state"], "closed");

    // Second subcase: w1 adopted v2, peer updated g.txt on top of L2, w1 loses
    // aigit-work.json while held -> spread advances and closes cleanly without conflict.
    let lab2 = Lab::new("x10-lost-json-peer-edit");
    let repo2 = lab2.repo();
    let (w2, peer2) = (lab2.connect("w1"), lab2.connect("peer"));
    let gd2 = gitdir(&lab2, &w2);
    let m0_2 = lab2.main();

    lab2.set_line(&w2, "f.txt", 2, "v1-own");
    let p1 = lab2.quiet(&w2, &["publish"]);
    let c2 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1_2 = p1["published"].as_str().unwrap().to_string();
    let t1_2 = p1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();
    let v2_2 = publish_collab_v2(&lab2, &c2, &v1_2, &t1_2, &m0_2, "v2-collab\n");

    lab2.quiet(&w2, &["sync"]);
    assert_eq!(lab2.read(&w2, "g.txt"), "v2-collab\n");
    lab2.quiet(&w2, &["hold", "t", "--for", "60"]);
    assert_eq!(
        lab2.request(json!({"op": "enqueue", "change": c2, "version": v2_2}))
            .code,
        0
    );
    lab2.quiet(&repo2, &["queue", "run"]);
    lab2.quiet(&peer2, &["sync"]);
    lab2.write(&peer2, "g.txt", "v2-updated-by-peer\n");
    lab2.quiet(&peer2, &["land", "-m", "P1", "--no-wait"]);
    lab2.quiet(&repo2, &["queue", "run"]);

    fs::remove_file(gd2.join("aigit-work.json")).unwrap();
    lab2.quiet(&w2, &["hold", "t", "--release"]);
    lab2.write(&peer2, "g.txt", "v2-updated-by-peer-2\n");
    lab2.quiet(&peer2, &["land", "-m", "P2", "--no-wait"]);
    lab2.quiet(&repo2, &["queue", "run"]);
    assert_eq!(change_view(&lab2, &c2)["state"], "closed");
    let s2 = lab2.quiet(&w2, &["sync"]);
    assert_eq!(s2["pending"], json!([]), "{s2}");
    assert_eq!(lab2.read(&w2, "g.txt"), "v2-updated-by-peer-2\n");
}

/// X23: in production mode (runner enabled), `CenterSession::finish` runs the
/// queue pass before `close_gone` and re-reads main before kicking `queue run`,
/// so queued reverts and gone-worktree landings never leave orphan open changes
/// or stale `main` / idle worktrees.
#[test]
fn x23_finish_runs_queue_pass_before_close_gone_and_kicks_runner_on_fresh_main() {
    let lab = Lab::new("x23-finish-order");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "landed-L1");
    let landed = lab.quiet(&w1, &["land", "-m", "L1", "--no-wait"]);
    let c1 = landed["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    assert_eq!(change_view(&lab, &c1)["close_reason"], "landed");

    // Hold a revert entry in the queue with a pending pre-land hook, then remove the hook.
    lab.hook("echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'");
    lab.quiet(&repo, &["revert", &l1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.main(), l1);
    fs::remove_dir_all(lab.data().join("hooks")).unwrap();

    // Production-mode `aigit ls` (no AIGIT_NO_RUNNER): finish probes queue (auto-landing
    // the revert), runs `close_gone` to close `c1`, and kicks background `queue run`
    // using the fresh main commit.
    lab.ok(&repo, &["ls"]);
    lab.wait_until(
        "background runner aligns main and w1 after finish queue pass",
        || {
            let now = lab.main();
            now != l1
                && lab.branch_main() == now
                && head(&lab, &w1) == now
                && change_view(&lab, &c1)["state"] == "closed"
        },
    );
    assert_eq!(change_view(&lab, &c1)["close_reason"], "reverted");
    assert_eq!(lab.quiet(&repo, &["ls"])["changes"], json!([]));
    lab.wait_idle();
}

/// X24: `try_open_at` clears stale `merging`/`unresolved` just like regular
/// `WorkDir::open`, so `mirror::intake` advancing main onto a clean post-reset
/// commit closes the main checkout's change instead of short-circuiting.
#[test]
fn x24_intake_clears_stale_merging_before_closing_main_checkout_change() {
    let lab = Lab::new("x24-stale-merging");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);

    lab.set_line(&repo, "f.txt", 2, "main-conflict");
    let pub1 = lab.quiet(&repo, &["publish"]);
    let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();

    lab.set_line(&peer, "f.txt", 2, "peer-conflict");
    lab.quiet(&peer, &["land", "-m", "P1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let p1 = lab.main();

    lab.git(&repo, &["add", "f.txt"]);
    lab.git(&repo, &["commit", "-qm", "main local c1"]);
    lab.quiet(&repo, &["merge"]);

    // Reset past the merge and make a clean commit; intake fast-forwards main.
    lab.git(&repo, &["reset", "--hard", "-q", &p1]);
    lab.write(&repo, "g.txt", "clean-after-reset\n");
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(&repo, &["commit", "-qm", "c2 clean"]);

    lab.quiet(&repo, &["ls"]);
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["behind"], false, "{st}");
    assert!(st["merging"].is_null(), "{st}");
    assert_eq!(st["unresolved"], json!([]), "{st}");
    assert_eq!(change_view(&lab, &c1)["state"], "closed");
}

/// X25: if `aigit-work.lock` is busy when `intake` fast-forwards main onto the
/// main checkout's commit, the next `queue run` or writing command still closes
/// the clean main checkout's open change once the lock is free.
#[test]
fn x25_busy_lock_during_intake_closes_clean_main_checkout_on_next_pass() {
    for close_via_write_cmd in [false, true] {
        let lab = Lab::new(if close_via_write_cmd {
            "x25-busy-write-cmd"
        } else {
            "x25-busy-queue-run"
        });
        let repo = lab.repo();
        let peer = lab.connect("peer");

        lab.set_line(&repo, "f.txt", 2, "direct-commit");
        let pub1 = lab.quiet(&repo, &["publish"]);
        let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
        lab.git(&repo, &["add", "f.txt"]);
        lab.git(&repo, &["commit", "-qm", "direct"]);

        let lock_path = gitdir(&lab, &repo).join("aigit-work.lock");
        let held = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .unwrap();
        held.lock().unwrap();
        lab.quiet(&repo, &["ls"]);
        drop(held);
        // Intake advanced main while lock was busy; c1 is still open right now.
        assert_eq!(change_view(&lab, &c1)["state"], "open");

        if close_via_write_cmd {
            lab.set_line(&peer, "g.txt", 1, "peer-write");
            lab.quiet(&peer, &["publish"]);
        } else {
            lab.quiet(&repo, &["queue", "run"]);
        }
        assert_eq!(change_view(&lab, &c1)["state"], "closed");
    }
}

/// X39: (1) `sync` reports `"closed"` when `WorkDir::open` recovery closed the
/// change via `WriteStep::tail`; (2) `queue run` closes a clean worktree's open
/// change at main even after manual `git reset --hard refs/aigit/main`.
#[test]
fn x39_sync_reports_recovered_closed_and_queue_run_closes_after_manual_reset() {
    // Part 1: crash at `merge_head` (after HEAD moved to R1, before `aigit-apply.json`
    // is removed) so the next `sync` closes C1 in `WorkDir::open` recovery and must
    // report `"closed": "empty"` rather than `null`.
    let lab = Lab::new("x39-sync-recovered-closed");
    let repo = lab.repo();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));

    lab.quiet(&w1, &["hold", "t", "--for", "60"]);
    lab.set_line(&w1, "f.txt", 2, "v1");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let c1 = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        lab.request(json!({"op": "enqueue", "change": c1, "version": pub1["published"]}))
            .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["revert", &l1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();
    lab.quiet(&w1, &["hold", "t", "--release"]);

    // Place w1 at L1 so `sync` takes a single L1 -> R1 step and crashes at
    // `merge_head` right after HEAD reaches R1 (settlement point reached).
    lab.git(&w1, &["reset", "--hard", "-q", &l1]);
    let crashed = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_head")],
        None,
    );
    assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);
    assert_eq!(head(&lab, &w1), r1);
    assert!(gitdir(&lab, &w1).join("aigit-apply.json").exists());

    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["closed"], "empty", "{synced}");
    assert_eq!(change_view(&lab, &c1)["close_reason"], "empty");

    // Part 2: manual `git reset --hard refs/aigit/main` after landing while held;
    // the current target was already checked while held, yet `queue run` closes the change as `landed`.
    let lab2 = Lab::new("x39-manual-reset-hard");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w1");
    lab2.quiet(&w2, &["hold", "t", "--for", "60"]);
    lab2.write(&w2, "g.txt", "reset-hard-land\n");
    let p2 = lab2.quiet(&w2, &["publish"]);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        lab2.request(json!({"op": "enqueue", "change": c2, "version": p2["published"]}))
            .code,
        0
    );
    lab2.quiet(&repo2, &["queue", "run"]);
    let l2 = lab2.main();
    lab2.quiet(&w2, &["hold", "t", "--release"]);
    lab2.git(&w2, &["reset", "--hard", "-q", &l2]);

    lab2.quiet(&repo2, &["queue", "run"]);
    let c2_after = change_view(&lab2, &c2);
    assert_eq!(c2_after["state"], "closed", "{c2_after}");
    assert_eq!(c2_after["close_reason"], "landed", "{c2_after}");
}
