//! 和落地之后测试的结果对照；接事件；提示开关默认开。

mod common;
use common::{Lab, MAIN};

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
    let note = format!("tests: fail\n- all：失败，源自 {}", &landing[..8]);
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
    let note = format!("tests: fail\n- all：失败，源自 {}", &c_landing[..8]);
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
    let note = format!("tests: fail\n- all：失败，源自 {}", &a_landing[..8]);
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

    // 不写配置就说，经 -C 切到用了被删名字的那个目录，挂在用到名字的文件上。
    let log = lab.agent_log();
    assert!(log.contains(&format!("cwd={}", b.display())), "{log}");
    assert!(
        log.contains("args=tell --key aigit-crosscheck --path src/extra.rs --text"),
        "{log}"
    );
    assert!(log.contains("old_helper"), "{log}");
    assert!(!log.contains("--todo"), "删的一方还没落地，只附注：{log}");

    // 删的一方落地后再查：带上 --todo 和 --path。
    lab.land(&a);
    lab.check();
    let log = lab.agent_log();
    assert!(
        log.contains("args=tell --key aigit-crosscheck --todo --path src/extra.rs --text"),
        "另一方落地后要加 --todo：{log}"
    );

    // 关掉开关就不再说。
    lab.git(&lab.repo(), &["config", "aigit-crosscheck.tell", "false"]);
    lab.check();
    assert_eq!(lab.agent_log(), log);
    assert_eq!(lab.status()["tell"], false);
}
