//! Multi-landing, rollback (`--to`), main checkout, read-only status, and
//! base-adjustment conflict fallback tests (cases 7-9 + edge cases).
use crate::common::{Lab, landed};
use crate::{has_conflict_markers, open_detached_for_dir, show};
use std::fs;
use std::path::PathBuf;

// Case 7: 3 stacked landings (L1, unrelated L2, L3 on L1) -> L1 names only L3,
// reverting L3 then L1 preserves L2 and keeps each origin's content.
#[test]
fn case7_stacked_three_landings_revert_order_and_unrelated_kept() {
    let lab = Lab::new("rb-case7");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    lab.set_line(&w1, "f.txt", 2, "jia-v1");
    lab.ok(&w1, &["publish", "--title", "L1-jia"]);
    let c1 = lab.change(&w1);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.write(&w2, "other.txt", "yi-unrelated\n");
    lab.ok(&w2, &["publish", "--title", "L2-yi"]);
    let c2 = lab.change(&w2);
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();

    lab.set_line(&w3, "f.txt", 2, "bing-v3");
    lab.ok(&w3, &["publish", "--title", "L3-bing"]);
    let c3 = lab.change(&w3);
    assert!(landed(&lab.ok(&w3, &["land"])));
    lab.settle();
    let l3 = lab.main();

    // Reverting L1 directly is blocked ONLY by L3 (not unrelated L2).
    let blocked = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(blocked.code, 0, "{}", blocked.out);
    let list = blocked.json["data"]["blocking"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{}", blocked.out);
    assert_eq!(list[0]["commit"], l3.as_str());
    assert_eq!(list[0]["change"], c3.as_str());

    // Revert L3, settle, then revert L1, settle.
    assert!(landed(&lab.ok(&repo, &["revert", &c3])));
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &c1])));
    lab.settle();

    // Main reverted f.txt line 2 to "2", kept L2's other.txt.
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    assert_eq!(lab.read(&repo, "other.txt"), "yi-unrelated\n");
    assert_eq!(show(&lab, &c2)["change"]["state"], "closed");

    // w1 kept jia-v1 + L2's other.txt; w3 kept bing-v3 + L2's other.txt; w2 matches main.
    assert_eq!(lab.line(&w1, "f.txt", 2), "jia-v1");
    assert_eq!(lab.read(&w1, "other.txt"), "yi-unrelated\n");
    assert_eq!(
        lab.ok(&w1, &["status"])["status"]["change"]["id"],
        c1.as_str()
    );

    assert_eq!(lab.line(&w3, "f.txt", 2), "bing-v3");
    assert_eq!(lab.read(&w3, "other.txt"), "yi-unrelated\n");
    assert_eq!(
        lab.ok(&w3, &["status"])["status"]["change"]["id"],
        c3.as_str()
    );

    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(lab.read(&w2, "other.txt"), "yi-unrelated\n");
    assert!(lab.ok(&w2, &["status"])["status"].is_null());
}

// Case 8: before crossing revert, `aigit status` says landing was reverted (never "已落地")
// and remains strictly read-only; after `sync`, content stays and change rebinds.
#[test]
fn case8_pre_catchup_status_readonly_and_sync_rebinds() {
    let lab = Lab::new("rb-case8");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "jia-v1");
    lab.ok(&w1, &["publish", "--title", "my work"]);
    let c1 = lab.change(&w1);
    lab.quiet(&w1, &["land", "--no-wait"]);
    // Settle in follow mode so spread closes c1 and records `last_landed`.
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");

    // Disable follow before reverting so w1 has NOT crossed the revert commit yet.
    lab.no_follow();
    lab.quiet(&repo, &["revert", &c1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let rev_commit = lab.main();

    let gitdir = PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
    let work_json = gitdir.join("aigit-work.json");
    let before_bytes = fs::read(&work_json).unwrap();

    // `status` JSON carries `last_landed.reverted`; text uses the new wording, never "已落地".
    let st = lab.quiet(&w1, &["status"]);
    assert!(st["status"].is_null(), "{st}");
    assert_eq!(st["last_landed"]["reverted"], rev_commit.as_str(), "{st}");
    let text = lab.text(&w1, &["status"]);
    assert!(
        text.contains("的落地被撤回了。这个目录跟上主干以后，那份内容留在这里，算没落地的修改。"),
        "{text}"
    );
    assert!(!text.contains("已落地"), "{text}");
    assert_eq!(
        fs::read(&work_json).unwrap(),
        before_bytes,
        "status must stay strictly read-only"
    );

    // After `sync`, w1 crosses rev_commit, keeps jia-v1, and rebinds to c1.
    let synced = lab.quiet(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["id"], c1.as_str(), "{synced}");
    assert_eq!(lab.line(&w1, "f.txt", 2), "jia-v1");
    let after_text = lab.text(&w1, &["status"]);
    assert!(
        after_text.contains("已撤回，可以接着改或者 aigit abandon"),
        "{after_text}"
    );
    assert!(open_detached_for_dir(&lab, &w1).is_empty());
}

// Case 9: `aigit revert --to` reverting 3 directories' landings + stacked landings from one dir.
#[test]
fn case9_revert_to_keeps_each_dirs_own_content_only() {
    let lab = Lab::new("rb-case9");
    let repo = lab.repo();
    lab.write(&repo, "jia.txt", "jia-init\n");
    lab.write(&repo, "yi.txt", "yi-init\n");
    lab.write(&repo, "bing.txt", "bing-init\n");
    lab.git(&repo, &["add", "jia.txt", "yi.txt", "bing.txt"]);
    lab.git(&repo, &["commit", "-m", "seed files"]);
    lab.ok(&repo, &["status"]);
    let seed = lab.main();

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");
    let w4 = lab.connect("w4");

    // w1 lands twice on jia.txt (stacked landings from the same dir!).
    lab.write(&w1, "jia.txt", "jia-step1\n");
    let c1a = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    lab.write(&w1, "jia.txt", "jia-step2\n");
    let c1b = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.write(&w2, "yi.txt", "yi-new\n");
    let c2 = lab.ok(&w2, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.write(&w3, "bing.txt", "bing-new\n");
    let c3 = lab.ok(&w3, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    // Single rollback commit reverts c3, c2, c1b, c1a back to seed.
    assert!(landed(&lab.ok(&repo, &["revert", "--to", &seed])));
    lab.settle();

    assert_eq!(lab.read(&repo, "jia.txt"), "jia-init\n");
    assert_eq!(lab.read(&repo, "yi.txt"), "yi-init\n");
    assert_eq!(lab.read(&repo, "bing.txt"), "bing-init\n");

    // w1 keeps ONLY jia-step2 (peeling c1b then c1a cleanly); yi & bing reverted to init.
    // F40 + F54: c1b (newer by git ancestry) must win deterministically, c1a closes as `closed`,
    // HEAD reaches main, and zero detached open changes remain.
    let main_now = lab.main();
    assert_eq!(lab.read(&w1, "jia.txt"), "jia-step2\n");
    assert_eq!(lab.read(&w1, "yi.txt"), "yi-init\n");
    assert_eq!(lab.read(&w1, "bing.txt"), "bing-init\n");
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), main_now);
    let w1_st = lab.ok(&w1, &["status"]);
    assert_eq!(w1_st["status"]["change"]["id"], c1b.as_str(), "{w1_st}");
    assert_eq!(show(&lab, &c1a)["change"]["state"], "closed");
    assert_eq!(show(&lab, &c1a)["change"]["close_reason"], "closed");
    assert!(open_detached_for_dir(&lab, &w1).is_empty());

    // w2 keeps ONLY yi-new.
    assert_eq!(lab.read(&w2, "jia.txt"), "jia-init\n");
    assert_eq!(lab.read(&w2, "yi.txt"), "yi-new\n");
    assert_eq!(lab.read(&w2, "bing.txt"), "bing-init\n");
    assert_eq!(lab.git(&w2, &["rev-parse", "HEAD"]), main_now);
    assert_eq!(
        lab.ok(&w2, &["status"])["status"]["change"]["id"],
        c2.as_str()
    );

    // w3 keeps ONLY bing-new.
    assert_eq!(lab.read(&w3, "jia.txt"), "jia-init\n");
    assert_eq!(lab.read(&w3, "yi.txt"), "yi-init\n");
    assert_eq!(lab.read(&w3, "bing.txt"), "bing-new\n");
    assert_eq!(lab.git(&w3, &["rev-parse", "HEAD"]), main_now);
    assert_eq!(
        lab.ok(&w3, &["status"])["status"]["change"]["id"],
        c3.as_str()
    );

    // w4 (unrelated) reverted all 3 and has no active change.
    assert_eq!(lab.read(&w4, "jia.txt"), "jia-init\n");
    assert_eq!(lab.read(&w4, "yi.txt"), "yi-init\n");
    assert_eq!(lab.read(&w4, "bing.txt"), "bing-init\n");
    assert_eq!(lab.git(&w4, &["rev-parse", "HEAD"]), main_now);
    assert!(lab.ok(&w4, &["status"])["status"].is_null());
}

// Main checkout's own landing reverted -> takes 3-way catch-up path, keeps its content.
#[test]
fn main_checkout_own_landing_reverted_keeps_content() {
    let lab = Lab::new("rb-main-checkout");
    let repo = lab.repo();
    let w2 = lab.connect("w2");

    lab.set_line(&repo, "f.txt", 2, "from-main-checkout");
    let c1 = lab.ok(&repo, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert!(lab.ok(&repo, &["status"])["status"].is_null());

    // Revert c1 from w2 (or repo): main checkout must keep its own reverted content!
    assert!(landed(&lab.ok(&w2, &["revert", &c1])));
    lab.settle();

    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&repo, "f.txt", 2), "from-main-checkout");
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert_eq!(
        lab.ok(&repo, &["status"])["status"]["change"]["id"],
        c1.as_str()
    );
    let text = lab.text(&repo, &["status"]);
    assert!(
        text.contains("已撤回，可以接着改或者 aigit abandon"),
        "{text}"
    );
}

// Base-adjustment conflict (Req 4, F15/F25/F26/F53): w1 at L2 jumps straight over
// R2+R1 where peeling L1 against L2 conflicts -> treats as a normal main conflict
// (does NOT wipe content, does NOT record sticky `catch_up_error`), and `aigit merge`
// writes clean conflict markers using the adjusted base.
#[test]
fn base_adjust_conflict_surfaces_as_normal_main_conflict() {
    let lab = Lab::new("rb-base-conflict");
    lab.no_follow();
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.set_line(&w1, "f.txt", 2, "v1");
    let c1 = lab.quiet(&w1, &["land", "--no-wait"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.quiet(&repo, &["queue", "run"]);
    let l1 = lab.main();

    lab.quiet(&w2, &["sync"]);
    lab.set_line(&w2, "f.txt", 2, "v2");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let l2 = lab.main();

    // w1 catches up to L2 (so w1's base is L2 with line 2 = "v2", having L1 as ancestor).
    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), l2);
    assert_eq!(lab.line(&w1, "f.txt", 2), "v2");

    // Main reverts L2 then reverts L1 while w1 hasn't synced yet.
    lab.quiet(&repo, &["revert", &l2, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&repo, &["revert", &l1, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let r1 = lab.main();
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");

    // `status` shows normal main conflict on f.txt with NO sticky `catch_up_error`.
    let st = lab.quiet(&w1, &["status"]);
    assert!(st["catch_up_error"].is_null(), "{st}");
    assert_eq!(st["pending"], serde_json::json!(["f.txt"]), "{st}");
    let st_text = lab.text(&w1, &["status"]);
    assert!(
        st_text.contains("主干有新内容和这里的修改冲突，没有并入：f.txt")
            && st_text.contains("运行 aigit merge 把冲突写进文件来解"),
        "{st_text}"
    );

    // `sync` stays at L2 without corrupting files and reports pending conflict on f.txt.
    let synced = lab.run(&w1, &["sync"], &[], None);
    assert_eq!(synced.code, 1, "{}", synced.out);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), l2);
    assert_eq!(
        synced.json["pending"],
        serde_json::json!(["f.txt"]),
        "{}",
        synced.out
    );
    assert!(synced.json["catch_up_error"].is_null(), "{}", synced.out);
    assert_eq!(lab.line(&w1, "f.txt", 2), "v2");

    // `aigit merge` writes conflict markers on f.txt; resolving and syncing reaches R1 & rebinds c1.
    let merged = lab.quiet(&w1, &["merge"]);
    assert_eq!(
        merged["unresolved"],
        serde_json::json!(["f.txt"]),
        "{merged}"
    );
    let content = lab.read(&w1, "f.txt");
    assert!(has_conflict_markers(&content), "{content}");
    lab.set_line(&w1, "f.txt", 2, "v1-resolved");
    let done = lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), r1);
    assert_eq!(done["status"]["change"]["id"], c1.as_str(), "{done}");
    assert!(done["catch_up_error"].is_null(), "{done}");
    assert_eq!(show(&lab, &c1)["dir"]["attached"], true);
}
