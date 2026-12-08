//! `aigit-readfs run`：读写照穿、记录、退出码。没有 FUSE 的机器上跳过（打印原因）。

mod common;

use common::{Scratch, fuse_or_skip, readfs, run_in, set};

/// 挂不上时退出码是 125，JSON 说清楚为什么；不用 FUSE 也能测。
#[test]
fn cannot_mount_is_its_own_exit_code() {
    let lab = Scratch::new("nofuse");
    let out = lab.path("out.json");
    let output = readfs()
        .env("FUSERMOUNT_PATH", lab.path("no-such-fusermount"))
        .args(["run", "--dir"])
        .arg(&lab.root)
        .arg("--out")
        .arg(&out)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["error"], "unsupported");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("fusermount"), "{stderr}");
}

#[test]
fn passthrough_and_record() {
    if !fuse_or_skip("passthrough_and_record") {
        return;
    }
    let lab = Scratch::new("pass");
    let src = lab.path("src");
    lab.write("src/a.txt", "hello\n");
    lab.write("src/d/b.txt", "bee\n");
    lab.write("src/gone.txt", "bye\n");
    lab.write("src/only-stat.txt", "s\n");
    let script = r#"
        set -e
        test "$(cat a.txt)" = hello
        echo more >> a.txt
        echo new > c.txt
        mv c.txt d/c2.txt
        rm gone.txt
        mkdir -p e/f
        ln -s a.txt link
        ln d/b.txt hard
        chmod 640 d/b.txt
        test -f only-stat.txt
        ls d > /dev/null
        printf 12345 > t.txt && truncate -s 2 t.txt
        test ! -e nothing-here
        exit 7
    "#;
    let (code, json, output) = run_in(&src, &["sh", "-c", script]);
    assert_eq!(code, 7, "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(json["ok"], true);
    assert_eq!(json["exit_code"], 7);
    assert_eq!(json["lazy_unmount"], false);

    // 照穿到原目录。
    assert_eq!(lab.read("src/a.txt"), "hello\nmore\n");
    assert_eq!(lab.read("src/d/c2.txt"), "new\n");
    assert!(!lab.path("src/c.txt").exists() && !lab.path("src/gone.txt").exists());
    assert!(lab.path("src/e/f").is_dir());
    assert_eq!(
        std::fs::read_link(lab.path("src/link")).unwrap().to_str(),
        Some("a.txt")
    );
    assert_eq!(lab.read("src/hard"), "bee\n");
    assert_eq!(lab.read("src/t.txt"), "12");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let b = std::fs::metadata(lab.path("src/d/b.txt")).unwrap();
        assert_eq!(b.permissions().mode() & 0o777, 0o640);
        assert_eq!(b.nlink(), 2);
    }

    // 记录。
    let read = set(&json, "read");
    let written = set(&json, "written");
    assert!(read.contains(&"a.txt".to_string()), "read {read:?}");
    for p in [
        "a.txt", "c.txt", "d/c2.txt", "gone.txt", "e", "e/f", "link", "hard", "d/b.txt", "t.txt",
    ] {
        assert!(
            written.contains(&p.to_string()),
            "{p} 不在 written {written:?}"
        );
    }
    assert!(!read.contains(&"only-stat.txt".to_string()));
    assert!(set(&json, "stat").contains(&"only-stat.txt".to_string()));
    assert!(set(&json, "missing").contains(&"nothing-here".to_string()));
    assert!(set(&json, "listed").contains(&"d".to_string()));
    assert!(!written.iter().any(|p| p.starts_with('/')));
}

#[test]
fn exit_codes_pass_through() {
    if !fuse_or_skip("exit_codes_pass_through") {
        return;
    }
    let lab = Scratch::new("codes");
    let (code, json, _) = run_in(&lab.root, &["true"]);
    assert_eq!((code, json["exit_code"].as_i64()), (0, Some(0)));

    let (code, json, _) = run_in(&lab.root, &["sh", "-c", "kill -9 $$"]);
    assert_eq!(code, 137);
    assert_eq!(json["signal"], 9);

    let (code, json, _) = run_in(&lab.root, &["aigit-readfs-no-such-command"]);
    assert_eq!(code, 127);
    assert_eq!(json["ok"], false);
    assert_eq!(json["error"], "command");
}

/// 命令在当前目录对应的位置跑；不带 `--out` 时 JSON 是标准输出的最后一行。
#[test]
fn runs_where_you_are_and_prints_json_last() {
    if !fuse_or_skip("runs_where_you_are_and_prints_json_last") {
        return;
    }
    let lab = Scratch::new("cwd");
    lab.write("sub/x.txt", "x\n");
    let output = readfs()
        .current_dir(lab.path("sub"))
        .arg("run")
        .arg("--dir")
        .arg(&lab.root)
        .args(["--", "sh", "-c", "cat x.txt; echo \"$AIGIT_READFS_SOURCE\""])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "x");
    let source = std::fs::canonicalize(&lab.root).unwrap();
    assert_eq!(lines[1], source.to_str().unwrap());
    let json: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    assert_eq!(set(&json, "read"), vec!["sub/x.txt".to_string()]);
}
