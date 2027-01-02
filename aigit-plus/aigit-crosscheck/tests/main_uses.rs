//! 名字交叉检查对称的一种：用名字的一方先落地，删名字的一方还在途。

use crate::common::{Lab, MAIN};
use serde_json::Value;
use std::path::Path;

/// a 删掉 `old_helper`；b 新写了对它的调用并先落地。给出 (a, b) 的改动号。
fn user_lands_first(lab: &Lab, a: &Path, b: &Path) -> (String, String) {
    lab.write(a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(a);
    lab.write(b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(b);
    lab.land(b);
    (ca, cb)
}

fn version_of(lab: &Lab, dir: &Path) -> String {
    let st = lab.aigit(dir, &["status"]);
    st["status"]["version"]["commit"]
        .as_str()
        .unwrap_or_else(|| panic!("no version: {st}"))
        .to_string()
}

fn assert_deleter_hit(h: &Value, ca: &str, cb: &str) {
    assert_eq!(h["kind"], "name", "{h}");
    assert_eq!(h["key"], "old_helper", "{h}");
    assert_eq!(h["change"], ca, "命中记在删的一方：{h}");
    assert_eq!(h["other"], cb, "另一方是主干上加了用法的那次落地：{h}");
    assert_eq!(h["other_landed"], true, "{h}");
    assert_eq!(h["deletes"], true, "{h}");
    assert_eq!(h["at"]["file"], "src/lib.rs", "挂在删掉名字的文件上：{h}");
    assert_eq!(h["other_at"]["file"], "src/extra.rs", "{h}");
    assert_eq!(h["other_at"]["line"], 2, "{h}");
    assert_eq!(h["within"], "code", "{h}");
}

#[test]
fn deleter_in_flight_is_told_to_fix_main_use() {
    let lab = Lab::new("mainuse-told");
    lab.install_mock_agent();
    let a = lab.connect("a");
    let b = lab.connect("b");
    let (ca, cb) = user_lands_first(&lab, &a, &b);
    lab.check();

    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_deleter_hit(&hits[0], &ca, &cb);
    let text = hits[0]["text"].as_str().unwrap();
    assert!(text.contains("src/extra.rs:2"), "{text}");

    // 要它办的事，挂在 src/lib.rs 上，写明看的是 a 的哪一版。
    let log = lab.agent_log();
    // macOS exposes the temporary directory through both `/var` and
    // `/private/var`.  The child process reports the canonical spelling.
    let a_key = a.canonicalize().unwrap();
    let b_key = b.canonicalize().unwrap();
    assert!(log.contains(&format!("cwd={}", a_key.display())), "{log}");
    assert!(
        crate::common::notice(
            &log,
            None,
            "aigit-crosscheck:todo:src/lib.rs",
            "act",
            "src/lib.rs"
        ),
        "{log}"
    );
    assert!(
        log.contains(r#""check":true"#)
            && lab.checked_version("aigit-crosscheck:todo:src/lib.rs", &version_of(&lab, &a)),
        "{log}"
    );
    assert!(!log.contains(&format!("cwd={}", b_key.display())), "{log}");
}

#[test]
fn hit_goes_away_after_deleter_syncs_and_fixes() {
    let lab = Lab::new("mainuse-fixed");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let (ca, cb) = user_lands_first(&lab, &a, &b);
    lab.check();
    assert_eq!(lab.active().len(), 1);

    // 只跟上主干、没改那一行：照样会坏。
    lab.aigit(&a, &["sync"]);
    assert!(a.join("src/extra.rs").is_file());
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_deleter_hit(&hits[0], &ca, &cb);

    // 把主干上的用法一起改掉：命中没了。
    lab.write(&a, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    lab.publish(&a);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
    let st = lab.status();
    assert_eq!(st["hits"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["hits"][0]["active"], false, "{st}");
}

#[test]
fn other_uses_of_the_name_mean_it_is_not_gone() {
    let lab = Lab::new("mainuse-still-there");
    // a 开始之前主干上就有一处用法：a 删了定义，树里名字还在，不算整个删掉
    // （那是 a 自己没删干净，不是和主干新写的行撞上）。
    let c = lab.connect("c");
    lab.write(&c, "src/other.rs", "fn other() {\n    old_helper();\n}\n");
    lab.publish(&c);
    lab.land(&c);
    let a = lab.connect("a");
    let b = lab.connect("b");
    user_lands_first(&lab, &a, &b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn same_record_goes_on_when_user_lands() {
    let lab = Lab::new("mainuse-same-record");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    lab.check();
    let before = lab.active();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["change"], cb.as_str(), "两方都在途时记在用的一方");
    assert_eq!(before[0]["deletes"], false);

    lab.land(&b);
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(
        hits.len(),
        1,
        "同一条记录接着走，不是旧的没了、新的出现：{st}"
    );
    assert_eq!(hits[0]["active"], true, "{st}");
    assert_deleter_hit(&hits[0], &ca, &cb);
    assert_eq!(hits[0]["first_seen"], before[0]["first_seen"], "{st}");
}

#[test]
fn status_blames_the_deleters_landing() {
    let lab = Lab::new("mainuse-blamed");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let (ca, _) = user_lands_first(&lab, &a, &b);
    lab.check();
    assert_eq!(lab.active().len(), 1);

    // 删的一方照样落地，主干测试坏在这次落地上。
    let a_landing = lab.land(&a);
    let note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {a_landing}",
        &a_landing[..8]
    );
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, MAIN],
    );
    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["change"], ca.as_str(), "{st}");
    assert_eq!(h["landing"], a_landing.as_str(), "{st}");
    assert_eq!(h["tests"], "fail", "{st}");
    assert_eq!(h["blamed"], true, "{st}");
    assert_eq!(st["summary"]["blamed"], 1, "{st}");
    assert_eq!(st["summary"]["blamed_landings"], 1, "{st}");
    assert!(
        st["summary"]["missed"].as_array().unwrap().is_empty(),
        "事先命中了，不算 missed：{st}"
    );
    assert_eq!(st["summary"]["by_within"]["code"]["blamed"], 1, "{st}");
}

#[test]
fn main_doc_mention_does_not_hide_main_code_use() {
    let lab = Lab::new("mainuse-doc-priority");
    lab.install_mock_agent();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(&a);
    // 主干同时新增 docs/api.md（字典序在前）和 src/caller.rs，文档不能遮蔽代码调用。
    lab.write(&b, "docs/api.md", "See old_helper.\n");
    lab.write(&b, "src/caller.rs", "fn caller() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    lab.land(&b);

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["change"], ca.as_str(), "{hits:?}");
    assert_eq!(hits[0]["other"], cb.as_str(), "{hits:?}");
    assert_eq!(hits[0]["other_at"]["file"], "src/caller.rs", "{hits:?}");
    assert_eq!(hits[0]["within"], "code", "{hits:?}");
    let log = lab.agent_log();
    let a_key = a.canonicalize().unwrap();
    assert!(
        crate::common::notice(
            &log,
            Some(&a_key),
            "aigit-crosscheck:todo:src/lib.rs",
            "act",
            "src/lib.rs"
        ),
        "主干文档提及不能吞掉删名方的 --todo：{log}"
    );
}
