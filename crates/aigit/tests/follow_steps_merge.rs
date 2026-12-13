//! `FollowSteps` across shared-trunk merges whose second parent carries this
//! worktree's own landing(s).
mod common;

use common::Lab;
use serde_json::json;
use std::path::Path;

/// Publish and land the current edits of `dir`, returning `(change_id, landing_commit)`.
fn enqueue_and_land(lab: &Lab, dir: &Path) -> (String, String) {
    let pub_res = lab.quiet(dir, &["publish"]);
    let change = pub_res["status"]["change"]["id"]
        .as_str()
        .expect("change id")
        .to_string();
    let version = pub_res["published"]
        .as_str()
        .expect("published version")
        .to_string();
    let enq = lab.request(json!({
        "op": "enqueue",
        "change": change,
        "version": version,
    }));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    (change, lab.main())
}

/// Build a plain commit on `parent` with a single added/updated file, without
/// touching any worktree HEAD.
fn commit_file_on(lab: &Lab, parent: &str, path: &str, content: &str, msg: &str) -> String {
    let repo = lab.repo();
    let scratch = lab.root.join("scratch-tree");
    let _ = std::fs::remove_dir_all(&scratch);
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            scratch.to_str().unwrap(),
            parent,
        ],
    );
    lab.write(&scratch, path, content);
    lab.git(&scratch, &["add", path]);
    let tree = lab.git(&scratch, &["write-tree"]);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", scratch.to_str().unwrap()],
    );
    lab.git(&repo, &["commit-tree", &tree, "-p", parent, "-m", msg])
}

/// Build a clean merge commit with `p1` as first parent and `p2` as second
/// parent, then advance shared trunk to it.
fn advance_shared_merge(lab: &Lab, p1: &str, p2: &str, msg: &str) -> String {
    let repo = lab.repo();
    let merged_tree = lab.git(&repo, &["merge-tree", "--write-tree", p1, p2]);
    let tree = merged_tree.lines().next().unwrap().trim().to_string();
    let m = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", p1, "-p", p2, "-m", msg],
    );
    let adv = lab.request(json!({"op": "advance", "commit": m, "shared": true}));
    assert_eq!(adv.code, 0, "{}", adv.out);
    assert_eq!(adv.json["ok"], true, "{}", adv.out);
    m
}

#[test]
fn side_branch_own_landing_followed_before_later_revert() {
    let lab = Lab::new("follow-side-revert");
    let repo = lab.repo();
    let b0 = lab.main();
    let w1 = lab.connect("w1");
    let peer = lab.connect("peer");

    // Hold w1 at B0, land L1 from w1 without letting w1 follow it.
    lab.quiet(&w1, &["hold", "turn", "--for", "60"]);
    lab.set_line(&w1, "f.txt", 2, "w1-side-L1");
    let (_c1, l1) = enqueue_and_land(&lab, &w1);

    // Bring L1 in as the SECOND parent of merge M(p1=P1, p2=L1), then revert L1.
    let p1 = commit_file_on(&lab, &b0, "peer.txt", "from-peer\n", "peer P1");
    let m = advance_shared_merge(&lab, &p1, &l1, "merge L1 on p2");
    lab.quiet(&peer, &["revert", &l1]);
    lab.quiet(&repo, &["queue", "run"]);

    // w1 must recognize M as its missed landing step, not skip straight to R1.
    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st["missed_landing"], m,
        "side-branch own landing must be attributed to merge step M: {st}"
    );

    // Release hold and catch up: w1 follows M then R1, removing reverted content
    // and never re-publishing L1.
    lab.quiet(&w1, &["hold", "turn", "--release"]);
    let pc = lab.quiet(&w1, &["publish", "--catch-up"]);
    assert!(
        pc["published"].is_null(),
        "must not re-publish reverted side landing: {pc}"
    );
    assert!(pc["missed_landing"].is_null(), "{pc}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    assert_eq!(lab.read(&w1, "peer.txt"), "from-peer\n");
    assert_eq!(lab.quiet(&w1, &["status", "--no-plugins"])["behind"], false);
}

#[test]
fn side_branch_own_landing_with_local_commit_and_new_change_no_false_conflict() {
    let lab = Lab::new("follow-side-local-edit");
    let b0 = lab.main();
    let w1 = lab.connect("w1");

    // w1 commits H1, lands L1 while held, starts a new change, and keeps an
    // uncommitted refinement on the same line of f.txt.
    lab.quiet(&w1, &["hold", "turn", "--for", "60"]);
    lab.set_line(&w1, "f.txt", 2, "w1-L1");
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-qm", "H1"]);
    let (_c1, l1) = enqueue_and_land(&lab, &w1);

    lab.quiet(&w1, &["new"]);
    lab.set_line(&w1, "f.txt", 2, "w1-L1-v2-uncommitted");

    let p1 = commit_file_on(&lab, &b0, "peer.txt", "from-peer\n", "peer P1");
    let m = advance_shared_merge(&lab, &p1, &l1, "merge L1 on p2");

    lab.quiet(&w1, &["hold", "turn", "--release"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(synced["unresolved"], json!([]), "{synced}");
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(synced["behind"], false, "{synced}");
    assert!(synced["missed_landing"].is_null(), "{synced}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "w1-L1-v2-uncommitted");
    assert_eq!(lab.read(&w1, "peer.txt"), "from-peer\n");

    // commit_base must keep HEAD at H1+M (not pull uncommitted edit into Aigit-Catch-Up).
    let head_f = lab.git(&w1, &["show", "HEAD:f.txt"]);
    assert_eq!(
        head_f.lines().nth(1),
        Some("w1-L1"),
        "uncommitted edit must not be pulled into catch-up commit:\n{head_f}"
    );
    assert_eq!(lab.git(&w1, &["show", "HEAD:peer.txt"]), "from-peer");
    assert_eq!(lab.git(&w1, &["merge-base", "HEAD", &m]), m);
}

#[test]
fn multiple_side_own_landings_in_same_merge_dedup_and_commit_base() {
    let lab = Lab::new("follow-side-multi");
    let b0 = lab.main();
    let w1 = lab.connect("w1");

    lab.quiet(&w1, &["hold", "turn", "--for", "60"]);
    lab.write(&w1, "a.txt", "a1\n");
    lab.git(&w1, &["add", "a.txt"]);
    lab.git(&w1, &["commit", "-qm", "H1"]);
    let (_c1, _l1) = enqueue_and_land(&lab, &w1);

    lab.write(&w1, "b.txt", "b1\n");
    lab.git(&w1, &["add", "b.txt"]);
    lab.git(&w1, &["commit", "-qm", "H2"]);
    let (_c1_again, l2) = enqueue_and_land(&lab, &w1);

    lab.quiet(&w1, &["new"]);
    lab.write(&w1, "b.txt", "b2-uncommitted\n");

    let p1 = commit_file_on(&lab, &b0, "peer.txt", "from-peer\n", "peer P1");
    let m = advance_shared_merge(&lab, &p1, &l2, "merge L1+L2 on p2");

    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st["missed_landing"], m, "{st}");

    lab.quiet(&w1, &["hold", "turn", "--release"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(synced["unresolved"], json!([]), "{synced}");
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(synced["behind"], false, "{synced}");
    assert!(synced["missed_landing"].is_null(), "{synced}");
    assert_eq!(lab.read(&w1, "a.txt"), "a1\n");
    assert_eq!(lab.read(&w1, "b.txt"), "b2-uncommitted\n");
    assert_eq!(lab.read(&w1, "peer.txt"), "from-peer\n");

    // commit_base must use H2 (latest landing in the batch), keeping b2 uncommitted.
    assert_eq!(lab.git(&w1, &["show", "HEAD:a.txt"]), "a1");
    assert_eq!(lab.git(&w1, &["show", "HEAD:b.txt"]), "b1");
    assert_eq!(lab.git(&w1, &["show", "HEAD:peer.txt"]), "from-peer");
}

#[test]
fn side_branch_partial_yield_preserves_new_edits_but_does_not_reland_the_yield() {
    let lab = Lab::new("follow-side-partial-yield");
    let repo = lab.repo();
    let b0 = lab.main();
    let w1 = lab.connect("w1");

    lab.quiet(&w1, &["hold", "turn", "--for", "60"]);
    lab.write(&w1, "a.txt", "a1\n");
    lab.git(&w1, &["add", "a.txt"]);
    lab.git(&w1, &["commit", "-qm", "H1"]);
    let (_c1, l1) = enqueue_and_land(&lab, &w1);

    lab.quiet(&w1, &["new"]);
    lab.write(&w1, "b.txt", "b1\n");
    lab.git(&w1, &["add", "b.txt"]);
    lab.git(&w1, &["commit", "-qm", "H2"]);
    let (_c2, l2) = enqueue_and_land(&lab, &w1);

    let h2 = lab.git(&w1, &["rev-parse", "HEAD"]);
    // Yield L2 back to L1 on the side branch, leaving L1 live and L2 reverted
    // inside the same merge step M.
    let rb = lab.request(json!({
        "op": "enqueue",
        "to": l1,
        "expect": {"main": l2},
        "message": "yield L2",
    }));
    assert_eq!(rb.code, 0, "{}", rb.out);
    lab.quiet(&repo, &["queue", "run"]);
    let r2 = lab.main();

    lab.write(&w1, "a.txt", "a2-uncommitted\n");

    let p1 = commit_file_on(&lab, &b0, "peer.txt", "from-peer\n", "peer P1");
    let m = advance_shared_merge(&lab, &p1, &r2, "merge L1 + yielded L2 on p2");

    let st = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st["missed_landing"], l1, "{st}");

    lab.quiet(&w1, &["hold", "turn", "--release"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(synced["unresolved"], json!([]), "{synced}");
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(synced["behind"], false, "{synced}");
    assert_eq!(lab.read(&w1, "a.txt"), "a2-uncommitted\n");
    assert!(!w1.join("b.txt").exists());
    assert_eq!(lab.read(&w1, "peer.txt"), "from-peer\n");
    assert_eq!(lab.git(&w1, &["show", "HEAD:a.txt"]), "a1");
    // The user commit is still in Git, while the followed tree and real
    // index respect the rollback. A subsequent ordinary land cannot undo it.
    assert_eq!(lab.git(&w1, &["show", &format!("{h2}:b.txt")]), "b1");
    assert_eq!(
        lab.git_code(&w1, &["merge-base", "--is-ancestor", &h2, "HEAD"])
            .0,
        0
    );
    assert_ne!(lab.git_code(&w1, &["cat-file", "-e", "HEAD:b.txt"]).0, 0);
    assert_eq!(lab.git(&w1, &["ls-files", "b.txt"]), "");
    assert_eq!(lab.main(), m);
    lab.ok(&w1, &["land"]);
    lab.settle();
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:a.txt"]),
        "a2-uncommitted"
    );
    assert_ne!(
        lab.git_code(&repo, &["cat-file", "-e", "refs/aigit/main:b.txt"])
            .0,
        0
    );
}

#[test]
fn two_consecutive_side_merges_chain_prev_head_for_commit_base() {
    let lab = Lab::new("follow-side-prev-head");
    let b0 = lab.main();
    let w1 = lab.connect("w1");

    lab.quiet(&w1, &["hold", "turn", "--for", "60"]);
    lab.write(&w1, "a.txt", "a1\n");
    lab.git(&w1, &["add", "a.txt"]);
    lab.git(&w1, &["commit", "-qm", "H1"]);
    let (_c1, l1) = enqueue_and_land(&lab, &w1);

    let p1 = commit_file_on(&lab, &b0, "p1.txt", "p1\n", "peer P1");
    let m1 = advance_shared_merge(&lab, &p1, &l1, "merge L1 on p2");

    // Without syncing w1 yet, commit H2 on top of H1 and land L2 onto M1, then
    // bring L2 onto a second shared merge M2(p1=P2, p2=L2).
    lab.write(&w1, "b.txt", "b1\n");
    lab.git(&w1, &["add", "b.txt"]);
    lab.git(&w1, &["commit", "-qm", "H2"]);
    let (_c1_v2, l2) = enqueue_and_land(&lab, &w1);

    let p2 = commit_file_on(&lab, &m1, "p2.txt", "p2\n", "peer P2");
    let _m2 = advance_shared_merge(&lab, &p2, &l2, "merge L2 on p2");

    lab.quiet(&w1, &["new"]);
    lab.write(&w1, "b.txt", "b2-uncommitted\n");

    lab.quiet(&w1, &["hold", "turn", "--release"]);
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["pending"], json!([]), "{synced}");
    assert_eq!(synced["unresolved"], json!([]), "{synced}");
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(synced["behind"], false, "{synced}");
    assert!(synced["missed_landing"].is_null(), "{synced}");
    assert_eq!(lab.read(&w1, "a.txt"), "a1\n");
    assert_eq!(lab.read(&w1, "b.txt"), "b2-uncommitted\n");
    assert_eq!(lab.read(&w1, "p1.txt"), "p1\n");
    assert_eq!(lab.read(&w1, "p2.txt"), "p2\n");
    assert_eq!(lab.git(&w1, &["show", "HEAD:a.txt"]), "a1");
    assert_eq!(lab.git(&w1, &["show", "HEAD:b.txt"]), "b1");
    assert_eq!(lab.git(&w1, &["show", "HEAD:p1.txt"]), "p1");
    assert_eq!(lab.git(&w1, &["show", "HEAD:p2.txt"]), "p2");
}
