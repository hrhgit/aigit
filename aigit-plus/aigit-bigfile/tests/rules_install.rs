//! `rules`（按配置填数字、0 关掉一条）和 `install` / `uninstall`。

use crate::common;
use crate::common::Lab;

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
    let events = lab.git(
        &lab.repo(),
        &["config", "--get-all", "aigit.bigfile.events"],
    );
    assert_eq!(
        events,
        "version\nconflict_found\nconflict_cleared\nenqueued\nlanded\nmain_advanced\nclosed"
    );
    lab.git(
        &lab.repo(),
        &["config", "--unset-all", "aigit.bigfile.events"],
    );
    let state = lab.data_dir().join("bigfile/state.json");
    let before = std::fs::read(&state).ok();
    lab.on_event(&[serde_json::json!({"kind":"dir_connected", "seq":900001})]);
    assert_eq!(std::fs::read(&state).ok(), before);
    assert_eq!(lab.bigfile(&["install", "--json"]).json["changed"], true);
    assert_eq!(
        lab.git(
            &lab.repo(),
            &["config", "--get-all", "aigit.bigfile.events"]
        ),
        events
    );
    assert_eq!(lab.status()["installed"], true);

    let off_text = lab.bigfile(&["uninstall"]);
    assert_eq!(off_text.code, 0, "{}", off_text.err);
    assert_eq!(
        lab.git_try(
            &lab.repo(),
            &["config", "--get-all", "aigit.bigfile.events"]
        )
        .code,
        1
    );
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

#[test]
fn status_without_data_dir_is_readonly() {
    let repo = common::TestRepo::new("aigit-bigfile-it", "status-ro", common::bigfile_bin());
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(
        !repo.data_dir().exists(),
        "fresh git repo has no .git/aigit"
    );

    let r = repo.exec(
        common::bigfile_bin(),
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
        "readonly status must not create .git/aigit or bigfile dir"
    );

    // 即使 .git/aigit/ 已存在（但 bigfile/ 不存在），只读 status 也不得在下面新建任何东西。
    std::fs::create_dir_all(repo.data_dir()).unwrap();
    let r2 = repo.exec(
        common::bigfile_bin(),
        &repo.repo,
        &["status", "--json"],
        &[],
        None,
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["ok"], true, "{}", r2.out);
    assert_eq!(
        std::fs::read_dir(repo.data_dir()).unwrap().count(),
        0,
        "readonly status must not create anything under .git/aigit/"
    );
}

#[test]
fn help_matches_install_config() {
    let repo = common::TestRepo::new("aigit-bigfile-it", "help-reg", common::bigfile_bin());
    repo.link_bin(common::bigfile_bin(), "aigit-bigfile");
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    repo.init_aigit();
    let added = aigit_test_kit::assert_help_matches_install_config(
        &repo,
        common::bigfile_bin(),
        Some("bigfile"),
        &["aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/bigfile.md",
        &["aigit bigfile install"],
        &added,
        &["aigit."],
    );
}

#[test]
fn partial_plugin_remove_is_reported_by_status() {
    let lab = Lab::new("partial-reg");
    assert_eq!(lab.status()["installed"], true);

    lab.aigit(&lab.repo(), &["plugin", "remove", "bigfile", "--status"]);
    let st = lab.status();
    assert_eq!(st["installed"], false, "{st}");
    assert_eq!(st["registration"]["any"], true, "{st}");
    assert_eq!(
        st["registration"]["missing"],
        serde_json::json!(["aigit.status"]),
        "{st}"
    );
    let text = lab.bigfile(&["status"]).out;
    assert!(
        text.contains("登记不全")
            && text.contains("aigit.status")
            && text.contains("aigit bigfile install"),
        "{text}"
    );
}
