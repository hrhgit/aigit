//! `install` / `uninstall` 只动 git 的配置；`status --json` 的计数。

mod common;
use common::Lab;

const BASE: &str = "a\nb\n";

/// 两个新目录在 `file` 的同一处各插一行，各记一版。返回 b 的冲突。
fn race(lab: &Lab, names: (&str, &str), file: &str) -> Vec<String> {
    let a = lab.connect(names.0);
    let b = lab.connect(names.1);
    lab.publish(&a, file, &format!("a\nfrom {}\nb\n", names.0));
    lab.publish(&b, file, &format!("a\nfrom {}\nb\n", names.1));
    lab.conflicts(&b)
}

fn config(lab: &Lab, key: &str) -> Option<String> {
    let r = lab.git_try(&lab.repo(), &["config", "--get", key]);
    (r.code == 0).then(|| r.out.trim().to_string())
}

#[test]
fn install_and_uninstall_only_touch_the_config() {
    let lab = Lab::new("install", "f.txt", BASE);
    let main_before = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let r = lab.driver(&["install", "--json"]).json;
    assert_eq!(
        r,
        serde_json::json!({"ok": true, "installed": true, "changed": true})
    );
    let r = lab.driver(&["install", "--json"]).json;
    assert_eq!(r["changed"], false, "装第二遍什么都不改");
    assert_eq!(
        config(&lab, "merge.default").as_deref(),
        Some("aigit-mergedriver")
    );
    let driver = config(&lab, "merge.aigit-mergedriver.driver").unwrap();
    assert!(
        driver.starts_with("aigit-mergedriver driver %O %A %B %L %P"),
        "{driver}"
    );
    assert_eq!(
        lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]),
        main_before,
        "不往主干提交"
    );
    assert!(!lab.repo().join(".gitattributes").exists());
    let st = lab.status();
    assert_eq!(st["installed"], true);
    assert_eq!(st["merges"], 0);
    assert_eq!(st["alarms"], serde_json::json!([]));
    assert_eq!(st["held"], serde_json::json!([]));

    assert!(race(&lab, ("a", "b"), "f.txt").is_empty());

    let r = lab.driver(&["uninstall", "--json"]).json;
    assert_eq!(
        r,
        serde_json::json!({"ok": true, "installed": false, "changed": true})
    );
    assert_eq!(lab.driver(&["uninstall", "--json"]).json["changed"], false);
    assert_eq!(config(&lab, "merge.default"), None);
    assert_eq!(config(&lab, "merge.aigit-mergedriver.driver"), None);
    let st = lab.status();
    assert_eq!(st["installed"], false);
    assert_eq!(st["solved"], 1, "记下的不删：{st}");
    // 拿掉之后，新的冲突照 git 平常的做法报出来。
    assert_eq!(race(&lab, ("c", "d"), "g.txt"), ["g.txt"]);
}

#[test]
fn another_default_driver_is_left_alone() {
    let lab = Lab::new("taken", "f.txt", BASE);
    lab.config("merge.default", "other");
    let r = lab.driver(&["install", "--json"]);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "taken", "{}", r.out);
    assert_eq!(config(&lab, "merge.default").as_deref(), Some("other"));
    assert_eq!(config(&lab, "merge.aigit-mergedriver.driver"), None);
    lab.driver(&["uninstall", "--json"]);
    assert_eq!(config(&lab, "merge.default").as_deref(), Some("other"));
}

#[test]
fn attributes_on_main_win() {
    // 主干的 .gitattributes 给这个文件写了 merge=text：驱动碰不到它，照样冲突。
    let lab = Lab::new("attrs", "f.txt", BASE);
    lab.write(&lab.repo(), ".gitattributes", "f.txt merge=text\n");
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "attrs"]);
    lab.install();
    assert_eq!(race(&lab, ("a", "b"), "f.txt"), ["f.txt"]);
    assert_eq!(lab.status()["merges"], 0);
}

#[test]
fn status_counts_each_conflict_once() {
    let lab = Lab::new("counts", "f.txt", BASE);
    lab.write(&lab.repo(), "g.txt", BASE);
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "g"]);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    for (dir, who) in [(&a, "a"), (&b, "b")] {
        lab.write(dir, "f.txt", &format!("a\nf {who}\nb\n"));
        lab.write(dir, "g.txt", &format!("a\ng {who}\nb\n"));
        lab.aigit(dir, &["--json", "publish"]);
    }
    // 一边还改了同一行：这份冲突留给作者。
    lab.publish(&b, "f.txt", "A\nf b\nb\n");
    lab.publish(&a, "f.txt", "a!\nf a\nb\n");
    assert_eq!(lab.conflicts(&b), ["f.txt"]);
    let st = lab.status();
    assert!(
        st["calls"].as_u64().unwrap() >= st["merges"].as_u64().unwrap(),
        "{st}"
    );
    assert!(st["left"].as_u64().unwrap() >= 1, "{st}");
    assert!(st["solved"].as_u64().unwrap() >= 2, "{st}");
    let files = st["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{st}");
    let f = files.iter().find(|f| f["path"] == "f.txt").unwrap();
    let g = files.iter().find(|f| f["path"] == "g.txt").unwrap();
    assert!(f["left"].as_u64().unwrap() >= 1, "{st}");
    assert_eq!(g["left"], 0, "{st}");
    assert!(g["solved"].as_u64().unwrap() >= 1, "{st}");
    assert!(g["last"].as_i64().unwrap() > 0);
}

/// `--help` 只打印用法，什么都不做；git 叫的 `driver` 也一样。
#[test]
fn help_prints_usage_and_does_nothing() {
    let lab = Lab::new("help", "f.txt", BASE);
    for args in [
        &["install", "--help"][..],
        &["uninstall", "-h"],
        &["driver", "--help"],
    ] {
        let r = lab.driver(args);
        assert_eq!(r.code, 0, "{args:?}: {} {}", r.out, r.err);
        assert!(r.out.contains("Usage"), "{args:?}: {}", r.out);
    }
    assert_eq!(config(&lab, "merge.default"), None, "没有装上");
}

#[test]
fn uninstall_ignores_global_config_without_failing() {
    let lab = Lab::new("uninstall-global", "f.txt", BASE);
    // 把 merge.default 和驱动段写进全局配置，本仓库 .git/config 里没有。
    let global = lab.root.join("gitconfig");
    let mut text = std::fs::read_to_string(&global).unwrap();
    text.push_str(
        "\n[merge]\n\tdefault = aigit-mergedriver\n[merge \"aigit-mergedriver\"]\n\tdriver = aigit-mergedriver driver %O %A %B %L %P\n",
    );
    std::fs::write(&global, text).unwrap();

    let r = lab.driver(&["uninstall", "--json"]);
    assert_eq!(
        r.code, 0,
        "全局配置不应让 uninstall 崩溃：{} {}",
        r.out, r.err
    );
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["changed"], false, "{}", r.out);
}

#[test]
fn cli_minus_c_ignores_exported_git_dir() {
    let lab_a = Lab::new("env-a", "f.txt", BASE);
    let lab_b = Lab::new("env-b", "f.txt", BASE);
    lab_a.install();

    let out = std::process::Command::new(common::DRIVER)
        .current_dir(lab_a.repo())
        .env("HOME", &lab_b.root)
        .env("GIT_CONFIG_GLOBAL", lab_b.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_DIR", lab_a.repo().join(".git"))
        .args(["-C", lab_b.repo().to_str().unwrap(), "status", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json["installed"], false,
        "-C 必须指向 repo B，而非环境变量 GIT_DIR 里的 repo A：{json}"
    );
}

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let lab = Lab::new("closed-pipe", "f.txt", BASE);
    for args in [&["status"][..], &["status", "--json"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = std::process::Command::new(common::DRIVER)
            .current_dir(lab.repo())
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(writer)
            .stderr(std::process::Stdio::piped())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }
}

#[test]
fn uninstall_preserves_merge_tool_config() {
    let lab = Lab::new("uninstall-keeps-tool", "f.txt", BASE);
    lab.install();
    lab.config("merge.aigit-mergedriver.tool", "mergiraf merge %O %A %B");

    let r = lab.driver(&["uninstall", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["changed"], true);
    assert_eq!(config(&lab, "merge.default"), None);
    assert_eq!(config(&lab, "merge.aigit-mergedriver.driver"), None);
    assert_eq!(config(&lab, "merge.aigit-mergedriver.name"), None);
    assert_eq!(
        config(&lab, "merge.aigit-mergedriver.tool").as_deref(),
        Some("mergiraf merge %O %A %B"),
        "卸载驱动不得误删用户配置的 merge.aigit-mergedriver.tool"
    );
    // 再卸一遍没有可改项，仍保留 tool。
    let r2 = lab.driver(&["uninstall", "--json"]);
    assert_eq!(r2.json["changed"], false);
    assert_eq!(
        config(&lab, "merge.aigit-mergedriver.tool").as_deref(),
        Some("mergiraf merge %O %A %B")
    );
}
