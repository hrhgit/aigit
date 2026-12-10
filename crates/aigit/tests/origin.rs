//! Where a change was published from: `show` says it, after the change is
//! closed too, and says when that directory is gone.
mod common;

use common::{Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn same_dir(a: &Value, b: &Path) -> bool {
    let a = a
        .as_str()
        .map(Path::new)
        .and_then(|p| fs::canonicalize(p).ok());
    a.is_some() && a == fs::canonicalize(b).ok()
}

/// The change the newest landing on main came from.
fn landed_change(lab: &Lab) -> String {
    let msg = lab.git(&lab.repo(), &["log", "-1", "--format=%B", "aigit/main"]);
    let line = msg.lines().find_map(|l| l.strip_prefix("Aigit-Change: "));
    line.expect("a landing names its change").trim().to_string()
}

// 145. 一步 `land`（之前没 publish 过）之后改动关了，`show` 照样给出它是从哪个工作目录交上来的、
// 目录还在；目录删掉后说目录没了。
#[test]
fn show_gives_the_directory_of_a_closed_change() {
    let lab = Lab::new("origin");
    let w1 = lab.connect("w1");
    lab.write(&w1, "f.txt", "one\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let change = landed_change(&lab);

    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    let dir = &shown["dir"];
    assert!(same_dir(&dir["path"], &w1), "{shown}");
    assert_eq!(dir["gone"], false, "{shown}");
    assert!(
        dir["machine"].as_str().is_some_and(|m| !m.is_empty()),
        "{shown}"
    );
    assert!(
        dir["git_dir"].is_string() && dir["id"].is_string(),
        "{shown}"
    );

    // The kernel's own answer says the same.
    let asked = lab.request(json!({"op": "changes", "ids": [change], "with": ["dir"]}));
    assert_eq!(
        asked.json["changes"][0]["dir"], shown["dir"],
        "{}",
        asked.out
    );

    // A second change from the same directory has its own record; the first keeps its.
    lab.write(&w1, "g.txt", "two\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let second = landed_change(&lab);
    assert_ne!(second, change);
    let shown2 = lab.ok(&lab.repo(), &["show", &second]);
    assert!(same_dir(&shown2["dir"]["path"], &w1), "{shown2}");

    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["dir"]["gone"], true, "{shown}");
}

// 145. 目录被直接删掉（git 还没 prune）也算没了。
#[test]
fn a_directory_deleted_by_hand_is_gone() {
    let lab = Lab::new("origin-rm");
    let w1 = lab.connect("w1");
    lab.write(&w1, "f.txt", "one\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let change = landed_change(&lab);
    fs::remove_dir_all(&w1).unwrap();
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["dir"]["gone"], true, "{shown}");
}

// 145. 别处来的版本没说目录：`dir` 是 null；说了别的机器的目录：照记，在不在这里说不了（null）。
// `dir` 不是对象时拒绝。
#[test]
fn a_version_sent_without_a_directory_has_none() {
    let lab = Lab::new("origin-request");
    let main = lab.main();
    let tree = lab.git(&lab.repo(), &["rev-parse", "aigit/main^{tree}"]);
    let change = "0123456789abcdef0123456789abcdef";
    let message = format!("from afar\n\nAigit-Change: {change}\n");
    let commit = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", &main, "-m", &message],
    );
    let bad = json!({"op": "publish", "change": change, "commit": commit, "dir": "w1"});
    let r = lab.request(bad);
    assert_eq!(
        (r.code, &r.json["error"]),
        (1, &json!("usage")),
        "{}",
        r.out
    );

    let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(r.code, 0, "{}", r.out);
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["dir"], Value::Null, "{shown}");

    let far =
        json!({"machine": "elsewhere", "path": "/far/w1", "git_dir": "worktrees/w1", "id": "x"});
    let again = json!({"op": "publish", "change": change, "commit": commit, "dir": far});
    assert_eq!(lab.request(again).code, 0);
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["dir"]["path"], "/far/w1", "{shown}");
    assert_eq!(shown["dir"]["machine"], "elsewhere", "{shown}");
    assert_eq!(shown["dir"]["gone"], Value::Null, "{shown}");
}
