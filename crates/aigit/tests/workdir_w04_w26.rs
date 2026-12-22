//! Default-level tests for W04, W06, W11, W12, W13, W14, W15, and W26.
mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

#[test]
fn w04_lost_work_json_with_multiple_own_versions_does_not_resurrect_or_block() {
    // Variant A: v1 landed & reverted, v2 discarded after catch-up, work.json lost -> closes cleanly.
    let lab = Lab::new("w04-var-a");
    let repo = lab.repo();
    lab.write(&repo, "g.txt", "g0\n");
    lab.git(&repo, &["add", "g.txt"]);
    lab.git(&repo, &["commit", "-qm", "add g"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    let gd1 = gitdir(&lab, &w1);

    lab.quiet(&w1, &["hold", "t", "--for", "60"]);
    lab.set_line(&w1, "f.txt", 2, "v1-f");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&w1, &["land", "-m", "L1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    lab.write(&w1, "g.txt", "v2-discarded\n");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&peer, &["revert", &l1, "-m", "undo L1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&w1, &["hold", "t", "--release"]);
    lab.quiet(&w1, &["sync"]);
    lab.write(&w1, "g.txt", "g0\n");
    fs::remove_file(gd1.join("aigit-work.json")).unwrap();

    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.read(&w1, "g.txt"), "g0\n");
    assert_eq!(synced["closed"], "empty", "{synced}");

    // Variant B: unlanded v1 + v2, lost work.json -> discarding v2 does not resurrect it,
    // and editing v2 to v3 publishes/syncs cleanly without false conflict.
    for edit_v3 in [false, true] {
        let lab_b = Lab::new(if edit_v3 {
            "w04-var-b-edit"
        } else {
            "w04-var-b-discard"
        });
        let repo_b = lab_b.repo();
        lab_b.write(&repo_b, "g.txt", "g0\n");
        lab_b.git(&repo_b, &["add", "g.txt"]);
        lab_b.git(&repo_b, &["commit", "-qm", "add g"]);
        lab_b.quiet(&repo_b, &["status", "--no-plugins"]);
        let w = lab_b.connect("w1");
        let gd = gitdir(&lab_b, &w);
        lab_b.set_line(&w, "f.txt", 2, "v1-f");
        lab_b.quiet(&w, &["publish"]);
        lab_b.write(&w, "g.txt", "v2-g\n");
        lab_b.quiet(&w, &["publish"]);
        fs::remove_file(gd.join("aigit-work.json")).unwrap();
        if edit_v3 {
            lab_b.write(&w, "g.txt", "v3-edited\n");
            let pub3 = lab_b.quiet(&w, &["publish"]);
            assert!(pub3["published"].is_string(), "{pub3}");
            let s3 = lab_b.quiet(&w, &["sync"]);
            assert_eq!(s3["pending"], json!([]), "{s3}");
            assert_eq!(lab_b.read(&w, "g.txt"), "v3-edited\n");
        } else {
            lab_b.write(&w, "g.txt", "g0\n");
            let s = lab_b.quiet(&w, &["sync"]);
            assert_eq!(s["pending"], json!([]), "{s}");
            assert_eq!(lab_b.read(&w, "g.txt"), "g0\n");
        }
    }

    // Variant C: v1 + v2 landed & reverted while still at M0, lost work.json, disjoint edit follows cleanly.
    let lab_c = Lab::new("w04-var-c");
    let repo_c = lab_c.repo();
    lab_c.no_follow();
    let (wc, peerc) = (lab_c.connect("w1"), lab_c.connect("peer"));
    let gdc = gitdir(&lab_c, &wc);
    lab_c.set_line(&wc, "f.txt", 2, "v1-f");
    lab_c.quiet(&wc, &["publish"]);
    lab_c.set_line(&wc, "f.txt", 2, "v2-reverted");
    lab_c.quiet(&wc, &["land", "-m", "L1", "--no-wait"]);
    lab_c.quiet(&repo_c, &["queue", "run"]);
    let l1c = lab_c.main();
    lab_c.quiet(&peerc, &["revert", &l1c, "-m", "undo L1", "--no-wait"]);
    lab_c.quiet(&repo_c, &["queue", "run"]);
    let r1c = lab_c.main();
    fs::remove_file(gdc.join("aigit-work.json")).unwrap();
    lab_c.set_line(&wc, "f.txt", 5, "user-line5");
    let sc = lab_c.quiet(&wc, &["sync"]);
    assert_eq!(sc["base"], r1c.as_str(), "{sc}");
    assert_eq!(lab_c.line(&wc, "f.txt", 2), "2");
    assert_eq!(lab_c.line(&wc, "f.txt", 5), "user-line5");
}

#[cfg(unix)]
#[test]
fn w06_non_text_conflicts_refuse_sync_until_resolved() {
    let lab = Lab::new("w06-non-text-conflicts");
    let repo = lab.repo();
    std::os::unix::fs::symlink("target-base", repo.join("link")).unwrap();
    fs::create_dir(repo.join("fd")).unwrap();
    lab.write(&repo, "fd/b.txt", "b0\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-qm", "special base"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);

    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.no_follow();

    fs::remove_file(peer.join("link")).unwrap();
    std::os::unix::fs::symlink("target-peer", peer.join("link")).unwrap();
    fs::remove_dir_all(peer.join("fd")).unwrap();
    lab.write(&peer, "fd", "peer-file-fd\n");
    lab.quiet(&peer, &["land", "-m", "peer special", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    fs::remove_file(w1.join("link")).unwrap();
    std::os::unix::fs::symlink("target-user", w1.join("link")).unwrap();
    lab.write(&w1, "fd/b.txt", "user-modified-b\n");
    let merged = lab.quiet(&w1, &["merge"]);
    let unresolved = merged["unresolved"].as_array().unwrap();
    assert!(
        unresolved.iter().any(|p| p == "link")
            && unresolved
                .iter()
                .any(|p| p.as_str().is_some_and(|s| s.starts_with("fd~"))),
        "expected symlink + fd sidecar unresolved: {merged}"
    );

    // Running sync without resolving must refuse with error "unresolved".
    let blocked = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(blocked.code, 1, "{}", blocked.out);
    assert_eq!(blocked.json["error"], "unresolved", "{}", blocked.out);

    // Resolving both sidecar and symlink lets sync finish cleanly.
    for p in unresolved {
        if let Some(s) = p.as_str()
            && s.starts_with("fd~")
        {
            fs::remove_file(w1.join(s)).unwrap();
        }
    }
    fs::remove_file(w1.join("link")).unwrap();
    std::os::unix::fs::symlink("target-resolved", w1.join("link")).unwrap();
    let ok = lab.quiet(&w1, &["sync"]);
    assert_eq!(ok["unresolved"], json!([]), "{ok}");
    assert_eq!(
        fs::read_link(w1.join("link")).unwrap(),
        PathBuf::from("target-resolved")
    );
}

#[test]
fn w11_w12_w13_branch_note_queue_autoland_and_intake_close_changes() {
    // W11: Step 1 blocked by ignored file records trunk R1 (not intermediate L1) in branch_note.
    let lab = Lab::new("w11-branch-note");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "ign.txt\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-qm", "gitignore"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    lab.quiet(&repo, &["connect", "."]);
    let peer = lab.connect("peer");

    lab.quiet(&repo, &["hold", "t", "--for", "60"]);
    lab.set_line(&repo, "f.txt", 2, "own-L1");
    lab.quiet(&repo, &["land", "-m", "L1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();
    // Peer lands an ignored-in-way file ign.txt in M2, then reverts L1 in R1.
    lab.write(&peer, "ign.txt", "tracked-now\n");
    lab.git(&peer, &["add", "-f", "ign.txt"]);
    lab.quiet(&peer, &["land", "-m", "add ign", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&peer, &["revert", &l1, "-m", "undo L1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();

    // Put untracked ignored file in main checkout and release hold + align.
    lab.write(&repo, "ign.txt", "local-ignored\n");
    lab.quiet(&repo, &["hold", "t", "--release"]);
    // Also place MERGE_HEAD to block step 1 (L1) inside check_worktree_ready.
    let head_sha = lab.git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join(".git/MERGE_HEAD"), format!("{head_sha}\n")).unwrap();
    lab.quiet(&repo, &["queue", "run"]);
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["mirror"]["state"], "blocked", "{st}");
    assert_eq!(st["main"], r1.as_str(), "{st}");
    fs::remove_file(repo.join(".git/MERGE_HEAD")).unwrap();

    // W12: `op: "queue"` auto-landing a queued revert invalidates close_gone cache so `queue ls` closes detached C1.
    let lab2 = Lab::new("w12-queue-autoland");
    let repo2 = lab2.repo();
    let (w1, peer2) = (lab2.connect("w1"), lab2.connect("peer"));
    lab2.set_line(&w1, "f.txt", 2, "w1-L1");
    let land1 = lab2.quiet(&w1, &["land", "-m", "L1"]);
    let c1 = land1["entry"]["change"].as_str().unwrap().to_string();
    let l1_sha = lab2.main();
    // Detach w1 by letting it close via sync, then enqueue revert without running queue.
    lab2.quiet(&w1, &["sync"]);
    lab2.quiet(&peer2, &["revert", &l1_sha, "-m", "undo L1", "--no-wait"]);
    // Now `queue ls` runs op:"queue" which auto-lands the revert and must close reopened detached C1.
    lab2.quiet(&repo2, &["queue", "ls"]);
    let shown = lab2.quiet(&repo2, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "reverted", "{shown}");

    // W13: Main checkout commits directly, intake advances trunk to HEAD -> attached change closes cleanly.
    let lab3 = Lab::new("w13-intake-close");
    let repo3 = lab3.repo();
    lab3.quiet(&repo3, &["connect", "."]);
    lab3.set_line(&repo3, "f.txt", 2, "committed-directly");
    let pub3 = lab3.quiet(&repo3, &["publish"]);
    let c3 = pub3["status"]["change"]["id"].as_str().unwrap().to_string();
    lab3.git(&repo3, &["add", "f.txt"]);
    lab3.git(&repo3, &["commit", "-qm", "direct main commit"]);
    lab3.quiet(&repo3, &["queue", "run"]);
    let shown3 = lab3.quiet(&repo3, &["show", &c3]);
    assert_eq!(shown3["change"]["state"], "closed", "{shown3}");
}

#[test]
fn w14_w26_dir_id_discovery_and_duplicate_attached() {
    // W14 + W26: pre-publish corrupt work.json still listed by dirs and followed by spread.
    let lab = Lab::new("w14-w26-dir-id");
    let repo = lab.repo();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    let gd1 = gitdir(&lab, &w1);
    assert!(gd1.join("aigit-dir-id").is_file());
    fs::write(gd1.join("aigit-work.json"), "{broken json").unwrap();
    let _ = lab.quiet(&w1, &["status", "--no-plugins"]);
    // X22: `status` leaves corrupt `aigit-work.json` un-renamed; the next
    // writing command (`queue run` / `spread`) renames it to `.bad` and follows.
    assert!(gd1.join("aigit-work.json").exists());
    assert!(!gd1.join("aigit-work.json.bad").exists());
    let dirs = lab.quiet(&repo, &["dirs"]);
    let listed: Vec<&str> = dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["dir"].as_str())
        .collect();
    assert!(
        listed.iter().any(|p| p.ends_with("w1")),
        "w1 must stay in dirs via aigit-dir-id: {dirs}"
    );
    lab.set_line(&peer, "f.txt", 2, "peer-m1");
    lab.quiet(&peer, &["land", "-m", "M1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert!(gd1.join("aigit-work.json.bad").exists());
    let m1 = lab.main();
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), m1);

    // W26: two open attached changes for same dir_id -> close_gone keeps newest and closes older as replaced.
    let lab2 = Lab::new("w26-dup-attached");
    let repo2 = lab2.repo();
    let w2 = lab2.connect("w2");
    let gd2 = gitdir(&lab2, &w2);
    lab2.set_line(&w2, "f.txt", 2, "first");
    let p1 = lab2.quiet(&w2, &["publish"]);
    let c1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let base = p1["base"].as_str().unwrap().to_string();
    let did = fs::read_to_string(gd2.join("aigit-dir-id"))
        .unwrap()
        .trim()
        .to_string();
    let c2 = "22222222222222222222222222222222";
    let tree = lab2.git(&w2, &["rev-parse", "HEAD^{tree}"]);
    let v2_msg = format!("second\n\nAigit-Change: {c2}\n");
    let v2 = lab2.git(&repo2, &["commit-tree", &tree, "-p", &base, "-m", &v2_msg]);
    let machine = p1["machine"].as_str().unwrap().to_string();
    let common_gitdir = repo2.join(".git").canonicalize().unwrap();
    let rel_gd = gd2
        .strip_prefix(common_gitdir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let r = lab2.request(json!({
        "op": "publish",
        "change": c2,
        "commit": v2,
        "dir": {"machine": machine, "path": w2.to_string_lossy(), "git_dir": rel_gd, "id": did},
    }));
    assert_eq!(r.code, 0, "{}", r.out);
    lab2.set_line(&w2, "f.txt", 3, "third");
    let p3 = lab2.quiet(&w2, &["publish"]);
    assert_eq!(p3["status"]["change"]["id"], c2, "{p3}");
    let open = lab2.request(json!({"op": "changes", "open": true, "on_disk": true}));
    let open_ids: Vec<&str> = open.json["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(open_ids, vec![c2], "{:?}", open.json);
    assert_eq!(
        lab2.quiet(&repo2, &["show", &c1])["change"]["close_reason"],
        "replaced"
    );
}

#[test]
fn w15_rollback_trailer_trim_and_missing_target_tolerance() {
    // W15: Aigit-Rollback trailer with extra spaces trims cleanly; missing target commit skips row without failing status.
    let lab3 = Lab::new("w15-rollback-tolerance");
    let repo3 = lab3.repo();
    let w3 = lab3.connect("w3");
    let m0 = lab3.main();
    lab3.set_line(&w3, "f.txt", 2, "w3-L1");
    lab3.quiet(&w3, &["land", "-m", "L1"]);
    let l1 = lab3.main();
    let t0 = lab3.git(&repo3, &["rev-parse", &format!("{m0}^{{tree}}")]);
    // Extra space after `Aigit-Rollback:`
    let msg_sp = format!(
        "退回到 {}：init\n\nAigit-Revert: {l1}\nAigit-Rollback:   {m0}  \n",
        &m0[..12]
    );
    let rev_sp = lab3.git(&repo3, &["commit-tree", &t0, "-p", &l1, "-m", &msg_sp]);
    lab3.git(&repo3, &["update-ref", "refs/aigit/main", &rev_sp]);
    let st_sp = lab3.quiet(&w3, &["status", "--no-plugins"]);
    assert_eq!(st_sp["reverted"].as_array().unwrap().len(), 1, "{st_sp}");
    assert_eq!(st_sp["reverted"][0]["default_reason"], true, "{st_sp}");
    assert_eq!(st_sp["reverted_skipped"], 0, "{st_sp}");

    // Missing target commit in Aigit-Rollback trailer
    let msg_bad = format!(
        "rollback missing\n\nAigit-Revert: {l1}\nAigit-Rollback: 0000000000000000000000000000000000000001\n"
    );
    let rev_bad = lab3.git(&repo3, &["commit-tree", &t0, "-p", &l1, "-m", &msg_bad]);
    lab3.git(&repo3, &["update-ref", "refs/aigit/main", &rev_bad]);
    let st_bad = lab3.quiet(&w3, &["status", "--no-plugins"]);
    assert_eq!(st_bad["reverted_skipped"], 1, "{st_bad}");
    assert_eq!(st_bad["reverted"], json!([]), "{st_bad}");
    let txt_bad = lab3.text(&w3, &["status", "--no-plugins"]);
    assert!(txt_bad.contains("找不到，已跳过"), "{txt_bad}");
    let dirs_bad = lab3.quiet(&repo3, &["dirs", "--status"]);
    assert!(dirs_bad["dirs"].is_array(), "{dirs_bad}");
}
