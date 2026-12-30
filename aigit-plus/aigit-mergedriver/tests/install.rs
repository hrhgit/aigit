//! `install` / `uninstall` 只动 git 的配置；`status --json` 的计数。

use crate::common;
use crate::common::Lab;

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
        serde_json::json!({"ok": true, "installed": true, "as_default": true, "changed": true})
    );
    let r = lab.driver(&["install", "--json"]).json;
    assert_eq!(r["changed"], false, "装第二遍什么都不改");
    assert_eq!(
        config(&lab, "merge.default").as_deref(),
        Some("aigit-mergedriver")
    );
    assert_eq!(config(&lab, "aigit.status").as_deref(), Some("mergedriver"));
    let driver = config(&lab, "merge.aigit-mergedriver.driver").unwrap();
    assert_eq!(driver, "aigit-mergedriver driver %O %A %B %L %P %S %X %Y");
    assert_eq!(
        lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]),
        main_before,
        "不往主干提交"
    );
    assert!(!lab.repo().join(".gitattributes").exists());
    let st = lab.status();
    assert_eq!(st["installed"], true);
    assert_eq!(st["as_default"], true);
    assert_eq!(st["merges"], 0);
    assert_eq!(st["alarms"], serde_json::json!([]));
    assert_eq!(st["held"], serde_json::json!([]));

    assert!(race(&lab, ("a", "b"), "f.txt").is_empty());

    let r = lab.driver(&["uninstall", "--json"]).json;
    assert_eq!(
        r,
        serde_json::json!({"ok": true, "installed": false, "as_default": false, "changed": true})
    );
    assert_eq!(lab.driver(&["uninstall", "--json"]).json["changed"], false);
    assert_eq!(config(&lab, "merge.default"), None);
    assert_eq!(config(&lab, "merge.aigit-mergedriver.driver"), None);
    assert_eq!(config(&lab, "aigit.status"), None);
    let st = lab.status();
    assert_eq!(st["installed"], false);
    assert_eq!(st["as_default"], false);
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
    assert_eq!(config(&lab, "aigit.status"), None);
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
    // 把 merge.default、驱动段和 aigit.status 写进全局配置，本仓库 .git/config 里没有。
    let global = lab.root.join("gitconfig");
    let mut text = std::fs::read_to_string(&global).unwrap();
    text.push_str(
        "\n[merge]\n\tdefault = aigit-mergedriver\n[merge \"aigit-mergedriver\"]\n\tdriver = aigit-mergedriver driver %O %A %B %L %P\n[aigit]\n\tstatus = mergedriver\n",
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
    assert_eq!(
        r.json["installed"], true,
        "全局配置仍生效时 uninstall 不得硬编码 installed: false：{}",
        r.out
    );
    assert_eq!(r.json["as_default"], true, "{}", r.out);
    assert_eq!(lab.status()["installed"], true);
    let text = lab.driver(&["uninstall"]).out;
    assert!(
        text.contains("全局或外部配置"),
        "文字输出应明示全局配置仍生效：{text}"
    );
}

#[test]
fn cli_minus_c_ignores_exported_git_dir() {
    let lab_a = Lab::new("env-a", "f.txt", BASE);
    let lab_b = Lab::new("env-b", "f.txt", BASE);
    lab_a.install();

    let out = std::process::Command::new(common::mergedriver_bin())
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
        let out = std::process::Command::new(common::mergedriver_bin())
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
    assert_eq!(config(&lab, "aigit.status"), None);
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

#[test]
fn install_taken_error_distinguishes_global_vs_local_scope() {
    let lab = Lab::new("taken-scope", "f.txt", BASE);
    // 1. 全局配置里已有 merge.default = other：报错必须指出全局来源与 --global / --no-default。
    let global = lab.root.join("gitconfig");
    let mut text = std::fs::read_to_string(&global).unwrap();
    text.push_str("\n[merge]\n\tdefault = other\n");
    std::fs::write(&global, text).unwrap();

    let r_global = lab.driver(&["install", "--json"]);
    assert_eq!(r_global.code, 1);
    assert_eq!(r_global.json["error"], "taken", "{}", r_global.out);
    let msg = r_global.json["message"].as_str().unwrap_or_default();
    assert!(msg.contains("--global"), "全局占用提示应含 --global：{msg}");
    assert!(
        msg.contains("--no-default"),
        "提示应告知可用 --no-default：{msg}"
    );

    // 2. 本地配置覆盖为 local-other：报错指出 --local --unset。
    lab.config("merge.default", "local-other");
    let r_local = lab.driver(&["install", "--json"]);
    assert_eq!(r_local.code, 1);
    assert_eq!(r_local.json["error"], "taken", "{}", r_local.out);
    let msg = r_local.json["message"].as_str().unwrap_or_default();
    assert!(msg.contains("--local"), "本地占用提示应含 --local：{msg}");
}

#[test]
fn install_no_default_for_gitattributes_reports_installed_and_surfaces_alarms() {
    let lab = Lab::new("no-default", "special.txt", BASE);
    lab.write(&lab.repo(), "plain.txt", BASE);
    lab.write(
        &lab.repo(),
        ".gitattributes",
        "special.txt merge=aigit-mergedriver\n",
    );
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "attrs and plain"]);
    // 即使 merge.default 已被别的驱动占用，--no-default 仍能装好驱动且不动 merge.default。
    lab.config("merge.default", "other");

    let r = lab.driver(&["install", "--no-default", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        r.json,
        serde_json::json!({"ok": true, "installed": true, "as_default": false, "changed": true})
    );
    assert_eq!(config(&lab, "merge.default").as_deref(), Some("other"));
    assert!(config(&lab, "merge.aigit-mergedriver.driver").is_some());
    assert_eq!(config(&lab, "aigit.status").as_deref(), Some("mergedriver"));

    // 配一个缺失的外部工具，验证局部启用模式下 status 既报 installed: true，也不吞 tool_missing 警报。
    lab.config(
        "merge.aigit-mergedriver.tool",
        "no-such-local-tool %O %A %B",
    );
    assert!(
        race(&lab, ("a", "b"), "special.txt").is_empty(),
        "写有 merge=aigit-mergedriver 的文件应由驱动解掉"
    );
    assert_eq!(
        race(&lab, ("c", "d"), "plain.txt"),
        ["plain.txt"],
        "未写 merge 属性的文件不受影响"
    );

    let st = lab.status();
    assert_eq!(st["installed"], true, "{st}");
    assert_eq!(st["as_default"], false, "{st}");
    assert_eq!(st["solved"], 1, "{st}");
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(
        alarms.len(),
        1,
        "局部启用模式不得吞掉 tool_missing 警报：{st}"
    );
    assert_eq!(alarms[0]["kind"], "tool_missing");
    let text = lab.driver(&["status"]).out;
    assert!(text.contains(".gitattributes"), "{text}");
}

#[test]
fn status_without_data_dir_is_readonly() {
    let repo = common::TestRepo::new(
        "aigit-mergedriver-it",
        "status-ro",
        common::mergedriver_bin(),
    );
    repo.write(&repo.repo, "f.txt", "one\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    let r = repo.exec(
        common::mergedriver_bin(),
        &repo.repo,
        &["status", "--json"],
        &[],
        None,
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    assert_eq!(r.json["installed"], false, "{}", r.out);
    assert!(
        !repo.data_dir().exists(),
        "readonly status must not create .git/aigit/"
    );
}

#[test]
fn help_matches_install_config() {
    let lab = Lab::new("help-reg", "f.txt", "one\n");
    let added = aigit_test_kit::assert_help_matches_install_config(
        &lab,
        common::mergedriver_bin(),
        Some(aigit_mergedriver::PLUGIN_NAME),
        &["merge.", "aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/mergedriver.md",
        &["aigit mergedriver install"],
        &added,
        &["merge.", "aigit."],
    );
}

#[test]
fn aigit_status_queries_mergedriver_and_surfaces_tool_missing_alarm() {
    let lab = Lab::new("aigit-status-reg", "f.txt", BASE);
    let find_plugin = |st: &serde_json::Value| {
        st["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"] == aigit_mergedriver::PLUGIN_NAME)
            .cloned()
    };

    let before = lab.aigit(&lab.repo(), &["--json", "status"]);
    assert!(
        find_plugin(&before).is_none(),
        "未安装时 aigit status 不应询问 mergedriver：{before}"
    );

    lab.install();
    let installed = lab.aigit(&lab.repo(), &["--json", "status"]);
    let entry = find_plugin(&installed)
        .unwrap_or_else(|| panic!("安装后 aigit status 必须询问 mergedriver：{installed}"));
    assert_eq!(entry["ok"], true, "{entry}");
    assert_eq!(entry["alarm_count"], 0, "{entry}");

    // 配置一个找不到的外部工具并触发一次合并冲突，验证 aigit status 能汇总 tool_missing 警报。
    lab.config(
        "merge.aigit-mergedriver.tool",
        "no-such-aigit-status-tool %O %A %B",
    );
    assert!(race(&lab, ("a", "b"), "f.txt").is_empty());

    let alarmed = lab.aigit(&lab.repo(), &["--json", "status"]);
    let entry = find_plugin(&alarmed).unwrap();
    assert_eq!(entry["ok"], true, "{entry}");
    assert_eq!(entry["alarm_count"], 1, "{entry}");
    assert_eq!(entry["alarms"][0]["kind"], "tool_missing", "{entry}");

    let text = lab.run(&lab.repo(), &["status"]).out;
    assert!(
        text.contains("aigit-mergedriver：") && text.contains("外部工具"),
        "aigit status 文本输出应带出 mergedriver 的 tool_missing 警报：{text}"
    );

    let uninst = lab.driver(&["uninstall", "--json"]);
    assert_eq!(uninst.code, 0, "{} {}", uninst.out, uninst.err);
    let after = lab.aigit(&lab.repo(), &["--json", "status"]);
    assert!(
        find_plugin(&after).is_none(),
        "卸载后 aigit status 不应再询问 mergedriver：{after}"
    );
}

#[test]
fn rerun_install_upgrades_legacy_driver_command_without_label_placeholders() {
    let lab = Lab::new("upgrade-driver-cmd", "f.txt", BASE);
    lab.install();
    lab.config(
        "merge.aigit-mergedriver.driver",
        "aigit-mergedriver driver %O %A %B %L %P",
    );

    let upgraded = lab.driver(&["install", "--json"]);
    assert_eq!(upgraded.code, 0, "{} {}", upgraded.out, upgraded.err);
    assert_eq!(upgraded.json["changed"], true, "{}", upgraded.out);
    assert_eq!(
        config(&lab, "merge.aigit-mergedriver.driver").as_deref(),
        Some("aigit-mergedriver driver %O %A %B %L %P %S %X %Y")
    );

    let idempotent = lab.driver(&["install", "--json"]);
    assert_eq!(idempotent.code, 0, "{} {}", idempotent.out, idempotent.err);
    assert_eq!(idempotent.json["changed"], false, "{}", idempotent.out);
}

#[test]
fn plugin_remove_and_partial_config_are_reported_by_status() {
    let lab = Lab::new("partial-reg", "f.txt", BASE);
    lab.install();

    // 1. 只用 `aigit plugin remove mergedriver` 撤掉内核插件点：driver 与 merge.default 仍在，status 必须报登记不全而非已装上。
    lab.aigit(&lab.repo(), &["plugin", "remove", "mergedriver"]);
    let st = lab.status();
    assert_eq!(st["installed"], false, "{st}");
    assert_eq!(st["as_default"], true, "{st}");
    assert_eq!(st["registration"]["complete"], false, "{st}");
    assert_eq!(st["registration"]["any"], true, "{st}");
    assert_eq!(
        st["registration"]["missing"],
        serde_json::json!(["aigit.status"]),
        "{st}"
    );
    assert_eq!(st["registration"]["fix"], "aigit mergedriver install");
    let text = lab.driver(&["status"]).out;
    assert!(
        text.contains("登记不全")
            && text.contains("aigit.status")
            && text.contains("aigit mergedriver install")
            && text.contains("aigit mergedriver uninstall"),
        "status 文本应报缺 aigit.status、给补齐命令并提醒驱动仍在生效：\n{text}"
    );

    // 2. 补齐后恢复正常；随后删掉 merge.default（且无 .gitattributes 启用）必须报缺。
    lab.install();
    assert_eq!(lab.status()["installed"], true);
    lab.git(
        &lab.repo(),
        &["config", "--local", "--unset", "merge.default"],
    );
    let st_no_def = lab.status();
    assert_eq!(st_no_def["installed"], false, "{st_no_def}");
    assert_eq!(st_no_def["registration"]["any"], true, "{st_no_def}");
    let missing = st_no_def["registration"]["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 1, "{st_no_def}");
    assert!(
        missing[0].as_str().unwrap().contains("merge.default"),
        "{st_no_def}"
    );
    let text_no_def = lab.driver(&["status"]).out;
    assert!(
        text_no_def.contains("登记不全") && text_no_def.contains("merge.default"),
        "{text_no_def}"
    );

    // 3. 在 info/attributes 写 merge=aigit-mergedriver 后，即使无 merge.default 也算到位。
    std::fs::write(
        lab.repo().join(".git/info/attributes"),
        "f.txt merge=aigit-mergedriver\n",
    )
    .unwrap();
    let st_attr = lab.status();
    assert_eq!(st_attr["installed"], true, "{st_attr}");
    assert_eq!(st_attr["as_default"], false, "{st_attr}");
}
