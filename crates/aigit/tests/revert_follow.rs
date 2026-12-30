//! A checkout advances across its own outstanding landings before following a revert.
use crate::common::{self, Lab, write_exec};
use serde_json::json;
use std::fs;

#[test]
fn main_checkout_follows_own_landing_before_same_tree_or_peer_edit() {
    for peer_edits in [false, true] {
        let lab = Lab::new("main-missed-revert");
        let repo = lab.repo();
        let peer = lab.connect("peer");
        lab.quiet(&repo, &["hold", "author"]);
        lab.set_line(&repo, "f.txt", 2, "author");
        let published = lab.quiet(&repo, &["publish"]);
        let queued = lab.request(json!({"op":"enqueue","change":published["status"]["change"]["id"],"version":published["published"]}));
        assert_eq!(queued.code, 0, "{}", queued.out);
        lab.quiet(&peer, &["queue", "run"]);
        let landing = lab.main();
        lab.quiet(&peer, &["revert", &landing]);
        if peer_edits {
            lab.write(&peer, "peer.txt", "peer\n");
            lab.quiet(&peer, &["land"]);
        }
        assert_eq!(lab.quiet(&repo, &["status"])["missed_landing"], landing);
        lab.quiet(&repo, &["hold", "author", "--release"]);
        let status = lab.quiet(&repo, &["status"]);
        assert!(status["missed_landing"].is_null(), "{status}");
        assert_eq!(lab.branch_main(), lab.main());
        assert_eq!(lab.line(&repo, "f.txt", 2), "2");
        if peer_edits {
            assert_eq!(lab.read(&repo, "peer.txt"), "peer\n");
        }
        assert!(lab.quiet(&repo, &["publish", "--catch-up"])["published"].is_null());
    }
}

#[test]
fn same_file_and_directory_conflict_uses_the_authors_final_path() {
    for keep_dir in [false, true] {
        let lab = Lab::new("resolve-file-dir");
        let repo = lab.repo();
        lab.write(&repo, "d", "before\n");
        lab.git(&repo, &["add", "d"]);
        lab.git(&repo, &["commit", "-qm", "base"]);
        lab.quiet(&repo, &["status"]);
        let w = lab.connect("author");
        let p = lab.connect("peer");
        lab.no_follow();
        lab.write(&p, "d", "from peer\n");
        lab.quiet(&p, &["land"]);
        fs::remove_file(w.join("d")).unwrap();
        fs::create_dir_all(w.join("d/sub")).unwrap();
        lab.write(&w, "d/sub/f", "author\n");
        lab.git(&w, &["add", "-A"]);
        lab.git(&w, &["commit", "-qm", "file becomes directory"]);
        lab.quiet(&w, &["merge"]);
        for file in fs::read_dir(&w).unwrap() {
            let file = file.unwrap();
            if file.file_name().to_string_lossy().starts_with("d~") {
                fs::remove_file(file.path()).unwrap();
            }
        }
        if !keep_dir {
            fs::remove_dir_all(w.join("d")).unwrap();
            lab.write(&w, "d", "chosen\n");
        }
        lab.quiet(&w, &["sync"]);
        assert_eq!(lab.status(&w), "");
        let (path, expected) = if keep_dir {
            ("HEAD:d/sub/f", "author")
        } else {
            ("HEAD:d", "chosen")
        };
        assert_eq!(lab.git(&w, &["show", path]), expected);
    }
}

#[test]
fn unrelated_side_merge_is_absent_from_revert_blockers() {
    let lab = Lab::new("unrelated-revert-blocker");
    let repo = lab.repo();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.git(&repo, &["checkout", "-qb", "side"]);
    lab.write(&repo, "side.txt", "side\n");
    lab.git(&repo, &["add", "side.txt"]);
    lab.git(&repo, &["commit", "-qm", "unrelated side"]);
    lab.git(&repo, &["checkout", "-q", "main"]);
    lab.set_line(&a, "f.txt", 2, "first");
    let first = lab.quiet(&a, &["land"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.quiet(&repo, &["queue", "run"]);
    lab.git(&repo, &["merge", "--no-ff", "side", "-m", "side merge"]);
    lab.quiet(&b, &["sync"]);
    lab.set_line(&b, "f.txt", 2, "second");
    let second = lab.quiet(&b, &["land"])["entry"]["candidate"].clone();
    let reject = lab.run(&repo, &["revert", &first], &[], None);
    assert_eq!(reject.code, 1, "{}", reject.out);
    assert_eq!(reject.json["data"]["blocking"][0]["commit"], second);
    assert!(
        reject.json["data"]["blocking_commits"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{}",
        reject.out
    );
}

#[test]
fn queue_closes_detached_revert_before_checking_the_next_entry() {
    let lab = Lab::new("close-between-entries");
    let repo = lab.repo();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.set_line(&a, "f.txt", 2, "first");
    let first = lab.quiet(&a, &["land"])["entry"].clone();
    lab.quiet(&b, &["sync"]);
    lab.set_line(&b, "f.txt", 8, "other");
    let published = lab.quiet(&b, &["publish"]);
    let log = lab.root.join("observed-open");
    lab.hook(&format!("cat >/dev/null\necho '{{\"protocol\":2,\"op\":\"changes\",\"open\":true}}' | '{}' request > '{}'",common::aigit_bin(),log.display()));
    lab.quiet(
        &repo,
        &["revert", "--no-wait", first["candidate"].as_str().unwrap()],
    );
    assert_eq!(lab.request(json!({"op":"enqueue","change":published["status"]["change"]["id"],"version":published["published"]})).code,0);
    lab.quiet(&repo, &["queue", "run"]);
    let observed: serde_json::Value = serde_json::from_slice(&fs::read(log).unwrap()).unwrap();
    let open = observed["changes"].as_array().unwrap();
    assert!(
        open.iter()
            .any(|c| c["id"] == published["status"]["change"]["id"])
    );
    assert!(
        !open.iter().any(|c| c["id"] == first["change"]),
        "{observed}"
    );
}

#[test]
fn v04_main_checkout_post_commit_follows_own_reverted_landing() {
    for follow_false in [false, true] {
        let lab = Lab::new("v04-post-commit");
        let repo = lab.repo();
        let peer = lab.connect("peer");
        if follow_false {
            lab.no_follow();
        } else {
            lab.quiet(&repo, &["hold", "turn"]);
        }
        lab.set_line(&repo, "f.txt", 2, "reverted-L1");
        let published = lab.quiet(&repo, &["publish"]);
        assert_eq!(
            lab.request(json!({
                "op": "enqueue",
                "change": published["status"]["change"]["id"],
                "version": published["published"],
            }))
            .code,
            0
        );
        lab.quiet(&repo, &["queue", "run"]);
        let l1 = lab.main();
        lab.quiet(&peer, &["revert", &l1]);
        lab.quiet(&repo, &["queue", "run"]);
        if !follow_false {
            lab.quiet(&repo, &["hold", "turn", "--release"]);
        }

        // Plain git commit on unrelated file must go through FollowSteps (L1 -> R1).
        lab.write(&repo, "g.txt", "main-unrelated\n");
        lab.git(&repo, &["add", "g.txt"]);
        lab.git(&repo, &["commit", "-qm", "unrelated"]);
        lab.quiet(&repo, &["queue", "run"]);
        let st = lab.quiet(&repo, &["status"]);
        assert_eq!(st["behind"], false, "{st}");
        assert!(st["missed_landing"].is_null(), "{st}");
        assert_eq!(lab.line(&repo, "f.txt", 2), "2");
        assert_eq!(
            lab.git(&repo, &["show", "refs/aigit/main:f.txt"])
                .lines()
                .nth(1),
            Some("2")
        );
        assert_eq!(
            lab.git(&repo, &["show", "refs/aigit/main:g.txt"]),
            "main-unrelated"
        );
    }
}

#[test]
fn v05_lost_work_json_still_follows_own_landing_by_dir_id() {
    let lab = Lab::new("v05-lost-work-json");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 2, "reverted-L1");
    let published = lab.quiet(&w, &["publish"]);
    assert_eq!(
        lab.request(json!({
            "op": "enqueue",
            "change": published["status"]["change"]["id"],
            "version": published["published"],
        }))
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&w, &["new"]);
    lab.quiet(&peer, &["revert", &l1]);
    lab.quiet(&repo, &["queue", "run"]);

    // Corrupt aigit-work.json so state.change is None and is_enlisted() would be false.
    let gitdir = std::path::PathBuf::from(lab.git(&w, &["rev-parse", "--absolute-git-dir"]));
    fs::write(gitdir.join("aigit-work.json"), "{corrupt").unwrap();
    lab.quiet(&w, &["hold", "turn", "--release"]);

    let st = lab.quiet(&w, &["status"]);
    assert_eq!(st["missed_landing"], l1, "{st}");
    let pub2 = lab.quiet(&w, &["publish", "--catch-up"]);
    assert!(
        pub2["published"].is_null(),
        "must not republish reverted content: {pub2}"
    );
    assert_eq!(lab.line(&w, "f.txt", 2), "2");
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:f.txt"])
            .lines()
            .nth(1),
        Some("2")
    );
}

#[test]
fn v06_seq2_lost_work_json_recalls_own_version_and_closes_cleanly() {
    let lab = Lab::new("v06-seq2-lost-json");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 2, "v1-f");
    lab.quiet(&w, &["publish"]);
    lab.write(&w, "g.txt", "g1\nv2-g\ng3\n");
    let pub2 = lab.quiet(&w, &["publish"]);
    assert_eq!(pub2["status"]["version"]["seq"], 2, "{pub2}");
    assert_eq!(
        lab.request(json!({
            "op": "enqueue",
            "change": pub2["status"]["change"]["id"],
            "version": pub2["published"],
        }))
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["revert", &l1]);
    lab.quiet(&repo, &["queue", "run"]);

    let gitdir = std::path::PathBuf::from(lab.git(&w, &["rev-parse", "--absolute-git-dir"]));
    fs::write(gitdir.join("aigit-work.json"), "{corrupt").unwrap();
    lab.quiet(&w, &["hold", "turn", "--release"]);

    let pc = lab.quiet(&w, &["publish", "--catch-up"]);
    assert!(pc["published"].is_null(), "{pc}");
    assert_eq!(lab.line(&w, "f.txt", 2), "2");
    assert_eq!(lab.read(&w, "g.txt"), "g\n");
    let open = lab.request(json!({"op":"changes","open":true})).json;
    assert_eq!(open["changes"], json!([]), "no orphan open change: {open}");
    let sync = lab.quiet(&w, &["sync"]);
    assert!(sync["published"].is_null(), "{sync}");
    assert_eq!(lab.read(&w, "g.txt"), "g\n");
}

#[test]
fn v11_v12_before_publish_settles_pending_follow_and_allows_step2_dirty() {
    // V11: missed L1 followed on Step 1; Step 2 (peer disjoint edit on f.txt) blocked by own dirty f.txt
    // -> publish --catch-up succeeds on first call once all own landings are followed.
    let lab = Lab::new("v11-step2-dirty");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 2, "w1-L1");
    let pub1 = lab.quiet(&w, &["publish"]);
    assert_eq!(
        lab.request(json!({
            "op": "enqueue",
            "change": pub1["status"]["change"]["id"],
            "version": pub1["published"],
        }))
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["sync"]);
    lab.set_line(&peer, "f.txt", 9, "peer-P1");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.set_line(&w, "f.txt", 5, "w1-new-edit");
    lab.quiet(&w, &["hold", "turn", "--release"]);
    let pc = lab.run(
        &w,
        &["publish", "--catch-up"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        pc.code, 0,
        "Step 2 peer edit must not block publish: {}",
        pc.out
    );
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), l1);
    assert!(pc.json["missed_landing"].is_null(), "{}", pc.out);

    // V12: interrupted following at L1 with L2 still unfollowed -> publish --catch-up settles L1 and follows L2.
    let lab2 = Lab::new("v12-stale-base");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w2");
    lab2.quiet(&w2, &["hold", "turn"]);
    lab2.set_line(&w2, "f.txt", 2, "L1");
    let p1 = lab2.quiet(&w2, &["publish"]);
    assert_eq!(
        lab2.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab2.quiet(&repo2, &["queue", "run"]);
    lab2.write(&w2, "g.txt", "L2\n");
    let p2 = lab2.quiet(&w2, &["publish"]);
    assert_eq!(
        lab2.request(
            json!({"op":"enqueue","change":p2["status"]["change"]["id"],"version":p2["published"]})
        )
        .code,
        0
    );
    lab2.quiet(&repo2, &["queue", "run"]);
    let l2 = lab2.main();
    let fc = lab2.root.join("ok-fc.sh");
    write_exec(&fc, "#!/bin/sh\ncat >/dev/null\nexit 0\n");
    lab2.git(&repo2, &["config", "extensions.worktreeConfig", "true"]);
    let fc_line = format!("'{}'", fc.display());
    lab2.git(
        &w2,
        &["config", "--worktree", "aigit.followCommand", &fc_line],
    );
    lab2.quiet(&w2, &["hold", "turn", "--release"]);
    let crash = lab2.run(
        &w2,
        &["publish", "--catch-up"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "follow_ran")],
        None,
    );
    assert_eq!(crash.code, 86);
    let ok = lab2.quiet(&w2, &["publish", "--catch-up"]);
    assert!(ok["missed_landing"].is_null(), "{ok}");
    assert_eq!(lab2.git(&w2, &["rev-parse", "HEAD"]), l2);
}

#[test]
fn v13_sync_step1_advance_then_step2_conflict_publishes_new_base() {
    let lab = Lab::new("v13-sync-idempotent");
    let repo = lab.repo();
    let w = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.quiet(&w, &["hold", "turn"]);
    lab.set_line(&w, "f.txt", 2, "w1-L1");
    let p1 = lab.quiet(&w, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["revert", &l1]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.set_line(&w, "f.txt", 2, "w1-conflict-v2");
    lab.quiet(&w, &["hold", "turn", "--release"]);

    let s1 = lab.run(&w, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(s1.code, 1, "{}", s1.out);
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), l1);
    let st1 = lab.quiet(&w, &["status"]);
    assert_eq!(st1["status"]["version"]["base"], l1, "{st1}");
    assert_eq!(
        st1["status"]["conflicts"][0]["paths"],
        json!(["f.txt"]),
        "{st1}"
    );
    let versions_after_s1 = st1["status"]["versions"].clone();

    let s2 = lab.run(&w, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(s2.code, 1, "{}", s2.out);
    let st2 = lab.quiet(&w, &["status"]);
    assert_eq!(
        st2["status"]["versions"], versions_after_s1,
        "second sync must be idempotent"
    );
}

#[test]
fn w01_intake_second_parent_skips_unrelated_first_parent_landing() {
    let lab = Lab::new("w01-intake-second-parent");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.quiet(&repo, &["hold", "t", "--for", "60"]);
    lab.set_line(&repo, "f.txt", 2, "L1");
    let p1 = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.quiet(&peer, &["revert", &l1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    // Merge commit C1 on main checkout (g.txt = G1-IMPORTANT) ingested as second parent of M_intake.
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["checkout", "-qb", "feat", &m0]);
    lab.write(&repo, "g.txt", "G1-IMPORTANT\n");
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(&repo, &["commit", "-qm", "feat G1"]);
    lab.git(&repo, &["checkout", "-q", "main"]);
    lab.git(&repo, &["merge", "--no-ff", "-qm", "merge C1", "feat"]);
    let c1 = lab.git(&repo, &["rev-parse", "HEAD"]);

    // Intake runs via status; FollowSteps(base=C1, main=M_intake) must skip L1 (not descending from C1).
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert!(st["missed_landing"].is_null(), "{st}");
    lab.quiet(&repo, &["hold", "t", "--release"]);
    lab.quiet(&repo, &["sync"]);
    assert_eq!(lab.read(&repo, "g.txt"), "G1-IMPORTANT\n");
    let head = lab.git(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        lab.git_code(&repo, &["merge-base", "--is-ancestor", &c1, &head])
            .0,
        0
    );
    lab.quiet(&repo, &["land", "-m", "land after sync", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:g.txt"]),
        "G1-IMPORTANT"
    );
}

#[test]
fn w10_post_commit_refining_own_landing_merges_cleanly() {
    let lab = Lab::new("w10-post-commit-refine");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.quiet(&repo, &["hold", "t", "--for", "60"]);
    lab.set_line(&repo, "f.txt", 2, "L1");
    let p1 = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&peer, &["sync"]);
    lab.write(&peer, "g.txt", "peer-p1\n");
    lab.quiet(&peer, &["land", "-m", "P1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    lab.set_line(&repo, "f.txt", 2, "L1-refined");
    lab.git(&repo, &["add", "f.txt"]);
    let (rc, out) = lab.git_code(&repo, &["commit", "-m", "refine L1"]);
    assert_eq!(rc, 0, "{out}");
    lab.quiet(&repo, &["hold", "t", "--release"]);
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_ne!(st["mirror"]["state"], "conflict", "{st}");
    assert_eq!(lab.line(&repo, "f.txt", 2), "L1-refined");
    assert_eq!(lab.read(&repo, "g.txt"), "peer-p1\n");
}

#[test]
fn w24_post_commit_with_missed_landing_preserves_staged_edits() {
    let lab = Lab::new("w24-post-commit-staged");
    let repo = lab.repo();
    lab.write(&repo, "h.txt", "h1\nh2\nh3\nh4\nh5\nh6\nh7\nh8\nh9\nh10\n");
    lab.git(&repo, &["add", "h.txt"]);
    lab.git(&repo, &["commit", "-qm", "add h"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    let peer = lab.connect("peer");
    lab.quiet(&repo, &["hold", "t", "--for", "60"]);
    lab.set_line(&repo, "f.txt", 2, "L1");
    let p1 = lab.quiet(&repo, &["publish"]);
    assert_eq!(
        lab.request(
            json!({"op":"enqueue","change":p1["status"]["change"]["id"],"version":p1["published"]})
        )
        .code,
        0
    );
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&peer, &["sync"]);
    lab.set_line(&peer, "h.txt", 1, "P1-h1");
    lab.quiet(&peer, &["land", "-m", "P1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    lab.set_line(&repo, "h.txt", 10, "STAGED-h10");
    lab.git(&repo, &["add", "h.txt"]);
    lab.set_line(&repo, "h.txt", 9, "WT-h9");
    lab.write(&repo, "g.txt", "only-g\n");
    lab.git(&repo, &["commit", "g.txt", "-m", "only g"]);

    let staged = lab.git(&repo, &["show", ":h.txt"]);
    assert!(staged.contains("STAGED-h10"), "{staged}");
    let disk = lab.read(&repo, "h.txt");
    assert!(!disk.contains("P1-h1"), "{disk}");
    assert!(
        disk.contains("WT-h9") && disk.contains("STAGED-h10"),
        "{disk}"
    );
}

#[test]
fn w27_follow_steps_skips_rev_list_when_all_own_landings_followed() {
    let lab = Lab::new("w27-no-rev-list");
    let repo = lab.repo();
    lab.no_follow();
    let w1 = lab.connect("w1");
    let peer = lab.connect("peer");
    lab.set_line(&w1, "f.txt", 2, "w1-L1");
    lab.quiet(&w1, &["land", "-m", "L1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&w1, &["sync"]);
    lab.quiet(&peer, &["sync"]);
    lab.write(&peer, "p.txt", "peer\n");
    lab.quiet(&peer, &["land", "-m", "P1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    let trace = lab.root.join("trace-w27");
    fs::create_dir_all(&trace).unwrap();
    let r = lab.run(
        &w1,
        &["status", "--no-plugins"],
        &[
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let rev_lists = fs::read_dir(&trace)
        .unwrap()
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .flat_map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|ev| {
                    ev["event"] == "start"
                        && ev["argv"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("rev-list")))
                })
        })
        .count();
    assert_eq!(
        rev_lists, 0,
        "rev-list should not run when all own landings are already followed"
    );
}
