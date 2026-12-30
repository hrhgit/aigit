//! 驱动边界行为：干净合并的退出码、遥测日志失败等。

use crate::common::{Lab, mergedriver_bin};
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
    let out = Command::new(mergedriver_bin())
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
        let out = Command::new(mergedriver_bin())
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
    lab.config("merge.aigit-mergedriver.tool", "tool-ok-log-fail %O %A %B");

    let (code, merged, stderr) = run_driver("a\nb\n", "a\nfrom a\nb\n", "a\nfrom b\nb\n");
    assert_eq!(code, Some(0), "工具合并后日志失败不应改变退出码：{stderr}");
    assert_eq!(merged, "from tool\n");
    assert!(!stderr.trim().is_empty(), "日志失败应往 stderr 发警告");

    // 3. 真正未解冲突：写日志失败仍退出 1 且保留冲突标记，并往 stderr 发警告。
    lab.git(
        &repo,
        &["config", "--unset", "merge.aigit-mergedriver.tool"],
    );
    let (code, merged, stderr) = run_driver("a\n0\nb\n", "a\n1\nb\n", "a\n2\nb\n");
    assert_eq!(code, Some(1), "真冲突应退出 1：{stderr}");
    assert!(merged.contains("<<<<<<<"), "{merged}");
    assert!(!stderr.trim().is_empty(), "日志失败应往 stderr 发警告");
}

#[test]
fn conflict_with_39_equals_banner_runs_tool_and_builtin_rule() {
    let sep = "=".repeat(39);
    let base = format!("Header\n{sep}\nstart\nend\n");
    let ours = format!("Header\n{sep}\nstart\nfrom ours\nend\n");
    let theirs = format!("Header\n{sep}\nstart\nfrom theirs\nend\n");

    // 1. 含 39 个 '=' 的分隔线且发生纯插入冲突：动态加宽标记后内置规则照样解掉并记日志。
    let lab = Lab::new("39-equals-conflict", "doc.rst", &base);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "doc.rst", &theirs);
    lab.publish(&b, "doc.rst", &ours);
    lab.land(&a);
    lab.land(&b);
    assert_eq!(
        lab.on_main("doc.rst"),
        format!("Header\n{sep}\nstart\nfrom theirs\nfrom ours\nend")
    );
    let st = lab.status();
    assert_eq!(st["by_inserts"], 1, "{st}");
    assert_eq!(st["left"], 0, "{st}");

    // 2. 含 39 个 '=' 的分隔线且配了外部工具：必须把冲突交给外部工具，不能在工具前中止！
    let lab2 = Lab::new("39-equals-tool", "doc.rst", &base);
    lab2.install();
    let tool_path = lab2.bin().join("banner-tool");
    fs::write(
        &tool_path,
        format!("#!/bin/sh\nprintf 'Header\\n{sep}\\nmerged-by-tool\\n' > \"$2\"\n"),
    )
    .unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(&tool_path)
        .status()
        .unwrap();
    lab2.config("merge.aigit-mergedriver.tool", "banner-tool %O %A %B");

    let a2 = lab2.connect("a");
    let b2 = lab2.connect("b");
    lab2.publish(&a2, "doc.rst", &format!("Header\n{sep}\nedit-a\nend\n"));
    lab2.publish(&b2, "doc.rst", &format!("Header\n{sep}\nedit-b\nend\n"));
    lab2.land(&a2);
    lab2.land(&b2);
    assert_eq!(
        lab2.on_main("doc.rst"),
        format!("Header\n{sep}\nmerged-by-tool")
    );
    assert_eq!(lab2.status()["by_tool"], 1);
}

#[test]
fn preserves_zdiff3_conflict_style_on_unresolved_hunks() {
    let base = "top\nold1\nold2\nend\n";
    let ours = "top\npre\nours\nsuf\nend\n";
    let theirs = "top\npre\ntheirs\nsuf\nend\n";

    let lab = Lab::new("zdiff3", "f.txt", base);
    lab.install();
    lab.config("merge.conflictStyle", "zdiff3");
    let repo = lab.repo();

    let dir = lab.root.join("direct");
    fs::create_dir_all(&dir).unwrap();
    let (o, a, b) = (dir.join("o"), dir.join("a"), dir.join("b"));
    fs::write(&o, base).unwrap();
    fs::write(&a, ours).unwrap();
    fs::write(&b, theirs).unwrap();
    let out = Command::new(mergedriver_bin())
        .current_dir(&repo)
        .args(["driver"])
        .arg(&o)
        .arg(&a)
        .arg(&b)
        .args(["7", "f.txt", "BASE", "OURS", "THEIRS"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let merged = fs::read_to_string(&a).unwrap();
    assert_eq!(
        merged,
        "top\npre\n<<<<<<< OURS\nours\n||||||| BASE\nold1\nold2\n=======\ntheirs\n>>>>>>> THEIRS\nsuf\nend\n"
    );
}

#[test]
fn zdiff3_trailing_newline_conflicts_match_native_git_merge_file() {
    let lab = Lab::new("zdiff3-eof", "f.txt", "a\nold\n");
    lab.install();
    lab.config("merge.conflictStyle", "zdiff3");
    let repo = lab.repo();

    let dir = lab.root.join("eof");
    fs::create_dir_all(&dir).unwrap();

    // 1. 无内置可解块：各种末尾换行冲突必须与原生 git merge-file --zdiff3 逐字节一致。
    let cases = [
        ("pure-eof-nl", "a\nold\n", "a\nfoo\n", "a\nfoo"),
        ("add-add-eof-nl", "", "foo\n", "foo"),
        (
            "common-suf-one-nl",
            "top\nold",
            "top\npre\nours\nsuf\n",
            "top\npre\ntheirs\nsuf",
        ),
        (
            "common-suf-no-nl",
            "top\nold",
            "top\npre\nours\nsuf",
            "top\npre\ntheirs\nsuf",
        ),
        (
            "same-content-with-prefix-one-nl",
            "top\nold\n",
            "top\npre\nsuf\n",
            "top\npre\nsuf",
        ),
    ];
    for (tag, base, ours, theirs) in cases {
        let (o, a, b) = (
            dir.join(format!("{tag}-o")),
            dir.join(format!("{tag}-a")),
            dir.join(format!("{tag}-b")),
        );
        fs::write(&o, base).unwrap();
        fs::write(&a, ours).unwrap();
        fs::write(&b, theirs).unwrap();

        let native = Command::new("git")
            .current_dir(&repo)
            .args([
                "merge-file",
                "-p",
                "--zdiff3",
                "--marker-size=7",
                "-L",
                "OURS",
                "-L",
                "BASE",
                "-L",
                "THEIRS",
                "--",
            ])
            .arg(&a)
            .arg(&o)
            .arg(&b)
            .output()
            .unwrap();
        assert_eq!(native.status.code(), Some(1), "{tag}");

        let out = Command::new(mergedriver_bin())
            .current_dir(&repo)
            .args(["driver"])
            .arg(&o)
            .arg(&a)
            .arg(&b)
            .args(["7", "f.txt", "BASE", "OURS", "THEIRS"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{tag}");
        assert_eq!(
            fs::read(&a).unwrap(),
            native.stdout,
            "case {tag} must match native git merge-file --zdiff3 byte-for-byte"
        );
    }
}

#[test]
fn zdiff3_mixed_hunk_trailing_newline_conflicts_stay_accurate() {
    let lab = Lab::new("zdiff3-eof-mixed", "f.txt", "h1\nh2\na\nold\n");
    lab.install();
    lab.config("merge.conflictStyle", "zdiff3");
    let repo = lab.repo();

    let dir = lab.root.join("eof-mixed");
    fs::create_dir_all(&dir).unwrap();

    // 混合文件（前一块纯插入由内置规则解掉，末尾块是末尾换行冲突）：
    // 内置规则解掉前一块，末尾块仍与原生 git merge-file --zdiff3 一致，不输出双空标记也不误抽后缀。
    let mixed_cases = [
        (
            "mixed-pure-eof-nl",
            "h1\nh2\na\nold\n",
            "h1\nins-a\nh2\na\nfoo\n",
            "h1\nins-b\nh2\na\nfoo",
            "h1\nins-b\nins-a\nh2\na\n<<<<<<< OURS\nfoo\n||||||| BASE\nold\n=======\nfoo\n>>>>>>> THEIRS\n",
        ),
        (
            "mixed-common-suf-one-nl",
            "h1\nh2\ntop\nold",
            "h1\nins-a\nh2\ntop\npre\nours\nsuf\n",
            "h1\nins-b\nh2\ntop\npre\ntheirs\nsuf",
            "h1\nins-b\nins-a\nh2\ntop\npre\n<<<<<<< OURS\nours\nsuf\n||||||| BASE\nold\n=======\ntheirs\nsuf\n>>>>>>> THEIRS\n",
        ),
        (
            "mixed-common-suf-no-nl",
            "h1\nh2\ntop\nold",
            "h1\nins-a\nh2\ntop\npre\nours\nsuf",
            "h1\nins-b\nh2\ntop\npre\ntheirs\nsuf",
            "h1\nins-b\nins-a\nh2\ntop\npre\n<<<<<<< OURS\nours\n||||||| BASE\nold\n=======\ntheirs\n>>>>>>> THEIRS\nsuf",
        ),
    ];
    for (tag, base, ours, theirs, expected) in mixed_cases {
        let (o, a, b) = (
            dir.join(format!("{tag}-o")),
            dir.join(format!("{tag}-a")),
            dir.join(format!("{tag}-b")),
        );
        fs::write(&o, base).unwrap();
        fs::write(&a, ours).unwrap();
        fs::write(&b, theirs).unwrap();
        let out = Command::new(mergedriver_bin())
            .current_dir(&repo)
            .args(["driver"])
            .arg(&o)
            .arg(&a)
            .arg(&b)
            .args(["7", "f.txt", "BASE", "OURS", "THEIRS"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{tag}");
        assert_eq!(fs::read_to_string(&a).unwrap(), expected, "{tag}");
    }
}

#[test]
fn unexpanded_label_placeholders_from_old_git_never_appear_in_markers() {
    let base = "top\nold\nend\n";
    let ours = "top\nours-line\nend\n";
    let theirs = "top\ntheirs-line\nend\n";

    let lab = Lab::new("old-git-placeholders", "f.txt", base);
    lab.install();
    let repo = lab.repo();
    let dir = lab.root.join("placeholders");
    fs::create_dir_all(&dir).unwrap();

    for (style, expect_diff3) in [("merge", false), ("diff3", true), ("zdiff3", true)] {
        lab.config("merge.conflictStyle", style);
        let (o, a, b) = (
            dir.join(format!("{style}-o")),
            dir.join(format!("{style}-a")),
            dir.join(format!("{style}-b")),
        );
        fs::write(&o, base).unwrap();
        fs::write(&a, ours).unwrap();
        fs::write(&b, theirs).unwrap();

        let out = Command::new(mergedriver_bin())
            .current_dir(&repo)
            .args(["driver"])
            .arg(&o)
            .arg(&a)
            .arg(&b)
            .args(["7", "f.txt", "%S", "%X", "%Y"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "style={style}");
        let merged = fs::read_to_string(&a).unwrap();
        for raw in ["%S", "%X", "%Y"] {
            assert!(
                !merged.contains(raw),
                "style={style} 冲突标记不得出现原样占位符 {raw}：\n{merged}"
            );
        }
        assert!(
            merged.contains("<<<<<<< ours\n"),
            "style={style}:\n{merged}"
        );
        assert!(
            merged.contains(">>>>>>> theirs\n"),
            "style={style}:\n{merged}"
        );
        if expect_diff3 {
            assert!(
                merged.contains("||||||| base\n"),
                "style={style}:\n{merged}"
            );
        }
    }
}

#[test]
fn unexpanded_label_placeholders_are_resolved_for_external_tool() {
    let base = "top\nold\nend\n";
    let ours = "top\nours-line\nend\n";
    let theirs = "top\ntheirs-line\nend\n";

    let lab = Lab::new("old-git-tool-placeholders", "f.txt", base);
    lab.install();
    let repo = lab.repo();
    let dir = lab.root.join("tool-placeholders");
    fs::create_dir_all(&dir).unwrap();

    let cap_file = dir.join("tool-args.txt");
    let tool = lab.bin().join("capture-labels");
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$1\" \"$2\" \"$3\" > '{}'\nexit 1\n",
            cap_file.display()
        ),
    )
    .unwrap();
    aigit_plugin_kit::platform::set_executable(&tool).unwrap();
    lab.config("merge.aigit-mergedriver.tool", "capture-labels %S %X %Y");

    let (o, a, b) = (dir.join("t-o"), dir.join("t-a"), dir.join("t-b"));
    fs::write(&o, base).unwrap();
    fs::write(&a, ours).unwrap();
    fs::write(&b, theirs).unwrap();
    let mut path = vec![lab.bin()];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let out = Command::new(mergedriver_bin())
        .current_dir(&repo)
        .env("PATH", std::env::join_paths(path).unwrap())
        .args(["driver"])
        .arg(&o)
        .arg(&a)
        .arg(&b)
        .args(["7", "f.txt", "%S", "%X", "%Y"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(&cap_file).unwrap().trim(),
        "base|ours|theirs"
    );
}
