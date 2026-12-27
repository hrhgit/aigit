//! A merge driver that did nothing (its program is not there) is not taken for
//! a conflict: git's answer is checked against the merged file itself.
use super::common::{self, Lab};

fn driver(lab: &Lab, command: &str) {
    let repo = lab.repo();
    lab.git(&repo, &["config", "merge.late.driver", command]);
    lab.git(&repo, &["config", "merge.default", "late"]);
}

// 合并程序找不到：报错并说出文件，工作目录和主干都不动；程序装好以后同一次合并
// 重新算，两边的改动都在。
#[test]
fn a_missing_driver_is_an_error_and_not_a_remembered_conflict() {
    let mut lab = Lab::new("driver-missing");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let program = lab.root.join("late-driver");
    driver(&lab, &format!("'{}' %A %O %B", program.display()));
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 9, "from w2");
    lab.ok(&w2, &["publish"]);
    lab.ok(&w1, &["land"]);
    let (main, mine) = (lab.main(), lab.read(&w2, "f.txt"));
    for command in [&["merge"][..], &["sync"], &["land"]] {
        let run = lab.run(&w2, command, &[], None);
        assert_ne!(run.code, 0, "{command:?} {}", run.out);
        let said: serde_json::Value = serde_json::from_str(&run.out).unwrap();
        assert_eq!(said["error"], "merge_driver", "{command:?} {said}");
        assert_eq!(lab.read(&w2, "f.txt"), mine, "{command:?}");
        assert_eq!(lab.main(), main, "{command:?}");
    }

    common::write_exec(
        &program,
        "#!/bin/sh\nexec git merge-file \"$1\" \"$2\" \"$3\"\n",
    );
    lab.ok(&w2, &["land"]);
    assert_eq!(lab.main_line("f.txt", 2), "from w1");
    assert_eq!(lab.main_line("f.txt", 9), "from w2");
}

// 主干写了 `-merge` 的文件本来就不让驱动合：留着我方内容、报冲突，不算驱动没跑成。
#[test]
fn a_file_marked_unmergeable_still_conflicts() {
    let lab = Lab::new("driver-unset");
    driver(&lab, "git merge-file %A %O %B");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w1, ".gitattributes", "f.txt -merge\n");
    lab.ok(&w1, &["land"]);
    lab.ok(&w2, &["sync"]);
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 9, "from w2");
    lab.ok(&w1, &["land"]);
    let mine = lab.read(&w2, "f.txt");
    let run = lab.run(&w2, &["sync"], &[], None);
    let seen: serde_json::Value = serde_json::from_str(&run.out).unwrap();
    assert_eq!(common::strings(&seen["pending"]), ["f.txt"], "{seen}");
    // The words go by what is in the file: ours, and no markers.
    let words = lab.text(&w2, &["merge"]);
    assert_eq!(lab.read(&w2, "f.txt"), mine);
    assert!(words.contains("没有冲突标记"), "{words}");
    assert!(!words.contains("已把冲突标记写进文件"), "{words}");
}
