//! 和落地之后测试的结果对照；接事件；提示开关默认开。

use crate::common::{self, Lab, MAIN};
use std::path::Path;

fn wire_path(dir: &Path) -> String {
    dir.canonicalize().unwrap().to_string_lossy().into_owned()
}

/// a 删掉 `old_helper`，b 还在用；a 先落地，b 再落地。
fn break_main(lab: &Lab) -> (String, String) {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.check();
    let a_landing = lab.land(&a);
    let b_landing = lab.land(&b);
    (a_landing, b_landing)
}

#[test]
fn blamed_test_failure_shows_on_hit() {
    let lab = Lab::new("status-blamed");
    let (_, landing) = break_main(&lab);
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["landing"], landing.as_str(), "{st}");
    assert!(h["tests"].is_null());
    assert!(h["lead_secs"].as_i64().unwrap() >= 0);

    // aigit-test 测了主干，失败怪到 b 的那次落地。
    let note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {landing}",
        &landing[..8]
    );
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, MAIN],
    );
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["tests"], "fail", "{st}");
    assert_eq!(h["blamed"], true);
    assert_eq!(st["summary"]["landed"], 1);
    assert_eq!(st["summary"]["failed"], 1);
    assert_eq!(st["summary"]["blamed"], 1);
    assert_eq!(st["summary"]["blamed_landings"], 1);
    assert!(st["summary"]["missed"].as_array().unwrap().is_empty());
}

#[test]
fn passing_tests_and_missed_breaks() {
    let lab = Lab::new("status-pass");
    let (_, b_landing) = break_main(&lab);
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: pass",
            &b_landing,
        ],
    );
    // 另一个没有任何命中的改动 c 落地后测试坏了：算事先没挑出来（missed）。
    let c = lab.connect("c");
    lab.write(&c, "notes.txt", "unrelated\n");
    lab.publish(&c);
    let c_landing = lab.land(&c);
    let note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {c_landing}",
        &c_landing[..8]
    );
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, &c_landing],
    );
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["tests"], "pass", "{st}");
    assert_eq!(h["blamed"], false);
    assert_eq!(st["summary"]["missed"][0], c_landing.as_str());
}

#[test]
fn blamed_when_user_lands_first_and_deleter_breaks_main() {
    let lab = Lab::new("status-other-blamed");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    lab.check();

    // 用名字的一方 b 先落地，主干此时测试通过。
    let b_landing = lab.land(&b);
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: pass",
            &b_landing,
        ],
    );
    // 删名字的一方 a 后落地，主干测试坏在 a 这次落地。
    let a_landing = lab.land(&a);
    let note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {a_landing}",
        &a_landing[..8]
    );
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, &a_landing],
    );

    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["change"], cb.as_str(), "{st}");
    assert_eq!(h["other"], ca.as_str(), "{st}");
    assert_eq!(h["landing"], b_landing.as_str(), "{st}");
    assert_eq!(h["tests"], "pass", "{st}");
    assert_eq!(h["other_landing"], a_landing.as_str(), "{st}");
    assert_eq!(h["other_tests"], "fail", "{st}");
    assert!(h["other_lead_secs"].as_i64().unwrap() >= 0, "{st}");
    assert_eq!(h["blamed"], true, "{st}");
    assert_eq!(st["summary"]["blamed"], 1, "{st}");
    assert_eq!(st["summary"]["blamed_landings"], 1, "{st}");
    assert!(
        st["summary"]["missed"].as_array().unwrap().is_empty(),
        "两方命中已覆盖 a 的落地，不应算 missed：{st}"
    );
    assert_eq!(st["summary"]["by_within"]["code"]["hits"], 1, "{st}");
    assert_eq!(st["summary"]["by_within"]["code"]["tested"], 1, "{st}");
    assert_eq!(st["summary"]["by_within"]["code"]["blamed"], 1, "{st}");
}

#[test]
fn checks_on_events_after_install() {
    let lab = Lab::new("status-events");
    let r = lab.crosscheck(&["install"]);
    assert_eq!(r["installed"], true);
    let kinds = lab.git(
        &lab.repo(),
        &["config", "--get-all", "aigit.crosscheck.events"],
    );
    assert_eq!(
        kinds.lines().collect::<Vec<_>>(),
        ["version", "landed", "main_advanced", "reverted", "closed"]
    );
    assert_eq!(r["changed"], true);
    assert!(r.get("already").is_none(), "{r}");
    let r2 = lab.crosscheck(&["install"]);
    assert_eq!(r2["installed"], true);
    assert_eq!(r2["changed"], false);
    assert_eq!(lab.status()["installed"], true);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.wait_until("event delivered", || {
        lab.aigit(&lab.repo(), &["plugin", "run"]);
        lab.active().len() == 1
    });
    let u1 = lab.crosscheck(&["uninstall"]);
    assert_eq!(u1["installed"], false);
    assert_eq!(u1["changed"], true);
    let u2 = lab.crosscheck(&["uninstall"]);
    assert_eq!(u2["installed"], false);
    assert_eq!(u2["changed"], false);
    assert_eq!(lab.status()["installed"], false);
}

#[test]
fn tell_is_on_by_default() {
    let lab = Lab::new("status-tell");
    lab.install_mock_agent();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.check();
    assert_eq!(lab.active().len(), 1);
    assert_eq!(lab.status()["tell"], true);

    // 不写配置就说，经 -C 切到用了被删名字的那个目录，按文件分键挂在用到名字的文件上。
    let log = lab.agent_log();
    assert!(log.contains(&format!("cwd={}", wire_path(&b))), "{log}");
    assert!(
        crate::common::notice(
            &log,
            None,
            "aigit-crosscheck:note:src/extra.rs",
            "read",
            "src/extra.rs"
        ),
        "{log}"
    );
    assert!(log.contains("old_helper"), "{log}");
    assert!(
        !log.contains(r#""need":"act""#),
        "删的一方还没落地，只附注：{log}"
    );

    // 删的一方落地后再查：升级为 todo 键并带上 --todo 和 --paths-from -，同时撤掉旧 note 键。
    lab.land(&a);
    lab.check();
    let log = lab.agent_log();
    assert!(
        crate::common::notice(
            &log,
            None,
            "aigit-crosscheck:todo:src/extra.rs",
            "act",
            "src/extra.rs"
        ),
        "另一方落地后要加 --todo：{log}"
    );
    assert!(
        crate::common::notice(
            &log,
            None,
            "aigit-crosscheck:note:src/extra.rs",
            "recall",
            ""
        ),
        "升级为 todo 后应撤掉同文件旧 note 键：{log}"
    );

    // 关掉开关时撤掉先前发过的提醒并清空已提醒记录，之后再查不再调用 aigit-agent。
    lab.git(&lab.repo(), &["config", "aigit-crosscheck.tell", "false"]);
    lab.check();
    let after_off = lab.agent_log();
    let delta = &after_off[log.len()..];
    assert!(
        crate::common::notice(
            &delta,
            None,
            "aigit-crosscheck:todo:src/extra.rs",
            "recall",
            ""
        ),
        "关闭开关应撤掉旧提醒：{delta}"
    );
    assert!(!delta.contains("args=say"), "{delta}");
    lab.check();
    assert_eq!(lab.agent_log(), after_off, "清空后再次检查不应再发任何调用");
    assert_eq!(lab.status()["tell"], false);
}

#[test]
fn status_never_invokes_aigit_test_and_reads_notes_only() {
    let lab = Lab::new("status-no-nested-test");
    let (_, landing) = break_main(&lab);
    // 装一个若被调用就会留下痕迹的假 aigit-test：crosscheck status 不得嵌套调用它。
    let called = lab.root.join("test-was-called");
    let mock_bin = lab.root.join("bin").join("aigit-test");
    std::fs::write(
        &mock_bin,
        format!(
            "#!/bin/sh\necho called > '{}'\nprintf '{{\"ok\":true,\"failures\":[{{\"state\":\"failing\",\"culprit\":{{\"commit\":\"{landing}\"}}}}],\"alarms\":[]}}'\n",
            called.display()
        ),
    )
    .unwrap();
    let _ = std::process::Command::new("chmod")
        .arg("+x")
        .arg(&mock_bin)
        .status();

    let st = lab.status();
    assert!(
        !called.exists(),
        "crosscheck status 不应嵌套调用 aigit test status"
    );
    assert_eq!(st["hits"][0]["blamed"], false, "{st}");

    // 写入结构化 culprit 行后，仅靠 refs/notes/aigit 即可归因，仍不调用 aigit-test。
    let note = format!("tests: fail\n- all：失败\nculprit: {landing}");
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, MAIN],
    );
    let st = lab.status();
    assert!(!called.exists(), "读 notes 归因时也不得调用 aigit test");
    assert_eq!(st["hits"][0]["tests"], "fail", "{st}");
    assert_eq!(st["hits"][0]["blamed"], true, "{st}");
    assert_eq!(st["summary"]["blamed"], 1);
    assert_eq!(st["summary"]["blamed_landings"], 1);
    assert!(st["summary"]["missed"].as_array().unwrap().is_empty());
}

#[test]
fn blamed_from_structured_culprit_note_without_chinese() {
    let lab = Lab::new("status-structured-note");
    let (_, landing) = break_main(&lab);
    let note = format!("tests: fail\nculprit: {}", &landing[..10]);
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, MAIN],
    );
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["tests"], "fail", "{st}");
    assert_eq!(h["blamed"], true, "应识别非中文结构化 culprit 字段：{st}");
    assert_eq!(st["summary"]["blamed"], 1);
}

#[test]
fn comments_strings_and_docs_do_not_trigger_tell_alerts() {
    let lab = Lab::new("status-within-filter");
    lab.install_mock_agent();
    let r = lab.repo();
    lab.write(&r, "src/lib.c", "void old_helper(void);\n");
    lab.write(&r, "docs/ref.md", "See old_helper.\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "seed c and md"]);
    lab.aigit(&r, &["status"]);

    let del = lab.connect("del");
    let c_comment = lab.connect("comment");
    let c_string = lab.connect("string");
    let c_doc = lab.connect("doc");

    lab.write(&del, "src/lib.c", "void keep_me(void);\n");
    lab.write(&del, "docs/ref.md", "See keep_me.\n");
    lab.publish(&del);
    lab.write(&c_comment, "src/a.c", "// old_helper\n");
    lab.publish(&c_comment);
    lab.write(&c_string, "src/b.c", "const char *s = \"old_helper\";\n");
    lab.publish(&c_string);
    lab.write(&c_doc, "docs/guide.md", "See old_helper for details.\n");
    lab.publish(&c_doc);
    lab.land(&del);

    lab.check();
    // 仍记在 status 里供统计，但绝不发 --todo / tell 提醒打断 agent。
    assert_eq!(lab.active().len(), 3, "{}", lab.status());
    assert!(
        lab.agent_log().is_empty(),
        "注释/字符串/文档命中不应触发 tell 提醒：{}",
        lab.agent_log()
    );
}

#[test]
fn fix_retries_without_another_check_and_updates_status() {
    let lab = Lab::new("retry-without-check");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/use.rs", "fn call() { old_helper(); }\n");
    lab.publish(&b);
    lab.check();
    assert_eq!(lab.status()["held"][0]["reason"], "no_agent");
    lab.install_mock_agent();
    for _ in 0..2 {
        lab.aigit(&lab.repo(), &["fix", "_tick"]);
    }
    assert_eq!(lab.agent_log().matches("args=say").count(), 1);
    assert_eq!(lab.status()["held"], serde_json::json!([]));
}

#[test]
fn failed_tell_does_not_clear_prior_reminder() {
    let lab = Lab::new("status-tell-fail");
    lab.install_mock_agent();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.check();
    let before = lab.agent_log();
    assert!(before.contains("args=say"), "{before}");

    // 模拟一次 tell 失败：绝不能顺手发 --clear 抹掉之前有效的提醒。
    lab.install_failing_tell_mock_agent();
    lab.land(&a);
    lab.check();
    let after = lab.agent_log();
    let delta = &after[before.len()..];
    assert!(delta.contains("args=say"), "{delta}");
    assert!(
        !delta.contains("args=recall"),
        "单次 tell 失败不应误发 --clear：{delta}"
    );
}

#[test]
fn dash_c_works_even_when_git_dir_env_is_set() {
    let lab = Lab::new("status-dash-c");
    let other = lab.root.join("other-repo");
    std::fs::create_dir_all(&other).unwrap();
    lab.git(&other, &["init", "-q", "-b", "main"]);
    let other_git_dir = other.join(".git");
    let aigit_exe = common::aigit_bin().to_str().unwrap();
    let envs = [
        ("GIT_DIR", other_git_dir.to_str().unwrap()),
        ("AIGIT_EXE", aigit_exe),
    ];
    let res = lab.crosscheck_with_env(
        &other,
        &["-C", lab.repo().to_str().unwrap(), "status", "--json"],
        &envs,
    );
    assert_eq!(res["ok"], true, "{res}");
    // 确认查到的是 lab.repo() 而不是 other-repo（lab.repo 没登记但有主干，check 也能正常跑）。
    let chk = lab.crosscheck_with_env(
        &other,
        &["-C", lab.repo().to_str().unwrap(), "check", "--json"],
        &envs,
    );
    assert_eq!(chk["ok"], true, "{chk}");
    assert!(
        chk["main"].as_str().is_some(),
        "-C 应指向目标仓库而不是 GIT_DIR：{chk}"
    );
}

#[test]
fn retest_pass_overrides_earlier_fail_and_ignores_flaky_without_culprit() {
    let lab = Lab::new("status-retest-override");
    let (_, b_landing) = break_main(&lab);
    // 先写失败带归因，再追加另一插件的 lint: ok，结果仍按 tests 来源最后一段算 fail+blamed。
    let fail_note = format!("tests: fail\n- all：失败\nculprit: {b_landing}");
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            &fail_note,
            &b_landing,
        ],
    );
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "lint: ok",
            &b_landing,
        ],
    );
    let st = lab.status();
    assert_eq!(st["hits"][0]["tests"], "fail", "{st}");
    assert_eq!(st["hits"][0]["blamed"], true, "{st}");

    // 同一提交重测通过后追加 tests: pass：不能再按早先的 tests: fail 判失败或归因。
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: pass (all)",
            &b_landing,
        ],
    );
    let st = lab.status();
    assert_eq!(st["hits"][0]["tests"], "pass", "{st}");
    assert_eq!(
        st["hits"][0]["blamed"], false,
        "重测通过后早先失败的归因不应残留：{st}"
    );
    assert_eq!(st["summary"]["blamed"], 0, "{st}");
    assert_eq!(st["summary"]["blamed_landings"], 0, "{st}");

    // 时好时坏（不带 culprit: 行）不计为失败归因。
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: fail\n- unit：时好时坏（不怪任何落地）",
            &b_landing,
        ],
    );
    let st = lab.status();
    assert_eq!(st["hits"][0]["tests"], "fail", "{st}");
    assert_eq!(st["hits"][0]["blamed"], false, "flaky 不应归因：{st}");
    assert_eq!(st["summary"]["blamed_landings"], 0, "{st}");
}

#[test]
fn doc_and_comment_mentions_do_not_hide_real_code_use() {
    let lab = Lab::new("status-doc-priority");
    lab.install_mock_agent();
    let r = lab.repo();
    lab.write(&r, "src/lib.c", "void old_helper(void);\n");
    lab.write(&r, "docs/ref.md", "See old_helper.\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "seed c and md"]);
    lab.aigit(&r, &["status"]);

    let del = lab.connect("del");
    let b = lab.connect("b");
    let c = lab.connect("c");

    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.write(&del, "src/lib.c", "void keep_me(void);\n");
    lab.write(&del, "docs/ref.md", "See keep_me.\n");
    lab.publish(&del);
    // docs/ 字典序在 src/ 之前，不能遮蔽 src/extra.rs 里的真实代码调用。
    lab.write(&b, "docs/guide.md", "Mentions old_helper in docs.\n");
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    // 非图文件里第 1 行是注释、第 2 行是真实代码调用，注释不能遮蔽代码行。
    lab.write(&c, "src/app.c", "// calls old_helper\nold_helper();\n");
    let cc = lab.publish(&c);
    lab.land(&del);

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 2, "{hits:?}");
    let hb = hits.iter().find(|h| h["change"] == cb.as_str()).unwrap();
    assert_eq!(hb["at"]["file"], "src/extra.rs", "{hb}");
    assert_eq!(hb["within"], "code", "{hb}");
    let hc = hits.iter().find(|h| h["change"] == cc.as_str()).unwrap();
    assert_eq!(hc["at"]["file"], "src/app.c", "{hc}");
    assert_eq!(hc["at"]["line"], 2, "{hc}");
    assert_eq!(hc["within"], "code", "{hc}");

    let log = lab.agent_log();
    assert!(
        crate::common::notice(
            &log,
            Some(&b.canonicalize().unwrap()),
            "aigit-crosscheck:todo:src/extra.rs",
            "act",
            "src/extra.rs"
        ),
        "文档提及不能吞掉真实代码调用的 --todo：{log}"
    );
    assert!(
        crate::common::notice(
            &log,
            Some(&c.canonicalize().unwrap()),
            "aigit-crosscheck:todo:src/app.c",
            "act",
            "src/app.c"
        ),
        "前置注释不能吞掉后续代码行的 --todo：{log}"
    );
}

#[test]
fn clear_told_retries_after_transient_agent_failure() {
    let lab = Lab::new("status-clear-retry");
    lab.install_mock_agent();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.check();
    assert!(lab.agent_log().contains("args=say"));

    // 关掉开关且 aigit-agent 临时失败：不应丢失待撤回目录。
    lab.git(&lab.repo(), &["config", "aigit-crosscheck.tell", "false"]);
    lab.install_always_failing_mock_agent();
    let before_fail = lab.agent_log();
    lab.check();
    let fail_delta = &lab.agent_log()[before_fail.len()..];
    assert!(fail_delta.contains("args=recall"), "{fail_delta}");

    // 恢复 aigit-agent 后下一次检查必须重试 --clear，成功后不再重复调。
    lab.install_mock_agent();
    let before_retry = lab.agent_log();
    lab.check();
    let retry_delta = &lab.agent_log()[before_retry.len()..];
    assert!(
        retry_delta.contains("args=recall"),
        "临时失败后应保留待撤回目录并在下次重试：{retry_delta}"
    );
    let after_retry = lab.agent_log();
    lab.check();
    assert_eq!(lab.agent_log(), after_retry, "撤回成功后不应再重复调用");
}

#[test]
fn status_without_data_dir_is_readonly() {
    let repo = common::TestRepo::new("aigit-crosscheck-it", "status-ro", common::crosscheck_bin());
    repo.write(&repo.repo, "src/lib.rs", "pub fn demo() {}\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    let r = repo.exec(
        common::crosscheck_bin(),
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
    let lab = Lab::new("help-reg");
    let added = aigit_test_kit::assert_help_matches_install_config(
        &lab,
        common::crosscheck_bin(),
        Some("crosscheck"),
        &["aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/crosscheck.md",
        &["aigit crosscheck install"],
        &added,
        &["aigit."],
    );
}
