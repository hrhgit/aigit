//! Holds on a work directory (`aigit hold`): main is not brought in while
//! one lasts (docs/core/workdir.md; docs/core/acceptance.md #181).
mod common;
use common::{Lab, landed};
use std::path::Path;

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

// 181. `aigit hold --key <k> --for <秒>` 占着一个目录：占着时主干的新内容不自动并进来，几个 key 可以
//      同时占、各放各的；`--release` 放开、到时自动放开之后照常并进来。`--list` 只看不占。
#[test]
fn a_held_directory_is_left_alone_until_let_go() {
    let lab = Lab::new("hold");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let held = lab.ok(&w2, &["hold", "--key", "bg", "--for", "600"]);
    assert_eq!(held["held"], true, "{held}");
    assert_eq!(held["holds"][0]["key"], "bg", "{held}");
    lab.ok(&w2, &["hold", "--key", "build", "--for", "600"]);

    lab.set_line(&w1, "f.txt", 2, "two");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "held: not brought in");

    lab.ok(&w2, &["hold", "--key", "bg", "--release"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["holds"].as_array().unwrap().len(), 1, "{listed}");
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start, "the other key still holds");

    // Run out: as good as let go.
    lab.ok(&w2, &["hold", "--key", "build", "--for", "0"]);
    let listed = lab.ok(&w2, &["hold", "--list"]);
    assert_eq!(listed["held"], false, "{listed}");
    lab.set_line(&w1, "f.txt", 4, "four");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main(), "brought in once let go");
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");

    let bad = lab.run(&w2, &["hold", "--key", "a/b"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}
