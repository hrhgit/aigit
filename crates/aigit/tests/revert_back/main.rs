//! Real CLI scenarios from docs/multi/revert-findings.md (#193–195).
mod binding;
mod blocking;
#[path = "../common/mod.rs"]
mod common;
mod multi;
mod paths;
use common::{Lab, landed};
use serde_json::{Value, json};
use std::path::Path;

fn show(lab: &Lab, change: &str) -> Value {
    lab.quiet(&lab.repo(), &["show", change])
}

fn land(lab: &Lab, dir: &Path) -> Value {
    let entry = lab.quiet(dir, &["land"])["entry"].clone();
    assert_eq!(entry["state"], "landed");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    entry
}

fn revert(lab: &Lab, entry: &Value) {
    assert!(landed(&lab.quiet(
        &lab.repo(),
        &[
            "revert",
            entry["candidate"].as_str().unwrap(),
            "-m",
            "撤回测试"
        ]
    )));
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let response = lab.request(json!({"op":"changes","open":true,"with":["dir"]}));
    assert_eq!(response.code, 0);
    assert!(
        response.json["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["dir"]["attached"] == true),
        "{}",
        response.out
    );
}

#[test]
fn case1_idle_author_follows_like_every_other_directory() {
    let lab = Lab::new("rev-idle");
    let author = lab.connect("a");
    let peer = lab.connect("b");
    lab.set_line(&author, "f.txt", 2, "landed edit");
    let entry = land(&lab, &author);
    revert(&lab, &entry);
    for dir in [&lab.repo(), &author, &peer] {
        assert_eq!(lab.line(dir, "f.txt", 2), "2");
    }
    let history = lab.git(&author, &["show", entry["candidate"].as_str().unwrap()]);
    assert!(history.contains("+landed edit"));
    let st = lab.quiet(&author, &["status"]);
    let rev = &st["reverted"][0];
    assert_eq!(rev["default_reason"], false);
    assert_eq!(st["reverted_total"], 1);
    assert_eq!(rev["landing"], entry["candidate"]);
    assert_eq!(rev["version"], entry["version"]);
    assert_eq!(rev["change"], entry["change"]);
    assert_eq!(rev["reason"], "撤回测试");
    assert_eq!(rev["revert_commit"], lab.main());
    assert_eq!(rev["files"], json!(["f.txt"]));
    assert!(!rev["title"].as_str().unwrap().is_empty());
    let dirs = lab.quiet(&author, &["dirs", "--status"]);
    let author_canonical = author.canonicalize().unwrap();
    let dir = dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["dir"]
                .as_str()
                .and_then(|path| std::path::Path::new(path).canonicalize().ok())
                .is_some_and(|path| path == author_canonical)
        })
        .unwrap();
    assert_eq!(dir["reverted"], st["reverted"]);
    assert!(dir["change"].is_null());
    assert_eq!(
        show(&lab, entry["change"].as_str().unwrap())["change"]["close_reason"],
        "reverted"
    );
    assert!(!lab.text(&author, &["status"]).contains("已落地"));
}

#[test]
fn case2_unpublished_same_line_uses_normal_conflict() {
    let lab = Lab::new("rev-conflict");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "landed");
    let e = land(&lab, &a);
    lab.set_line(&a, "f.txt", 2, "ongoing");
    revert(&lab, &e);
    let sync = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(sync.code, 1, "{}", sync.out);
    assert_eq!(sync.json["pending"], json!(["f.txt"]));
    assert_eq!(lab.line(&a, "f.txt", 2), "ongoing");
    let merge = lab.run(&a, &["merge"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(merge.json["unresolved"], json!(["f.txt"]), "{}", merge.out);
    assert!(lab.read(&a, "f.txt").contains("ongoing"));
}

#[test]
fn case3_published_same_file_preserves_independent_edit() {
    let lab = Lab::new("rev-published");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "landed");
    let e = land(&lab, &a);
    lab.set_line(&a, "f.txt", 7, "ongoing");
    lab.quiet(&a, &["publish"]);
    let id = lab.change(&a);
    revert(&lab, &e);
    let st = lab.quiet(&a, &["sync"]);
    assert_eq!(st["status"]["change"]["id"], id);
    assert_ne!(e["change"], id);
    assert_eq!(lab.line(&a, "f.txt", 2), "2");
    assert_eq!(lab.line(&a, "f.txt", 7), "ongoing");
}

#[test]
fn case4_other_file_stays_in_its_own_change() {
    let lab = Lab::new("rev-other");
    let a = lab.connect("a");
    lab.write(&a, "added", "landed");
    let e = land(&lab, &a);
    lab.write(&a, "new", "ongoing");
    lab.quiet(&a, &["publish"]);
    let id = lab.change(&a);
    revert(&lab, &e);
    assert!(!a.join("added").exists());
    assert_eq!(lab.read(&a, "new"), "ongoing");
    assert_eq!(lab.change(&a), id);
}
// Case 5: revert blocked by later landings -> error lists blocking landings newest-to-oldest.
#[test]
fn r21_case5_revert_blocked_reports_blocking_landings() {
    let lab = Lab::new("rb-case5");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish", "--title", "first landing"]);
    let c1 = lab.change(&w1);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.set_line(&w2, "f.txt", 2, "v2");
    lab.ok(&w2, &["publish", "--title", "second landing"]);
    let c2 = lab.change(&w2);
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let l2 = lab.main();

    lab.set_line(&w3, "f.txt", 2, "v3");
    lab.ok(&w3, &["publish", "--title", "third landing"]);
    let c3 = lab.change(&w3);
    assert!(landed(&lab.ok(&w3, &["land"])));
    lab.settle();
    let l3 = lab.main();

    // JSON mode checks `data.blocking` newest-to-oldest.
    let res = lab.run(&repo, &["revert", &c1], &[], None);
    assert_ne!(res.code, 0, "{} {}", res.out, res.err);
    let blocking = res.json["data"]["blocking"]
        .as_array()
        .unwrap_or_else(|| panic!("expected data.blocking: {}", res.out));
    assert_eq!(blocking.len(), 2, "{}", res.out);
    assert_eq!(blocking[0]["commit"], l3.as_str());
    assert_eq!(blocking[0]["change"], c3.as_str());
    assert_eq!(blocking[0]["title"], "third landing");
    assert_eq!(blocking[1]["commit"], l2.as_str());
    assert_eq!(blocking[1]["change"], c2.as_str());
    assert_eq!(blocking[1]["title"], "second landing");

    // Text mode prints blocking landings right after the conflict message.
    let combined = lab.text(&repo, &["revert", &c1]);
    assert!(
        combined.contains("后来改过同一个文件的落地：") && !combined.contains("先撤最上面的"),
        "{combined}"
    );
    let pos3 = combined.find(&l3[..8]).expect(&combined);
    let pos2 = combined.find(&l2[..8]).expect(&combined);
    assert!(
        pos3 < pos2,
        "newest blocking landing must appear first: {combined}"
    );
    assert!(combined.contains("third landing"), "{combined}");
    assert!(combined.contains("second landing"), "{combined}");
}

#[test]
fn case6_re_request_after_cleanup_then_explicitly_recover() {
    let lab = Lab::new("rev-again");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "landed");
    let e = land(&lab, &a);
    revert(&lab, &e);
    let r = lab.request(json!({"op":"enqueue","change":e["change"],"version":e["version"]}));
    assert_eq!(r.json["error"], "closed", "{}", r.out);
    let old = lab.git(
        &a,
        &[
            "show",
            &format!("{}:f.txt", e["candidate"].as_str().unwrap()),
        ],
    );
    lab.write(&a, "f.txt", &format!("{old}\n"));
    let again = land(&lab, &a);
    assert_ne!(again["change"], e["change"]);
    assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "landed");
}
