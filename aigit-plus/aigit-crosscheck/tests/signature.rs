//! 签名版交叉检查和先扩后收的发现（`docs/plus/graph.md` 要测的第 4 条）：一个改动改了签名，另一个
//! 在途改动按旧签名新写了调用，两边各收到话、挂在对的文件上；改签名的一方先落地、后落地各一遍。

mod common;
use common::Lab;
use std::path::{Path, PathBuf};

const OLD_SIG: &str = "pub fn keep_me()";
const NEW_SIG: &str = "pub fn keep_me(times: u32)";

/// a 给 `keep_me` 加了参数（连同主干上已有的调用一起改）；b 在新文件里按旧签名新写了调用。
fn setup(lab: &Lab) -> (String, String, PathBuf, PathBuf) {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(
        &a,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me(times: u32) {\n    let _ = times;\n}\n",
    );
    lab.write(&a, "src/main.rs", "fn main() {\n    keep_me(1);\n}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    let cb = lab.publish(&b);
    (ca, cb, a, b)
}

fn sig_hits(lab: &Lab) -> Vec<serde_json::Value> {
    lab.active()
        .into_iter()
        .filter(|h| h["kind"] == "signature")
        .collect()
}

/// 对目录 `dir` 说过的全部记录（mock agent 日志里的每一条，可能跨多行）。
fn told_entries(lab: &Lab, dir: &Path) -> Vec<String> {
    let cwd = format!("cwd={} ", dir.display());
    let log = format!("\n{}", lab.agent_log());
    log.split("\ncwd=")
        .map(|e| format!("cwd={e}"))
        .filter(|e| e.starts_with(&cwd))
        .collect()
}

/// 对目录 `dir` 说的最后一句话（mock agent 日志里的最后一条）。
fn last_told(lab: &Lab, dir: &Path) -> String {
    told_entries(lab, dir)
        .into_iter()
        .last()
        .unwrap_or_default()
}

/// 对目录 `dir` 最后一次带 `--text` 的提醒（排除紧随其后的旧键 `--clear`）。
fn last_told_text(lab: &Lab, dir: &Path) -> String {
    told_entries(lab, dir)
        .into_iter()
        .rfind(|e| e.contains("--text"))
        .unwrap_or_default()
}

#[test]
fn both_in_flight_user_gets_note_changer_gets_warning() {
    let lab = Lab::new("sig-open");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["key"], "keep_me");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], false);
    assert_eq!(h["deletes"], false);
    assert_eq!(h["at"]["file"], "src/extra.rs");
    assert_eq!(h["at"]["line"], 2);
    assert_eq!(h["other_at"]["file"], "src/lib.rs");
    assert_eq!(h["old_signature"], OLD_SIG);
    assert_eq!(h["new_signature"], NEW_SIG);
    // 名字还在，不算“整个删掉”。
    assert!(
        lab.active().iter().all(|h| h["kind"] != "name"),
        "{}",
        lab.status()
    );

    // 用旧签名的一方：附注，挂在用的文件上。
    let told_b = last_told(&lab, &b);
    assert!(
        told_b.contains("tell --key aigit-crosscheck:note:src/extra.rs --paths-from - --text")
            && told_b.contains("stdin=src/extra.rs,"),
        "{told_b}"
    );
    assert!(told_b.contains("src/extra.rs:2"), "{told_b}");
    // 改签名的一方：警告，还有几个并行工作目录在用，先把旧的留着；挂在改签名的文件上，不泄露内部改动号。
    let told_a = last_told(&lab, &a);
    assert!(
        told_a.contains("tell --key aigit-crosscheck:note:src/lib.rs --paths-from - --text")
            && told_a.contains("stdin=src/lib.rs,"),
        "{told_a}"
    );
    assert!(told_a.contains("还有 1 个并行工作目录"), "{told_a}");
    assert!(
        !told_a.contains(&cb[..8]),
        "话术不应泄露内部改动号：{told_a}"
    );
    assert!(!told_a.contains("改动"), "话术不应出现内部术语：{told_a}");
    assert!(told_a.contains("先把旧的留着"), "{told_a}");

    // a 照做：新签名换个名字、旧的留着。签名没变了，两边的话都撤掉。
    lab.write(
        &a,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me() {}\npub fn keep_me_times(times: u32) {\n    let _ = times;\n}\n",
    );
    lab.write(&a, "src/main.rs", "fn main() {\n    keep_me_times(1);\n}\n");
    lab.publish(&a);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
    assert!(
        last_told(&lab, &a).contains("--clear"),
        "{}",
        lab.agent_log()
    );
    assert!(
        last_told(&lab, &b).contains("--clear"),
        "{}",
        lab.agent_log()
    );
}

#[test]
fn changer_lands_first_user_gets_todo() {
    let lab = Lab::new("sig-changer-first");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    lab.land(&a);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str(), "同一条记录，另一方认得出是 a：{h}");
    assert_eq!(h["other_landed"], true);
    let told_b = last_told_text(&lab, &b);
    assert!(
        told_b
            .contains("tell --key aigit-crosscheck:todo:src/extra.rs --todo --paths-from - --text")
            && told_b.contains("stdin=src/extra.rs,"),
        "{told_b}"
    );
    assert!(told_b.contains("git merge aigit/main"), "{told_b}");
    assert!(told_b.contains("按新签名修改"), "{told_b}");
    assert!(
        last_told(&lab, &b).contains("aigit-crosscheck:note:src/extra.rs --clear"),
        "升级成 todo 后应撤掉旧 note 键：{}",
        lab.agent_log()
    );

    // b 跟上主干、按新签名改了：不再命中。
    lab.aigit(&b, &["sync"]);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me(2);\n}\n");
    lab.publish(&b);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}

#[test]
fn user_lands_first_changer_gets_todo() {
    let lab = Lab::new("sig-user-first");
    lab.install_mock_agent();
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    lab.land(&b);
    lab.check();
    let hits = sig_hits(&lab);
    assert_eq!(hits.len(), 1, "{}", lab.status());
    let h = &hits[0];
    assert_eq!(h["change"], ca.as_str(), "改为记在改签名的一方：{h}");
    assert_eq!(h["other"], cb.as_str());
    assert_eq!(h["deletes"], true);
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "src/lib.rs");
    assert_eq!(h["other_at"]["file"], "src/extra.rs");
    assert_eq!(h["other_at"]["line"], 2);
    let told_a = last_told_text(&lab, &a);
    assert!(
        told_a.contains("tell --key aigit-crosscheck:todo:src/lib.rs --todo --paths-from - --text")
            && told_a.contains("stdin=src/lib.rs,"),
        "{told_a}"
    );
    assert!(told_a.contains("src/extra.rs:2"), "{told_a}");
    assert!(told_a.contains("git merge aigit/main"), "{told_a}");
    assert!(
        last_told(&lab, &a).contains("aigit-crosscheck:note:src/lib.rs --clear"),
        "升级成 todo 后应撤掉旧 note 键：{}",
        lab.agent_log()
    );

    // a 跟上主干，把主干上新写的调用一起改掉：不再命中。
    lab.aigit(&a, &["sync"]);
    lab.write(&a, "src/extra.rs", "fn extra() {\n    keep_me(3);\n}\n");
    lab.publish(&a);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}

#[test]
fn ambiguous_names_are_not_reported() {
    let lab = Lab::new("sig-ambiguous");
    let (_, _, _, b) = setup(&lab);
    // b 自己又定义了一个同名的：分不出调用的是哪个，不报。
    lab.write(&b, "src/other.rs", "pub fn keep_me() {}\n");
    lab.publish(&b);
    lab.check();
    assert!(sig_hits(&lab).is_empty(), "{}", lab.status());
}
