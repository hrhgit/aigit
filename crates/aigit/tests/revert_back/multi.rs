//! Multi-landing, rollback (`--to`), main checkout, read-only status, and
//! normal follow after rollback.
use crate::common::{Lab, landed};
use crate::show;
use std::fs;
use std::path::PathBuf;

// Case 7: 3 stacked landings (L1, unrelated L2, L3 on L1) -> L1 names only L3,
// reverting L3 then L1 preserves L2 in all directories.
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

    for dir in [&w1, &w2, &w3] {
        assert_eq!(lab.line(dir, "f.txt", 2), "2");
        assert_eq!(lab.read(dir, "other.txt"), "yi-unrelated\n");
        assert!(lab.quiet(dir, &["status"])["status"].is_null());
    }
}

// Case 8: before crossing revert, `aigit status` says landing was reverted (never "已落地")
// and remains strictly read-only; sync then brings in the revert.
#[test]
fn pre_catchup_status_remembers_reverted_last_landing() {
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

    // Disable follow before reverting so w1 is still based on the original landing.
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
    assert!(text.contains("的落地已撤回"), "{text}");
    assert!(!text.contains("已落地"), "{text}");
    assert_eq!(
        fs::read(&work_json).unwrap(),
        before_bytes,
        "status must stay strictly read-only"
    );

    lab.quiet(&w1, &["sync"]);
    assert_eq!(lab.line(&w1, "f.txt", 2), "2");
    assert!(lab.quiet(&w1, &["status"])["status"].is_null());
}

// Case 9: `aigit revert --to` reverting 3 directories' landings + stacked landings from one dir.
#[test]
fn case9_revert_to_restores_all_directories() {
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

    for dir in [&w1, &w2, &w3, &w4] {
        assert_eq!(lab.read(dir, "jia.txt"), "jia-init\n");
        assert_eq!(lab.read(dir, "yi.txt"), "yi-init\n");
        assert_eq!(lab.read(dir, "bing.txt"), "bing-init\n");
        assert!(lab.quiet(dir, &["status"])["status"].is_null());
    }
    for id in [&c1a, &c1b, &c2, &c3] {
        assert_eq!(show(&lab, id)["change"]["close_reason"], "reverted");
    }
}
