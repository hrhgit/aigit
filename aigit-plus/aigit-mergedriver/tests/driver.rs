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

#[test]
fn telemetry_log_write_failure_warns_and_keeps_clean_exit_code() {
    let lab = Lab::new("log-fail", "f.txt", "a\nb\n");
    lab.install();
    let repo = lab.repo();
    // 让 log.jsonl 成为目录，确定性地令 record::append 打开失败（跨平台且不依赖 chmod）。
    fs::create_dir_all(repo.join(".git/aigit/mergedriver/log.jsonl")).unwrap();

    let dir = lab.root.join("direct");
    fs::create_dir_all(&dir).unwrap();
    let run_driver = |base: &str, ours: &str, theirs: &str| {
        let (o, a, b) = (dir.join("o"), dir.join("a"), dir.join("b"));
        fs::write(&o, base).unwrap();
        fs::write(&a, ours).unwrap();
        fs::write(&b, theirs).unwrap();
        let mut path = vec![lab.bin()];
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let out = Command::new(DRIVER)
            .current_dir(&repo)
            .env("PATH", std::env::join_paths(path).unwrap())
            .args(["driver"])
            .arg(&o)
            .arg(&a)
            .arg(&b)
            .args(["7", "f.txt"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            out.status.code(),
            fs::read_to_string(&a).unwrap(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    // 1. 内置规则已干净解掉冲突：写日志失败只发 stderr 警告，仍退出 0。
    let (code, merged, stderr) = run_driver("a\nb\n", "a\nfrom a\nb\n", "a\nfrom b\nb\n");
    assert_eq!(code, Some(0), "日志失败不应把干净合并变成冲突：{stderr}");
    assert_eq!(merged, "a\nfrom b\nfrom a\nb\n");
    assert!(!stderr.trim().is_empty(), "日志失败应往 stderr 发警告");

    // 2. 外部工具已干净解掉冲突：写日志失败只发 stderr 警告，仍退出 0。
    let ok = lab.bin().join("tool-ok-log-fail");
    fs::write(&ok, "#!/bin/sh\nprintf 'from tool\\n' > \"$2\"\n").unwrap();
    Command::new("chmod").arg("+x").arg(&ok).status().unwrap();
    lab.config("aigit-mergedriver.tool", "tool-ok-log-fail %O %A %B");

    let (code, merged, stderr) = run_driver("a\nb\n", "a\nfrom a\nb\n", "a\nfrom b\nb\n");
    assert_eq!(code, Some(0), "工具合并后日志失败不应改变退出码：{stderr}");
    assert_eq!(merged, "from tool\n");
    assert!(!stderr.trim().is_empty(), "日志失败应往 stderr 发警告");

    // 3. 真正未解冲突：写日志失败仍退出 1 且保留冲突标记，并往 stderr 发警告。
    lab.git(&repo, &["config", "--unset", "aigit-mergedriver.tool"]);
    let (code, merged, stderr) = run_driver("a\n0\nb\n", "a\n1\nb\n", "a\n2\nb\n");
    assert_eq!(code, Some(1), "真冲突应退出 1：{stderr}");
    assert!(merged.contains("<<<<<<<"), "{merged}");
    assert!(!stderr.trim().is_empty(), "日志失败应往 stderr 发警告");
}
