//! Regression tests for Req 2 (`status`/`dirs --status` reverted report) and Req 5
//! (change lifecycle, binding, and closing): F16, F17, F18, F28, F30, F31, F32, F40–F44, F47, F48, F52.
use crate::common::{Lab, landed};
use crate::{open_detached_for_dir, show};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

// Req 2: `aigit status --json` and `aigit dirs --status --json` expose `reverted`
// with exact `crossed` and `content` (`unchanged` / `modified` / `removed`), plus `base`.
#[test]
fn req2_status_and_dirs_report_reverted_crossed_and_content_states() {
    let lab = Lab::new("req2-report");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "jia-l1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1 = lab.main();

    // Revert with follow disabled -> `crossed: false`.
    lab.no_follow();
    assert!(landed(
        &lab.quiet(&repo, &["revert", &l1, "-m", "检查失败"])
    ));
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();

    let st0 = lab.quiet(&w1, &["status"]);
    let rev0 = st0["reverted"].as_array().expect("reverted array");
    assert_eq!(rev0.len(), 1, "{st0}");
    assert_eq!(rev0[0]["landing"], l1.as_str());
    assert_eq!(rev0[0]["revert_commit"], r1.as_str());
    assert_eq!(rev0[0]["change"], c1.as_str());
    assert_eq!(rev0[0]["files"], json!(["f.txt"]));
    assert_eq!(rev0[0]["crossed"], false);
    assert_eq!(rev0[0]["content"], "unchanged");

    // Sync -> `crossed: true`, `content: "unchanged"`.
    let st1 = lab.quiet(&w1, &["sync"]);
    let rev1 = st1["reverted"].as_array().unwrap();
    assert_eq!(rev1.len(), 1, "{st1}");
    assert_eq!(rev1[0]["crossed"], true);
    assert_eq!(rev1[0]["content"], "unchanged");
    assert_eq!(rev1[0]["reason"], "检查失败");

    // Editing another line in f.txt (line 8) keeps reverted hunk unchanged!
    lab.set_line(&w1, "f.txt", 8, "other-line-edit");
    let st_other = lab.quiet(&w1, &["status"]);
    assert_eq!(
        st_other["reverted"][0]["content"], "unchanged",
        "{st_other}"
    );

    // `aigit dirs --status --json` matches `status` and includes `base`.
    let dirs = lab.quiet(&repo, &["dirs", "--status"]);
    let entry = dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with("/w1")))
        .expect("w1 in dirs");
    assert_eq!(entry["base"], r1.as_str(), "{entry}");
    assert_eq!(entry["reverted"][0]["landing"], l1.as_str(), "{entry}");
    assert_eq!(entry["reverted"][0]["crossed"], true, "{entry}");
    assert_eq!(entry["reverted"][0]["content"], "unchanged", "{entry}");

    // Editing the reverted line itself -> `content: "modified"`.
    lab.set_line(&w1, "f.txt", 2, "jia-fixed");
    let st2 = lab.quiet(&w1, &["status"]);
    assert_eq!(st2["reverted"][0]["content"], "modified", "{st2}");

    // Reverting line 2 back to main ("2") -> `content: "removed"`.
    lab.set_line(&w1, "f.txt", 2, "2");
    let st3 = lab.quiet(&w1, &["status"]);
    assert_eq!(st3["reverted"][0]["content"], "removed", "{st3}");
}

// F16: when `w1` has an in-flight change `c2` and `spread` crosses `R1` (reverting `c1`),
// `spread` MUST publish a fresh version of `c2` on `R1` containing BOTH `c1` and `c2`
// BEFORE closing `c1`, so `c2` has zero false main conflict AND `w2` editing `c1`'s file
// immediately detects peer conflict with `c2`!
#[test]
fn f16_spread_crossing_revert_publishes_version_for_peer_visibility() {
    let lab = Lab::new("f16-spread-publish");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "jia-v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // Start in-flight change c2 in w1 on g.txt (based on L1).
    lab.set_line(&w1, "g.txt", 1, "jia-c2-g");
    lab.ok(&w1, &["publish"]);
    let c2 = lab.change(&w1);
    assert_ne!(c1, c2);

    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    let r1 = lab.main();

    // Without running `publish` or `sync` manually in w1:
    // - c1 is closed ONLY after c2 published v2 on R1 containing f.txt + g.txt;
    // - c2 has ZERO false main conflicts;
    // - w2 editing f.txt line 2 detects peer conflict with c2!
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    let c2_show = show(&lab, &c2);
    assert_eq!(c2_show["dir"]["attached"], true, "{c2_show}");
    assert_eq!(
        c2_show["version"]["base"],
        r1.as_str(),
        "F16: spread must publish c2 v2 on R1 before closing c1: {c2_show}"
    );
    let st1 = lab.ok(&w1, &["status"]);
    assert!(
        st1["status"]["conflicts"].as_array().unwrap().is_empty(),
        "F16: no false main conflict after spread: {st1}"
    );

    lab.set_line(&w2, "f.txt", 2, "yi-edit");
    let pub2 = lab.ok(&w2, &["publish"]);
    let conflicts = pub2["status"]["conflicts"].as_array().unwrap();
    assert!(
        conflicts.iter().any(|c| c["with"] == c2.as_str()),
        "F16: w2 must see peer conflict with c2 on reverted f.txt: {pub2}"
    );
}

// F17: an uncrossed directory on an older base M0 (before L1) must NOT close reopened c1!
#[test]
fn f17_uncrossed_dir_on_older_base_does_not_close_reopened_change() {
    let lab = Lab::new("f17-old-base");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let m0 = lab.main();

    lab.set_line(&w1, "f.txt", 2, "jia-v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // Disable follow, reset w1 back to M0 (simulating an old base that never crossed L1/R1).
    lab.no_follow();
    lab.git(&w1, &["reset", "--hard", &m0]);
    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    lab.quiet(&repo, &["queue", "run"]);

    // w1 makes a new unrelated change c2 on M0 and publishes (still uncrossed!).
    lab.write(&w1, "g.txt", "g-on-m0\n");
    let p = lab.quiet(&w1, &["publish"]);
    assert_eq!(p["ok"], true, "{p}");
    assert_eq!(
        show(&lab, &c1)["change"]["state"],
        "open",
        "F17: uncrossed dir on M0 must NOT close reopened c1"
    );
    assert_eq!(p["reverted"][0]["crossed"], false, "{p}");
}

// F18: when `c1` is absorbed while `c2` crosses R1, closing `c1` must ONLY happen after
// `c2` publishes on R1, and if `c1` gained a live landing it must NOT be closed.
#[test]
fn f18_absorbed_old_change_closed_only_after_publish_and_skipped_if_relanded() {
    let lab = Lab::new("f18-close-guard");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "jia-c1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // w1 starts c2 on g.txt, then L1 is reverted while follow is off.
    lab.no_follow();
    lab.write(&w1, "g.txt", "jia-c2\n");
    lab.quiet(&w1, &["publish"]);
    let c2 = lab.change(&w1);
    assert_ne!(c1, c2);

    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    lab.quiet(&repo, &["queue", "run"]);

    // Before crossing R1, c1 stays open!
    assert_eq!(show(&lab, &c1)["change"]["state"], "open");

    // Sync crosses R1: c2 publishes on R1 FIRST (carrying both f.txt and g.txt), THEN c1 closes.
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c2.as_str(), "{synced}");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    assert_eq!(lab.line(&w1, "f.txt", 2), "jia-c1");
    assert_eq!(lab.read(&w1, "g.txt"), "jia-c2\n");
    // Absorbed revert of c1 MUST still be reported in `status` so agent knows f.txt was reverted!
    assert_eq!(synced["reverted"].as_array().unwrap().len(), 1, "{synced}");
    assert_eq!(synced["reverted"][0]["change"], c1.as_str(), "{synced}");
    assert_eq!(synced["reverted"][0]["content"], "unchanged", "{synced}");
}

// F28: stacked revert `L3` then `L1` for same workdir w1 -> c3 (latest) stays bound and its
// latest version on R1 lands cleanly via kernel enqueue without conflict!
#[test]
fn f28_consecutive_reverts_of_same_dir_reland_cleanly_without_conflict() {
    let lab = Lab::new("f28-consec");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.set_line(&w1, "f.txt", 2, "v3");
    let c3 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    assert!(landed(&lab.ok(&repo, &["revert", &c3])));
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();
    let r1 = lab.main();

    assert_eq!(lab.line(&w1, "f.txt", 2), "v3");
    let c3_show = show(&lab, &c3);
    assert_eq!(
        c3_show["version"]["base"],
        r1.as_str(),
        "F28: spread must publish c3 on R1 so c3 has no stale base or false conflict: {c3_show}"
    );
    let latest_v = c3_show["version"]["commit"].as_str().unwrap().to_string();
    let enq = lab.request(json!({"op": "enqueue", "change": c3, "version": latest_v}));
    assert_eq!(enq.json["ok"], true, "{}", enq.out);
    lab.settle();
    assert_eq!(lab.line(&repo, "f.txt", 2), "v3");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
}

// F30: (a) `aigit abandon` before crossing R1 closes reopened c1;
// (b) manually removing reverted content from files lets `sync` close c1 as empty.
#[test]
fn f30_abandon_before_crossing_and_manual_removal_close_reopened_change() {
    // Part (a): abandon before crossing.
    {
        let lab = Lab::new("f30-abandon");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-v1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.no_follow();
        assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
        lab.quiet(&repo, &["queue", "run"]);

        let ab = lab.quiet(&w1, &["abandon"]);
        assert_eq!(ab["ok"], true, "{ab}");
        assert_eq!(
            show(&lab, &c1)["change"]["state"],
            "closed",
            "F30a: abandon before crossing must close reopened c1"
        );
    }

    // Part (b): manually removing reverted content after crossing closes c1.
    {
        let lab = Lab::new("f30-remove");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-v1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        assert!(landed(&lab.ok(&repo, &["revert", &c1])));
        lab.settle();
        assert_eq!(show(&lab, &c1)["change"]["state"], "open");

        // Remove reverted content manually -> matches main -> `sync` closes c1!
        lab.set_line(&w1, "f.txt", 2, "2");
        let synced = lab.ok(&w1, &["sync"]);
        assert_eq!(synced["ok"], true, "{synced}");
        assert_eq!(
            show(&lab, &c1)["change"]["state"],
            "closed",
            "F30b: removing reverted content must allow closing c1"
        );
        assert_eq!(synced["closed"], "empty", "{synced}");
        assert!(
            synced["reverted"].as_array().unwrap().is_empty(),
            "{synced}"
        );
        assert!(lab.ok(&w1, &["status"])["status"].is_null());
    }
}

// F31 + F32 + F52:
// (a) `aigit close` during an unresolved merge must NOT close reopened c1;
// (b) deleting `aigit-work.json` when c1 is detached (`attached == false`) is recovered by read-only `status`.
#[test]
fn f31_f32_f52_close_during_merge_and_readonly_status_recover_detached() {
    // Part (a): F32 — `aigit close` while merging+unresolved must not close c1.
    {
        let lab = Lab::new("f32-close-merging");
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");

        lab.set_line(&w1, "f.txt", 2, "jia-l1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.no_follow();
        lab.write(&w1, "g.txt", "w1-g\n");
        lab.quiet(&w1, &["publish"]);
        let c2 = lab.change(&w1);
        lab.write(&w2, "g.txt", "w2-g\n");
        assert!(landed(&lab.quiet(&w2, &["land"])));
        lab.quiet(&repo, &["queue", "run"]);
        assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
        lab.quiet(&repo, &["queue", "run"]);

        // Start a conflicting merge in w1 -> leaves `merging` + `unresolved`!
        let m = lab.quiet(&w1, &["merge"]);
        assert!(
            m["unresolved"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == "g.txt"),
            "{m}"
        );

        // Close c2 while merge is still unresolved -> c1 MUST stay open!
        let _ = lab.run(&w1, &["close", &c2], &[], None);
        assert_eq!(
            show(&lab, &c1)["change"]["state"],
            "open",
            "F32: closing c2 while unresolved merge is active must NOT close c1"
        );
    }

    // Part (b): F52 — lost `aigit-work.json` with `attached == false` recovered by read-only `status`.
    {
        let lab = Lab::new("f52-lost-state");
        let repo = lab.repo();
        let w1 = lab.connect("w1");

        lab.set_line(&w1, "f.txt", 2, "jia-l1");
        let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.settle();

        lab.no_follow();
        assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
        lab.quiet(&repo, &["queue", "run"]);
        let r1 = lab.main();
        // Force w1 HEAD to R1 while keeping f.txt dirty and c1 detached (`attached == false`).
        lab.git(&w1, &["reset", "--soft", &r1]);
        lab.set_line(&w1, "f.txt", 2, "jia-l1");
        let gitdir = PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
        let work_json = gitdir.join("aigit-work.json");
        let _ = fs::remove_file(&work_json);
        assert_eq!(show(&lab, &c1)["dir"]["attached"], false);

        // Read-only `status` must recover c1 WITHOUT writing `aigit-work.json`!
        let st = lab.quiet(&w1, &["status"]);
        assert_eq!(st["status"]["change"]["id"], c1.as_str(), "{st}");
        assert!(
            !work_json.exists(),
            "read-only status must not create aigit-work.json"
        );
    }
}

// F40 + F42 + F44 + F47 + F48:
// - F40: ancestry ordering picks newest reverted landing even in same second;
// - F42: `next_title` preserved when rebinding reverted change;
// - F44: `revert` after deleting workdir closes reopened change as `gone`;
// - F47: CLI suppresses self-dir peer conflict when old change is still queued;
// F42 + F48: `next_title` preserved across revert rebind AND uncrossed revert shown after `last_landed` consumed.
#[test]
fn f42_f48_next_title_preserved_and_uncrossed_revert_shown() {
    let lab = Lab::new("f42-f48");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "jia-l1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    lab.ok(&w1, &["sync"]);
    lab.ok(&w1, &["new", "keep-my-title"]);

    lab.no_follow();
    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    lab.quiet(&repo, &["queue", "run"]);

    let text = lab.text(&w1, &["status"]);
    assert!(
        text.contains("被撤回了"),
        "F48: status must still mention uncrossed revert after last_landed cleared:\n{text}"
    );

    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    let gitdir = PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
    let state_raw = fs::read_to_string(gitdir.join("aigit-work.json")).unwrap();
    assert!(
        state_raw.contains("keep-my-title"),
        "F42: next_title must be preserved across revert rebind: {state_raw}"
    );
}

// F44: deleting workdir before `aigit revert` immediately closes reopened change.
#[test]
fn f44_delete_workdir_before_revert_immediately_closes_reopened() {
    let lab = Lab::new("f44-gone");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "jia-gone");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    fs::remove_dir_all(&w1).unwrap();
    lab.git(&repo, &["worktree", "prune"]);
    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    assert_eq!(
        show(&lab, &c1)["change"]["state"],
        "closed",
        "F44: revert after deleting workdir must immediately close reopened change"
    );
}

// F47: CLI status suppresses self-dir peer conflict when old change is queued.
#[test]
fn f47_cli_status_suppresses_self_dir_peer_conflict() {
    let lab = Lab::new("f47-self-conflict");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "v1");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.no_follow();
    assert!(landed(&lab.quiet(&repo, &["revert", &c1])));
    lab.quiet(&repo, &["queue", "run"]);

    lab.set_line(&w1, "f.txt", 5, "v2");
    lab.quiet(&w1, &["publish"]);
    let c2 = lab.change(&w1);
    assert_ne!(c1, c2);
    let hook_dir = lab.data().join("hooks");
    fs::create_dir_all(&hook_dir).unwrap();
    let hook = hook_dir.join("pre-land");
    fs::write(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"pending\",\"reason\":\"hold\"}'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let v1 = show(&lab, &c1)["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = lab.request(json!({"op": "enqueue", "change": c1, "version": v1}));
    lab.quiet(&w1, &["sync"]);

    let text = lab.text(&w1, &["status"]);
    assert!(
        !text.contains("和 w1 的改动冲突"),
        "F47: CLI status must not report self-dir conflict:\n{text}"
    );
}

// F40 + F41: ancestry ordering selects newer landing & externally relanded before catch-up leaves no ghost change.
#[test]
fn f40_f41_ancestry_order_and_no_ghost_empty_change() {
    let lab = Lab::new("f40-f41");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "first");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1 = lab.main();

    lab.set_line(&w1, "g.txt", 1, "second");
    let c2 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.no_follow();
    assert!(landed(&lab.quiet(&repo, &["revert", &c2])));
    lab.quiet(&repo, &["queue", "run"]);
    assert!(landed(&lab.quiet(&repo, &["revert", &l1])));
    lab.quiet(&repo, &["queue", "run"]);

    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(
        synced["status"]["change"]["id"],
        c2.as_str(),
        "F40: newer landing c2 must be selected by git ancestry: {synced}"
    );
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    assert!(open_detached_for_dir(&lab, &w1).is_empty());
}
