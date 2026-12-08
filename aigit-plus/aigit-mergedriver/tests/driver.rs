//! 驱动边界行为：干净合并的退出码、遥测日志失败等。

mod common;
use common::{DRIVER, Lab};
use std::fs;
use std::process::{Command, Stdio};

#[test]
fn clean_merge_with_39_equals_line_exits_zero() {
    let sep = "=".repeat(39);
    let base = format!("top\n{sep}\nbottom\n");
    let ours = format!("top-ours\n{sep}\nbottom\n");
    let theirs = format!("top\n{sep}\nbottom-theirs\n");
    let expected = format!("top-ours\n{sep}\nbottom-theirs\n");

    let lab = Lab::new("39-equals", "doc.txt", &base);
    lab.install();
    let repo = lab.repo();

    // 1. 直接调驱动：%L=7 时 wide=39，文件含 39 个 '=' 的行，两边无冲突修改应退出 0。
    let dir = lab.root.join("direct");
    fs::create_dir_all(&dir).unwrap();
    let (o, a, b) = (dir.join("o"), dir.join("a"), dir.join("b"));
    fs::write(&o, &base).unwrap();
    fs::write(&a, &ours).unwrap();
    fs::write(&b, &theirs).unwrap();
    let out = Command::new(DRIVER)
        .current_dir(&repo)
        .args(["driver"])
        .arg(&o)
        .arg(&a)
        .arg(&b)
        .args(["7", "doc.txt"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "干净合并必须退出 0：stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(&a).unwrap(), expected);
    assert_eq!(lab.status()["calls"], 0, "干净合并不记冲突日志");

    // 2. 经真实 git merge-tree --write-tree 也应干净合并（退出 0）。
    lab.git(&repo, &["checkout", "-q", "-b", "side-a", "main"]);
    lab.write(&repo, "doc.txt", &ours);
    lab.git(&repo, &["commit", "-q", "-am", "edit top"]);

    lab.git(&repo, &["checkout", "-q", "-b", "side-b", "main"]);
    lab.write(&repo, "doc.txt", &theirs);
    lab.git(&repo, &["commit", "-q", "-am", "edit bottom"]);

    let r = lab.git_try(&repo, &["merge-tree", "--write-tree", "side-a", "side-b"]);
    assert_eq!(r.code, 0, "git merge-tree 应干净合并：{} {}", r.out, r.err);
    let tree = r.out.lines().next().expect("tree oid").trim();
    assert_eq!(
        lab.git(&repo, &["show", &format!("{tree}:doc.txt")]),
        expected.trim_end()
    );
}
