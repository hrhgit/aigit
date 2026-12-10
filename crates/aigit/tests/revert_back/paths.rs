//! Regression tests for every path that advances a workdir across own reverts
//! (F08, F09, F10, F11, F13, F14-TopoA, F15, F25, F26, F39).
use crate::common::{Lab, landed};
use crate::{has_conflict_markers, open_detached_for_dir, show};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

// F08: `finalize` after resolving a main conflict with a local commit must keep
// own reverted content and must NOT silently commit uncommitted or untracked files.
#[test]
fn f08_finalize_keeps_own_revert_without_committing_uncommitted_or_untracked() {
    let lab = Lab::new("f08-finalize");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 lands L1 on f.txt (line 2).
    lab.set_line(&w1, "f.txt", 2, "from-l1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // Disable follow so w1 stays at L1 while making a local commit + conflict + dirty edits.
    lab.no_follow();
    lab.write(&w1, "g.txt", "g-w1\n");
    lab.git(&w1, &["add", "g.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "w1 commit on g"]);

    // w2 lands a conflicting edit on g.txt, then repo reverts L1.
    lab.write(&w2, "g.txt", "g-w2\n");
    assert!(landed(&lab.quiet(&w2, &["land"])));
    lab.quiet(&repo, &["queue", "run"]);
    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    lab.quiet(&repo, &["queue", "run"]);

    // Add uncommitted modification on f.txt line 9 and an untracked file before merging.
    lab.set_line(&w1, "f.txt", 9, "uncommitted-line9");
    lab.write(&w1, "scratch.txt", "do-not-commit\n");

    let merged = lab.quiet(&w1, &["merge"]);
    assert!(
        merged["unresolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "g.txt"),
        "{merged}"
    );
    assert!(has_conflict_markers(&lab.read(&w1, "g.txt")));

    // Resolve g.txt conflict and finalize via `sync`.
    lab.write(&w1, "g.txt", "g-resolved\n");
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");

    // Own reverted content (f.txt line 2) and uncommitted line 9 MUST survive.
    assert_eq!(lab.line(&w1, "f.txt", 2), "from-l1");
    assert_eq!(lab.line(&w1, "f.txt", 9), "uncommitted-line9");
    assert_eq!(lab.read(&w1, "scratch.txt"), "do-not-commit\n");

    // HEAD commit must NOT contain untracked scratch.txt or uncommitted line 9!
    let (code_scratch, _) = lab.git_code(&w1, &["show", "HEAD:scratch.txt"]);
    assert_ne!(code_scratch, 0, "untracked file must not be committed");
    let head_f = lab.git(&w1, &["show", "HEAD:f.txt"]);
    assert!(
        !head_f.contains("uncommitted-line9"),
        "uncommitted edit must not be committed into HEAD: {head_f}"
    );
    assert_eq!(lab.git(&w1, &["show", "HEAD:g.txt"]), "g-resolved");
}

// F09: main checkout (`post-commit` replay) after own landing was reverted must
// preserve reverted f.txt as uncommitted edit and NEVER silently re-land it onto main.
#[test]
fn f09_main_checkout_post_commit_keeps_reverted_without_relanding() {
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

    // 1. Main checkout's working tree MUST still keep reverted `from-repo-l1` in f.txt.
    assert_eq!(
        lab.line(&repo, "f.txt", 2),
        "from-repo-l1",
        "post-commit replay must not wipe reverted f.txt"
    );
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
// must still recognize `aigit-dir-id` and preserve own reverted content.
#[test]
fn f10_main_checkout_missing_or_corrupt_state_preserves_own_revert() {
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
        assert_eq!(
            lab.line(&repo, "f.txt", 2),
            "repo-l1-content",
            "{label}: main checkout must preserve own reverted content even without aigit-work.json"
        );
    }
}

// F11: external `followCommand`: (a) crossing ONLY own revert produces empty follow paths
// and must NOT invoke `followCommand`; (b) non-zero exit must be reported, not swallowed.
#[test]
fn f11_follow_command_skips_own_revert_only_and_reports_nonzero_exit() {
    // Part (a): own revert only -> followCommand not called and content preserved.
    {
        let lab = Lab::new("f11-skip-empty");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let marker = lab.root.join("follow-called");
        lab.git(
            &repo,
            &[
                "config",
                "aigit.followCommand",
                &format!("touch '{}' && exit 1", marker.display()),
            ],
        );

        lab.set_line(&w1, "f.txt", 2, "jia-only");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();

        assert!(
            !marker.exists(),
            "followCommand must not be invoked when crossing only own revert"
        );
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-only");
        let st = lab.ok(&w1, &["status"]);
        assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
    }

    // Part (b): another dir's change + own revert -> followCommand runs and non-zero exit is surfaced.
    {
        let lab = Lab::new("f11-nonzero");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");

        lab.set_line(&w1, "f.txt", 2, "jia-v1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.no_follow();
        assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
        lab.quiet(&repo, &["queue", "run"]);
        lab.write(&w2, "g.txt", "from-w2\n");
        assert!(landed(&lab.quiet(&w2, &["land"])));
        lab.quiet(&repo, &["queue", "run"]);

        lab.git(&repo, &["config", "aigit.follow", "true"]);
        lab.git(
            &repo,
            &["config", "aigit.followCommand", "echo boom >&2; exit 1"],
        );
        lab.quiet(&repo, &["queue", "run"]);

        let st = lab.quiet(&w1, &["status"]);
        assert!(
            st["catch_up_error"]
                .as_str()
                .is_some_and(|s| s.contains("boom")),
            "non-zero followCommand must record catch_up_error: {st}"
        );
        assert_eq!(lab.line(&w1, "f.txt", 2), "jia-v1");
    }
}

// F13: relanded `L1 -> R1 -> L2` (same change) must NOT resurrect L1 when crossing R1..L2.
#[test]
fn f13_relanded_landing_does_not_resurrect_old_reverted_content() {
    let lab = Lab::new("f13-reland");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 lands L1 (f.txt line 2 = old-v1).
    lab.set_line(&w1, "f.txt", 2, "old-v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1 = lab.main();

    // Freeze w1 at L1, revert L1 -> R1, then manually reland c1's version -> L2, then revert L2?
    // Even simpler: w1 is on L1; repo reverts L1 -> R1; another copy/request relands a new version of c1 (L2) changing line 2 to "new-v2".
    lab.no_follow();
    assert!(landed(&lab.quiet(&repo, &["revert", &l1])));
    lab.quiet(&repo, &["queue", "run"]);

    // Publish a new version of c1 on R1 with f.txt line 2 = "new-v2", and land it.
    let r1 = lab.main();
    lab.set_line(&w2, "f.txt", 2, "new-v2");
    lab.git(&w2, &["add", "f.txt"]);
    let tree_v2 = lab.git(&w2, &["write-tree"]);
    let v2_msg = format!("reland c1\n\nAigit-Change: {c1}\n");
    let v2 = lab.git(&repo, &["commit-tree", &tree_v2, "-p", &r1, "-m", &v2_msg]);
    let pub_ans = lab.request(json!({
        "op": "publish",
        "change": c1,
        "commit": v2,
    }));
    assert_eq!(pub_ans.json["ok"], true, "{}", pub_ans.out);
    let enq = lab.request(json!({
        "op": "enqueue",
        "change": c1,
        "version": v2,
    }));
    assert_eq!(enq.json["ok"], true, "{}", enq.out);
    lab.quiet(&repo, &["queue", "run"]);
    assert!(
        lab.git(&repo, &["show", "refs/aigit/main:f.txt"])
            .contains("new-v2")
    );

    // Now w1 (still at L1) syncs to L2: MUST get `new-v2`, NOT resurrect `old-v1`!
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(
        lab.line(&w1, "f.txt", 2),
        "new-v2",
        "relanded L2 must win; old L1 must not be resurrected: {synced}"
    );
    assert!(
        synced["reverted"].as_array().unwrap().is_empty(),
        "relanded change must have no active reverted items: {synced}"
    );
}

// F14 Topology A: revert commit on second parent of a shared-history merge advance
// must still be found via kernel `landings` (not first-parent git log).
#[test]
fn f14_side_branch_revert_via_shared_advance_preserves_content() {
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
    // so w1 MUST keep `side-l1` and also get `side-g`!
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "side-l1");
    assert_eq!(lab.read(&w1, "g.txt"), "side-g\n");
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
}

// F15 + F25 + F26: when base adjustment conflicts (`--to` reverting stacked landings where w1
// also touched non-conflicting g.txt), do NOT fall back and wipe content, do NOT record sticky
// `catch_up_error`; treat as normal main conflict so `aigit merge` writes conflict markers and
// preserves non-conflicting g.txt.
#[test]
fn f15_f25_f26_base_adjust_conflict_is_normal_main_conflict_no_sticky_error() {
    let lab = Lab::new("f15-f25-f26");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let init = lab.main();

    // w1 lands L1 touching f.txt line 2 AND g.txt.
    lab.set_line(&w1, "f.txt", 2, "w1-f-l1");
    lab.write(&w1, "g.txt", "w1-g-l1\n");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // w2 lands L2 overwriting f.txt line 2 -> w1 catches up to L2.
    lab.set_line(&w2, "f.txt", 2, "w2-f-l2");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.line(&w1, "f.txt", 2), "w2-f-l2");

    // Roll back main to `init` (`--to`), reverting both L1 and L2 in one rollback commit.
    assert!(landed(&lab.ok(&repo, &["revert", "--to", &init])));
    lab.settle();

    // 1. Auto spread must NOT wipe w1's g.txt and must NOT set bogus `catch_up_error`.
    //    Both w1 (peel conflict) and w2 (post-peel 3-way conflict) must report normal
    //    main conflict on f.txt via `status.pending`.
    let st = lab.ok(&w1, &["status"]);
    assert!(
        st["catch_up_error"].is_null(),
        "F25/F26: base-adjust conflict must NOT set catch_up_error: {st}"
    );
    assert!(
        st["pending"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "f.txt"),
        "status must report normal main conflict on f.txt: {st}"
    );
    assert_eq!(lab.read(&w1, "g.txt"), "w1-g-l1\n");
    let st2 = lab.ok(&w2, &["status"]);
    assert!(
        st2["catch_up_error"].is_null(),
        "w2 must NOT set catch_up_error on post-peel conflict: {st2}"
    );
    assert!(
        st2["pending"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "f.txt"),
        "w2 status must also report normal main conflict on f.txt: {st2}"
    );

    // 2. Manual `aigit sync` must refuse with pending conflict (NOT silently wipe f.txt or g.txt).
    let synced = lab.run(&w1, &["sync"], &[], None);
    assert_eq!(synced.code, 1, "{}", synced.out);
    assert!(
        synced.json["pending"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "f.txt"),
        "sync must report pending conflict on f.txt without wiping: {}",
        synced.out
    );
    assert_eq!(lab.read(&w1, "g.txt"), "w1-g-l1\n");

    // 3. `aigit merge` writes conflict markers on f.txt while cleanly keeping w1-g-l1 in g.txt!
    let merged = lab.ok(&w1, &["merge"]);
    assert!(
        merged["unresolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "f.txt"),
        "merge must leave f.txt unresolved: {merged}"
    );
    let f_conflict = lab.read(&w1, "f.txt");
    assert!(has_conflict_markers(&f_conflict), "{f_conflict}");
    assert!(
        f_conflict.contains("w2-f-l2") && f_conflict.contains("\n2\n"),
        "conflict markers must show ours vs main:\n{f_conflict}"
    );
    assert_eq!(
        lab.read(&w1, "g.txt"),
        "w1-g-l1\n",
        "non-conflicting reverted g.txt must be kept cleanly without markers"
    );

    // 4. Resolve f.txt and sync: succeeds cleanly, no sticky error, c1 rebound & attached.
    lab.set_line(&w1, "f.txt", 2, "w1-resolved");
    let done = lab.ok(&w1, &["sync"]);
    assert_eq!(done["ok"], true, "{done}");
    assert!(done["catch_up_error"].is_null(), "{done}");
    assert_eq!(done["status"]["change"]["id"], c1.as_str(), "{done}");
    assert_eq!(lab.read(&w1, "g.txt"), "w1-g-l1\n");
    assert!(open_detached_for_dir(&lab, &w1).is_empty());
    assert_eq!(show(&lab, &c1)["dir"]["attached"], true);
}

// F39: main checkout with a non-conflicting staged index edit must preserve it when
// fast-forwarding across its own revert.
#[test]
fn f39_main_checkout_preserves_staged_edit_when_crossing_own_revert() {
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
    assert_eq!(lab.line(&repo, "f.txt", 2), "repo-l1");
    assert_eq!(
        lab.git(&repo, &["diff", "--cached", "--name-only"]),
        "g.txt",
        "F39: non-conflicting staged edit must survive crossing own revert"
    );
    let _ = PathBuf::from(&repo);
}
