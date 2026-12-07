//! 和落地之后测试的结果对照；接事件；提示开关默认关。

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
    let (a_landing, b_landing) = break_main(&lab);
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
    // 测试怪到了 a 的落地，但 a 没有命中：算没挑出来。
    let note = format!("tests: fail\n- all：失败，源自 {}", &a_landing[..8]);
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, &a_landing],
    );
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["tests"], "pass", "{st}");
    assert_eq!(h["blamed"], false);
    assert_eq!(st["summary"]["missed"][0], a_landing.as_str());
}

#[test]
fn checks_on_events_after_install() {
    let lab = Lab::new("status-events");
    let r = lab.early(&["install"]);
    assert_eq!(r["installed"], true);
    assert_eq!(lab.early(&["install"])["already"], true);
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
    lab.early(&["uninstall"]);
    assert_eq!(lab.status()["installed"], false);
}

#[test]
fn tell_is_off_by_default() {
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
    assert_eq!(lab.status()["tell"], false);
    assert_eq!(lab.agent_log(), "");

    // 打开开关才说，说给用了被删名字的那个目录。
    lab.git(&lab.repo(), &["config", "aigit-early.tell", "true"]);
    lab.check();
    let log = lab.agent_log();
    assert!(log.contains("tell --dir"), "{log}");
    assert!(log.contains(b.to_str().unwrap()), "{log}");
    assert!(log.contains("--key aigit-early"), "{log}");
    assert!(log.contains("old_helper"), "{log}");
    assert!(
        !log.contains("--interrupt"),
        "删的一方还没落地，只夹带：{log}"
    );
}
