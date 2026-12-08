//! Remembered merges follow the merge rules: a merge driver put in or taken
//! out takes effect at once, not when a side next records a version
//! (docs/core/merge.md).
mod common;

use common::Lab;

// 装上合并驱动、拿掉合并驱动，已经算出的冲突马上按新的规则重算。
#[test]
fn a_merge_driver_takes_effect_at_once() {
    let lab = Lab::new("merge-rules");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    assert_eq!(seen["status"]["conflicts"].as_array().unwrap().len(), 1);
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        // Without the library the rules are read at the next merge only.
        return;
    }

    // A driver that keeps both sides, for every file.
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "merge.both.driver",
            "git merge-file --union %A %O %B",
        ],
    );
    lab.git(&repo, &["config", "merge.default", "both"]);
    let calm = lab.ok(&w2, &["sync"]);
    assert!(
        calm["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{calm}"
    );
    assert_eq!(lab.count("conflict_cleared", None), 2);

    // Taken out again: the conflict is back.
    lab.git(&repo, &["config", "--unset", "merge.default"]);
    let back = lab.ok(&w2, &["sync"]);
    assert_eq!(
        back["status"]["conflicts"].as_array().unwrap().len(),
        1,
        "{back}"
    );
    assert_eq!(lab.count("conflict_found", None), 4);
}
