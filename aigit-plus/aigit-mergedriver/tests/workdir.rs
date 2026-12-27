//! 工作目录这一边：agent 自己跑 `aigit merge`、`aigit sync`（或 `git merge aigit/main`）把主干并进来，
//! 用的是同一个驱动（配置在 git 的公共目录里，各个工作目录共用）。

mod common;
use common::Lab;

const BASE: &str = "a\nb\n";

/// a 在同一处插一行并落地；b 在同一处插了另一行，提交了，还没跟上主干。
fn setup(lab: &Lab) -> std::path::PathBuf {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "f.txt", "a\nfrom a\nb\n");
    lab.write(&b, "f.txt", "a\nfrom b\nb\n");
    lab.git(&b, &["commit", "-q", "-am", "b"]);
    lab.land(&a);
    b
}

#[test]
fn git_merge_in_a_workdir_conflicts_without_the_driver() {
    let lab = Lab::new("git-merge-plain", "f.txt", BASE);
    let b = setup(&lab);
    let r = lab.git_try(&b, &["merge", "--no-edit", "aigit/main"]);
    assert_ne!(r.code, 0, "{} {}", r.out, r.err);
    assert!(lab.read(&b, "f.txt").contains("<<<<<<<"));
    lab.git(&b, &["merge", "--abort"]);
}

#[test]
fn git_merge_in_a_workdir_uses_the_driver() {
    let lab = Lab::new("git-merge", "f.txt", BASE);
    lab.install();
    let b = setup(&lab);
    lab.git(&b, &["merge", "--no-edit", "aigit/main"]);
    // 合进来的主干在前，和落地时的顺序一样。
    assert_eq!(lab.read(&b, "f.txt"), "a\nfrom a\nfrom b\nb\n");
    lab.land(&b);
    assert_eq!(lab.on_main("f.txt"), "a\nfrom a\nfrom b\nb");
}

#[test]
fn sync_brings_main_in_through_the_driver() {
    let lab = Lab::new("sync", "f.txt", BASE);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "f.txt", "a\nfrom a\nb\n");
    lab.publish(&b, "f.txt", "a\nfrom b\nb\n");
    lab.land(&a);
    let r = lab.aigit(&b, &["--json", "sync"]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(lab.read(&b, "f.txt"), "a\nfrom a\nfrom b\nb\n", "{r}");
}

#[test]
fn conflict_markers_keep_the_solved_hunks() {
    // 一个文件里一处两边都只插入、一处两边改了同一行：解掉前一处，后一处留着标记交给作者。
    let lab = Lab::new("markers", "f.txt", "a\nb\nc\nd\n");
    lab.install();
    let b = {
        let a = lab.connect("a");
        let b = lab.connect("b");
        lab.publish(&a, "f.txt", "a\nfrom a\nb\nc\nD from a\n");
        lab.publish(&b, "f.txt", "a\nfrom b\nb\nc\nD from b\n");
        lab.land(&a);
        b
    };
    let r = lab.run(&b, &["--json", "merge"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        r.json["unresolved"],
        serde_json::json!(["f.txt"]),
        "{}",
        r.out
    );
    let text = lab.read(&b, "f.txt");
    assert!(
        text.starts_with("a\nfrom a\nfrom b\nb\nc\n<<<<<<< "),
        "{text} {}",
        r.out
    );
    assert_eq!(text.matches("<<<<<<<").count(), 1, "{text}");
    assert!(text.contains("D from a"), "{text}");
    assert!(text.contains("D from b"), "{text}");
}

/// 后台服务给的 PATH 很短，里面没有 aigit 的目录：合并照样用得上装在 aigit 旁边的驱动。
#[cfg(unix)]
#[test]
fn a_short_path_still_finds_the_driver_beside_aigit() {
    let lab = Lab::new("short-path", "f.txt", BASE);
    lab.install();
    let b = setup(&lab);
    let short = [("PATH", "/usr/local/bin:/usr/bin:/bin")];
    let r = lab.aigit_plain(&b, &["--json", "sync"], &short, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.read(&b, "f.txt"), "a\nfrom a\nfrom b\nb\n");
}
