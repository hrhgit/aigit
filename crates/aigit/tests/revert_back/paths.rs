//! Main checkout, replay and shared history all follow the same revert.
use crate::common::{Lab, landed};
use serde_json::json;
use std::fs;
#[test]
fn f09_main_checkout_post_commit_brings_in_revert() {
    let lab = Lab::new("f09-post-commit");
    let repo = lab.repo();

    // Main checkout lands L1 on f.txt (via aigit land).
    lab.set_line(&repo, "f.txt", 2, "from-repo-l1");
    let c1 = lab.ok(&repo, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert_eq!(lab.line(&repo, "f.txt", 2), "from-repo-l1");

    // Prevent follow so main checkout stays at L1 while L1 is reverted on refs/aigit/main.
    lab.no_follow();
    let w2 = lab.connect("w2");
    assert!(landed(&lab.quiet(&w2, &["revert", &c1])));
    lab.quiet(&w2, &["queue", "run"]);

    // Main checkout commits an unrelated file g.txt directly with `git commit` -> triggers post-commit hook!
    lab.write(&repo, "g.txt", "repo-commit-g\n");
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "commit g on main"]);
    lab.quiet(&repo, &["queue", "run"]);

    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.read(&repo, "g.txt"), "repo-commit-g\n");

    // 2. refs/aigit/main MUST have g.txt's commit, and MUST NOT silently re-land f.txt!
    let main_f = lab.git(&repo, &["show", "refs/aigit/main:f.txt"]);
    assert!(
        !main_f.contains("from-repo-l1"),
        "post-commit replay must NOT silently re-land reverted f.txt onto main:\n{main_f}"
    );
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:g.txt"]),
        "repo-commit-g"
    );
}

// F10: main checkout fast-forward (`mirror::align`) with missing or corrupt `aigit-work.json`
// follows the same revert with either form of missing state.
#[test]
fn f10_main_checkout_missing_or_corrupt_state_follows_revert() {
    for (label, corrupt) in [("f10-missing", false), ("f10-corrupt", true)] {
        let lab = Lab::new(label);
        let repo = lab.repo();
        let w2 = lab.connect("w2");

        lab.set_line(&repo, "f.txt", 2, "repo-l1-content");
        let c1 = lab.ok(&repo, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();
        let _ = lab.git(&repo, &["status", "-s"]);

        let work_json = repo.join(".git").join("aigit-work.json");
        if corrupt {
            fs::write(&work_json, "{not-json").unwrap();
        } else {
            let _ = fs::remove_file(&work_json);
        }

        // Revert from w2 and run queue -> `mirror::align` fast-forwards main checkout across R1.
        assert!(landed(&lab.quiet(&w2, &["revert", &c1])));
        lab.quiet(&w2, &["queue", "run"]);
        let st = lab.quiet(&repo, &["status"]);
        assert_eq!(st["ok"], true, "{st}");
        assert_eq!(lab.line(&repo, "f.txt", 2), "2", "{label}");
    }
}

#[test]
fn f14_side_branch_revert_via_shared_advance_removes_content() {
    let lab = Lab::new("f14-topo-a");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // w1 lands L1 on f.txt line 2.
    lab.set_line(&w1, "f.txt", 2, "side-l1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1 = lab.main();

    // Freeze w1 at L1.
    lab.no_follow();
    // Create revert R1 on refs/aigit/main, then create side commit A1 on L1 and merge M(p1=A1, p2=R1).
    assert!(landed(&lab.quiet(&repo, &["revert", &l1])));
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();

    // Build A1 (child of L1 modifying g.txt) and merge M (p1=A1, p2=R1, tree = R1's f.txt + A1's g.txt).
    let w2 = lab.connect("w2");
    lab.git(&w2, &["checkout", "--detach", &l1]);
    lab.write(&w2, "g.txt", "side-g\n");
    lab.git(&w2, &["add", "g.txt"]);
    lab.git(&w2, &["commit", "-q", "-m", "A1 on p1"]);
    let a1 = lab.git(&w2, &["rev-parse", "HEAD"]);
    // Restore f.txt to R1's version so merge tree reflects both A1 and R1.
    let f_r1 = lab.git(&repo, &["show", &format!("{r1}:f.txt")]);
    lab.write(&w2, "f.txt", &format!("{f_r1}\n"));
    lab.git(&w2, &["add", "f.txt"]);
    let m_tree = lab.git(&w2, &["write-tree"]);
    let m = lab.git(
        &repo,
        &[
            "commit-tree",
            &m_tree,
            "-p",
            &a1,
            "-p",
            &r1,
            "-m",
            "merge R1 on p2",
        ],
    );
    let adv = lab.request(json!({
        "op": "advance",
        "commit": m,
        "shared": true,
    }));
    assert_eq!(adv.json["ok"], true, "{}", adv.out);

    // Now w1 syncs from L1 to M: kernel knows L1 was reverted by R1 (ancestor of M via p2),

    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    assert_eq!(lab.read(&w1, "g.txt"), "side-g\n");
    assert_eq!(synced["reverted"][0]["change"], c1);
}

// F39: main checkout with a non-conflicting staged index edit must preserve it when
// fast-forwarding across its own revert.
#[test]
fn r51_f39_main_checkout_preserves_other_staged_edit_when_crossing_own_revert() {
    let lab = Lab::new("f39-staged");
    let repo = lab.repo();
    let w2 = lab.connect("w2");

    lab.set_line(&repo, "f.txt", 2, "repo-l1");
    let c1 = lab.ok(&repo, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // Stage a non-conflicting edit on tracked g.txt before reverting L1 and aligning across R1.
    lab.write(&repo, "g.txt", "keep-staged\n");
    lab.git(&repo, &["add", "g.txt"]);
    assert_eq!(
        lab.git(&repo, &["diff", "--cached", "--name-only"]),
        "g.txt"
    );

    assert!(landed(&lab.quiet(&w2, &["revert", &c1])));
    lab.quiet(&w2, &["queue", "run"]);
    let st = lab.quiet(&repo, &["status"]);
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(
        lab.git(&repo, &["diff", "--cached", "--name-only"]),
        "g.txt",
        "F39: non-conflicting staged edit must survive crossing own revert"
    );
}

#[test]
fn divergent_staged_and_worktree_edits_on_incoming_path() {
    let lab = Lab::new("revert-index-fallback");
    let w = lab.connect("w");
    let peer = lab.connect("peer");
    lab.no_follow();
    lab.set_line(&w, "f.txt", 7, "staged");
    lab.git(&w, &["add", "f.txt"]);
    lab.set_line(&w, "f.txt", 7, "worktree");
    lab.set_line(&peer, "f.txt", 2, "main");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&w, &["sync"]);
    let head = lab.git(&w, &["show", "HEAD:f.txt"]);
    assert_eq!(head.lines().nth(1), Some("main"));
    assert_eq!(head.lines().nth(6), Some("7"));
    assert_eq!(
        lab.git(&w, &["show", ":f.txt"]),
        head.replace("\n7\n", "\nstaged\n")
    );
    assert_eq!(lab.line(&w, "f.txt", 7), "worktree");
    assert_eq!(lab.line(&w, "f.txt", 2), "main");
}
