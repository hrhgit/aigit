//! Regression tests for Req 8 (`aigit revert` blocking list & `queue wait`):
//! F14 (blocking topologies), F33 (honest wording), F34 (exclude reverted blockers),
//! F35 (plain external commits listed separately), F45 (change title & `--no-wait` + `queue wait`).
use crate::common::{Lab, landed};
use serde_json::json;
use std::fs;

// F33 + F34 + F45:
// - F33: wording says "后来改过同一个文件的" (not claiming they depend on target);
// - F34: already-reverted later landing (even with zero-diff/net-zero revert) is excluded via kernel;
// - F45 / ux4 4.4: `blocking[].title` uses landing commit subject (falling back to kernel change title when empty), and `--no-wait` + `queue wait` includes `blocking`/`detail`.
#[test]
fn f33_f34_f45_revert_blocking_list_and_queue_wait() {
    let lab = Lab::new("f33-f34-f45");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    lab.set_line(&w1, "f.txt", 2, "l1-val");
    lab.ok(&w1, &["publish", "--title", "change-one-title"]);
    let c1 = lab.change(&w1);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.set_line(&w2, "f.txt", 8, "l2-temp");
    let c2 = lab.ok(&w2, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    assert!(landed(&lab.ok(&repo, &["revert", &c2])));
    lab.settle();

    lab.set_line(&w3, "f.txt", 2, "l3-val");
    lab.ok(&w3, &["publish", "--title", "real-change-title"]);
    let c3 = lab.change(&w3);
    assert!(landed(&lab.ok(&w3, &["land", "-m", "custom-land-subject"])));
    lab.settle();
    let l3 = lab.main();

    let blocked = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(blocked.code, 0, "{}", blocked.out);
    let list = blocked.json["data"]["blocking"].as_array().unwrap();
    assert_eq!(
        list.len(),
        1,
        "F34: reverted L2 must be excluded: {}",
        blocked.out
    );
    assert_eq!(list[0]["commit"], l3.as_str());
    assert_eq!(list[0]["change"], c3.as_str());
    assert_eq!(
        list[0]["title"], "custom-land-subject",
        "blocking title must use landing commit subject: {}",
        blocked.out
    );
    let detail = blocked.json["data"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("后来改过同一个文件的"),
        "F33: honest wording required:\n{detail}"
    );

    let enq = lab.ok(&repo, &["revert", &c1, "--no-wait"]);
    let entry_id = enq["entry"]["entry"].as_i64().unwrap().to_string();
    let waited = lab.run(&repo, &["queue", "wait", &entry_id], &[], None);
    assert_ne!(waited.code, 0, "{}", waited.out);
    let wait_list = waited.json["data"]["blocking"]
        .as_array()
        .expect("F45: queue wait must include blocking list");
    assert_eq!(wait_list.len(), 1, "{}", waited.out);
    assert_eq!(wait_list[0]["commit"], l3.as_str());
    assert_eq!(wait_list[0]["title"], "custom-land-subject");
    assert!(
        waited.json["data"]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("后来改过同一个文件的")),
        "{}",
        waited.out
    );
}

// F35: plain external git commit on main is listed in `blocking_commits`, NOT called a landing.
#[test]
fn r22_f35_plain_external_commit_listed_separately() {
    let lab = Lab::new("f35-plain-commit");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "l1-val");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();

    lab.set_line(&repo, "f.txt", 2, "plain-external-edit");
    lab.git(&repo, &["add", "f.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "plain external commit"]);
    let plain = lab.git(&repo, &["rev-parse", "HEAD"]);
    let adv = lab.request(json!({"op": "advance", "commit": plain}));
    assert_eq!(adv.json["ok"], true, "{}", adv.out);

    let blocked = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(blocked.code, 0, "{}", blocked.out);
    assert_eq!(
        blocked.json["message"],
        "撤回请求被拒：这些文件和当前主干冲突。主干没动"
    );
    let landings = blocked.json["data"]["blocking"].as_array().unwrap();
    assert!(
        landings.is_empty(),
        "F35: plain commit must not be listed as a landing: {}",
        blocked.out
    );
    let plain_list = blocked.json["data"]["blocking_commits"]
        .as_array()
        .expect("F35: plain commits must be listed in blocking_commits");
    assert_eq!(plain_list.len(), 1, "{}", blocked.out);
    assert_eq!(plain_list[0]["commit"], plain.as_str());
    assert_eq!(plain_list[0]["title"], "plain external commit");
    let detail = blocked.json["data"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("普通提交"),
        "F35: detail must distinguish plain commit:\n{detail}"
    );
}

// F14 blocking topologies: a blocking landing on the second parent of a merge advance
// must STILL appear in `blocking` (not missed by `--first-parent`).
#[test]
fn f14_blocking_landing_on_side_parent_of_merge_is_listed() {
    let lab = Lab::new("f14-block-side");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 lands L1 on f.txt line 2.
    lab.set_line(&w1, "f.txt", 2, "l1-val");
    let c1 = lab.ok(&w1, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l1 = lab.main();

    // w2 lands L2 overwriting f.txt line 2 -> L2 is on refs/aigit/main.
    lab.set_line(&w2, "f.txt", 2, "l2-blocker");
    let c2 = lab.ok(&w2, &["land"])["entry"]["change"]
        .as_str()
        .unwrap()
        .to_string();
    lab.settle();
    let l2 = lab.main();

    // Build A1 (child of L1 editing g.txt) and merge M(p1=A1, p2=L2) so L2 is on second parent!
    let w3 = lab.connect("w3");
    lab.git(&w3, &["checkout", "--detach", &l1]);
    lab.write(&w3, "g.txt", "side-g\n");
    lab.git(&w3, &["add", "g.txt"]);
    lab.git(&w3, &["commit", "-q", "-m", "A1 on first parent"]);
    let a1 = lab.git(&w3, &["rev-parse", "HEAD"]);
    let f_l2 = lab.git(&repo, &["show", &format!("{l2}:f.txt")]);
    lab.write(&w3, "f.txt", &format!("{f_l2}\n"));
    lab.git(&w3, &["add", "f.txt"]);
    let m_tree = lab.git(&w3, &["write-tree"]);
    let m = lab.git(
        &repo,
        &[
            "commit-tree",
            &m_tree,
            "-p",
            &a1,
            "-p",
            &l2,
            "-m",
            "merge L2 on p2",
        ],
    );
    let adv = lab.request(json!({"op": "advance", "commit": m, "shared": true}));
    assert_eq!(adv.json["ok"], true, "{}", adv.out);

    // Reverting L1 must conflict and list L2 even though L2 is on M's second parent!
    let blocked = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(blocked.code, 0, "{}", blocked.out);
    let list = blocked.json["data"]["blocking"].as_array().unwrap();
    assert!(
        list.iter()
            .any(|b| b["commit"] == l2.as_str() && b["change"] == c2.as_str()),
        "F14: side-parent blocking landing L2 must be listed: {}",
        blocked.out
    );
    let _ = fs::metadata(&repo);
}

#[test]
fn r17_rejection_lists_descendants_including_remote_landings() {
    let lab = Lab::new("r17-list");
    let repo = lab.repo();
    let w = lab.connect("w");
    let start = lab.main();
    lab.set_line(&w, "f.txt", 2, "ours");
    let entry = lab.quiet(&w, &["land"])["entry"].clone();
    let landing = lab.main();
    lab.set_line(&w, "f.txt", 2, "remote");
    lab.git(&w, &["add", "f.txt"]);
    let tree = lab.git(&w, &["write-tree"]);
    let remote = lab.git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &landing,
            "-m",
            "remote change\n\nAigit-Change: aabbccdd\nAigit-Version: 12345678",
        ],
    );
    lab.set_line(&w, "f.txt", 2, "parallel");
    lab.git(&w, &["add", "f.txt"]);
    let side_tree = lab.git(&w, &["write-tree"]);
    let parallel = lab.git(
        &repo,
        &["commit-tree", &side_tree, "-p", &start, "-m", "parallel"],
    );
    lab.set_line(&w, "f.txt", 2, "merged");
    lab.git(&w, &["add", "f.txt"]);
    let merged_tree = lab.git(&w, &["write-tree"]);
    let merged = lab.git(
        &repo,
        &[
            "commit-tree",
            &merged_tree,
            "-p",
            &parallel,
            "-p",
            &remote,
            "-m",
            "merge",
        ],
    );
    let adv = lab.request(json!({"op":"advance","commit":merged,"shared":true}));
    assert_eq!(adv.json["ok"], true, "{}", adv.out);
    let rejected = lab.run(
        &repo,
        &["revert", entry["change"].as_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(rejected.code, 1, "{}", rejected.out);
    let data = &rejected.json["data"];
    assert_eq!(
        data["blocking"],
        json!([{"commit":remote,"change":"aabbccdd","title":"remote change"}]),
        "{data}"
    );
    let plain = data["blocking_commits"].as_array().unwrap();
    assert!(plain.iter().any(|v| v["commit"] == parallel));
    assert!(plain.iter().any(|v| v["commit"] == merged));
}
