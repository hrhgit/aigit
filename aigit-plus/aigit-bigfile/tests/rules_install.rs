//! `rules`（按配置填数字、0 关掉一条）和 `install` / `uninstall`。

mod common;
use common::Lab;

#[test]
fn rules_default_text() {
    let lab = Lab::new("rules-default");
    let r = lab.bigfile(&["rules"]);
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(
        r.out.starts_with("文件按事情分，一个文件讲一件事。"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains(
            "手写的源码和测试过了 600 行就想着拆，过了 1000 行必须拆；文档是 200 行和 300 行。"
        ),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("拆文件单独做一次改动：只挪代码不改行为，测试数不变。")
    );
    let j = lab.bigfile(&["rules", "--json"]).json;
    assert_eq!(j["ok"], true);
    assert_eq!(j["text"].as_str().unwrap().trim(), r.out.trim());
}

#[test]
fn rules_follow_config() {
    let lab = Lab::new("rules-config");
    lab.config("aigit-bigfile.warnLines", "400");
    lab.config("aigit-bigfile.maxLines", "800");
    lab.config("aigit-bigfile.docWarnLines", "0");
    lab.config("aigit-bigfile.docMaxLines", "500");
    let out = lab.bigfile(&["rules"]).out;
    assert!(
        out.contains(
            "手写的源码和测试过了 400 行就想着拆，过了 800 行必须拆；文档过了 500 行必须拆。"
        ),
        "{out}"
    );
    lab.config("aigit-bigfile.maxLines", "0");
    lab.config("aigit-bigfile.docMaxLines", "0");
    let out = lab.bigfile(&["rules"]).out;
    assert!(
        out.contains("手写的源码和测试过了 400 行就想着拆。"),
        "{out}"
    );
    assert!(!out.contains("文档"), "{out}");
}

#[test]
fn install_and_uninstall_are_idempotent() {
    let lab = Lab::new("install");
    let again = lab.bigfile(&["install", "--json"]).json;
    assert_eq!(again["installed"], true);
    assert_eq!(again["changed"], false);
    let listed = lab.git(&lab.repo(), &["config", "--get-all", "aigit.onEvent"]);
    assert_eq!(listed, "bigfile");
    let listed_status = lab.git(&lab.repo(), &["config", "--get-all", "aigit.status"]);
    assert_eq!(listed_status, "bigfile");
    assert_eq!(lab.status()["installed"], true);

    let off_text = lab.bigfile(&["uninstall"]);
    assert_eq!(off_text.code, 0, "{}", off_text.err);
    assert!(
        off_text.out.contains("aigit.onEvent") && off_text.out.contains("aigit.status"),
        "uninstall output should mention both points: {}",
        off_text.out
    );
    let on_text = lab.bigfile(&["install"]);
    assert_eq!(on_text.code, 0, "{}", on_text.err);
    assert!(
        on_text.out.contains("aigit.onEvent") && on_text.out.contains("aigit.status"),
        "install output should mention both points: {}",
        on_text.out
    );

    let off = lab.bigfile(&["uninstall", "--json"]).json;
    // Fields are only ever added to JSON output: check the ones that matter.
    assert_eq!(off["ok"], true, "{off}");
    assert_eq!(off["installed"], false, "{off}");
    assert_eq!(off["changed"], true, "{off}");
    let off = lab.bigfile(&["uninstall", "--json"]).json;
    assert_eq!(off["changed"], false);
    let r = lab.bigfile(&["status", "--json"]);
    assert_eq!(r.json["installed"], false);
    assert_eq!(r.json["alarms"], serde_json::json!([]));
    assert!(r.json["held"].is_array());
    assert!(lab.bigfile(&["status"]).out.contains("没登记"));
    // `--json` 写在名字前面也交给插件。
    let r = lab.run(&lab.repo(), &["--json", "bigfile", "install"], None);
    assert_eq!(r.json["changed"], true, "{} {}", r.out, r.err);
}

#[test]
fn errors_are_json() {
    let lab = Lab::new("errors");
    let r = lab.bigfile(&["task", "nope.rs", "--json"]);
    assert_ne!(r.code, 0);
    assert_eq!(r.json["ok"], false);
    assert_eq!(r.json["error"], "no_file");
}
