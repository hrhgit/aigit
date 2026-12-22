//! 核实规则三：说到别的目录时写目录名和改动短号（四处文字 + 先扩后收附注），
//! 主干那边写“主干的 <提交短号>”，JSON 命中条目带 `dir`、`change`、`other_dir`、`other_commit`。

mod common;
use common::{Lab, next_second};
use std::path::Path;

fn wire_path(dir: &Path) -> String {
    dir.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn told_text_for(lab: &Lab, dir: &Path) -> String {
    // macOS exposes temporary paths through both `/var` and `/private/var`.
    // The child process reports the canonical spelling in `$PWD`.
    let cwd = format!("cwd={} ", wire_path(dir));
    format!("\n{}", lab.agent_log())
        .rsplit("\ncwd=")
        .map(|e| format!("cwd={e}"))
        .find(|e| e.starts_with(&cwd) && e.contains("--text"))
        .unwrap_or_default()
}

#[test]
fn name_hit_names_peer_dir_and_change_then_main_commit() {
    let lab = Lab::new("peer-name");
    lab.install_mock_agent();
    let uprole = lab.connect("uprole");
    let upwire = lab.connect("upwire");

    lab.write(&uprole, "src/lib.rs", "pub fn keep_me() {}\n");
    let c_uprole = lab.publish(&uprole);
    lab.write(
        &upwire,
        "src/extra.rs",
        "fn extra() {\n    old_helper();\n}\n",
    );
    let c_upwire = lab.publish(&upwire);

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{}", lab.status());
    assert_eq!(hits[0]["change"], c_upwire.as_str());
    assert_eq!(hits[0]["dir"], wire_path(&upwire));
    assert_eq!(hits[0]["other"], c_uprole.as_str());
    assert_eq!(hits[0]["other_dir"], wire_path(&uprole));
    assert!(hits[0]["other_commit"].is_null());

    let peer = format!("目录 uprole（{}）", &c_uprole[..8]);
    let msg = told_text_for(&lab, &upwire);
    assert!(msg.contains(&peer), "应指明删除方目录与改动短号：{msg}");
    assert!(
        !msg.contains("另一个并行工作目录"),
        "不应再模糊写“另一个并行工作目录”：{msg}"
    );

    let landing = lab.land(&uprole);
    lab.check();
    let hits2 = lab.active();
    assert_eq!(hits2.len(), 1, "{}", lab.status());
    assert_eq!(hits2[0]["other_commit"], landing.as_str());
    assert_eq!(hits2[0]["dir"], wire_path(&upwire));

    let main_tag = format!("主干的 {}", &landing[..8]);
    let msg2 = told_text_for(&lab, &upwire);
    assert!(msg2.contains(&main_tag), "主干那边应写主干提交短号：{msg2}");
}

#[test]
fn signature_hit_and_widen_note_name_peer_dir_then_main_commit() {
    let lab = Lab::new("peer-sig");
    lab.install_mock_agent();
    let uprole = lab.connect("uprole");
    let upwire = lab.connect("upwire");

    lab.write(
        &uprole,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me(n: u32) {\n    let _ = n;\n}\n",
    );
    lab.write(&uprole, "src/main.rs", "fn main() {\n    keep_me(1);\n}\n");
    let c_uprole = lab.publish(&uprole);

    lab.write(&upwire, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    let c_upwire = lab.publish(&upwire);

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{}", lab.status());
    assert_eq!(hits[0]["dir"], wire_path(&upwire));
    assert_eq!(hits[0]["other_dir"], wire_path(&uprole));

    let uprole_tag = format!("目录 uprole（{}）", &c_uprole[..8]);
    let upwire_tag = format!("目录 upwire（{}）", &c_upwire[..8]);
    let msg_user = told_text_for(&lab, &upwire);
    assert!(msg_user.contains(&uprole_tag), "{msg_user}");
    assert!(!msg_user.contains("另一个并行工作目录"), "{msg_user}");

    let msg_changer = told_text_for(&lab, &uprole);
    assert!(
        msg_changer.contains(&upwire_tag) && msg_changer.contains("src/extra.rs:2"),
        "先扩后收附注应写明调用方目录、改动短号与位置：{msg_changer}"
    );
    assert!(!msg_changer.contains("另一个并行工作目录"), "{msg_changer}");

    // upwire 先落地：改签名方 uprole 收到“主干的 <提交短号>”。
    let landing = lab.land(&upwire);
    lab.check();
    let hits2 = lab.active();
    assert_eq!(hits2.len(), 1, "{}", lab.status());
    assert_eq!(hits2[0]["deletes"], true);
    assert_eq!(hits2[0]["dir"], wire_path(&uprole));
    assert_eq!(hits2[0]["other_commit"], landing.as_str());

    let msg_main = told_text_for(&lab, &uprole);
    assert!(
        msg_main.contains(&format!("主干的 {}", &landing[..8])),
        "{msg_main}"
    );
}

#[test]
fn unique_hit_names_peer_dir_and_change_then_main_commit() {
    let lab = Lab::new("peer-unique");
    lab.install_mock_agent();
    let r = lab.repo();
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.mig.paths",
            "migrations/*.sql",
        ],
    );
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.mig.pattern",
            r"^migrations/(\d+)_",
        ],
    );
    lab.git(&r, &["config", "aigit-crosscheck.unique.mig.in", "path"]);

    let uprole = lab.connect("uprole");
    let upwire = lab.connect("upwire");
    lab.write(&uprole, "migrations/0002_a.sql", "create table a;\n");
    let c_uprole = lab.publish(&uprole);
    next_second();
    lab.write(&upwire, "migrations/0002_b.sql", "create table b;\n");
    let c_upwire = lab.publish(&upwire);

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{}", lab.status());
    assert_eq!(hits[0]["change"], c_upwire.as_str());
    assert_eq!(hits[0]["dir"], wire_path(&upwire));
    assert_eq!(hits[0]["other"], c_uprole.as_str());
    assert_eq!(hits[0]["other_dir"], wire_path(&uprole));

    let msg = told_text_for(&lab, &upwire);
    assert!(
        msg.contains(&format!("目录 uprole（{}）", &c_uprole[..8])),
        "{msg}"
    );
    assert!(!msg.contains("另一个并行工作目录"), "{msg}");

    let landing = lab.land(&uprole);
    lab.check();
    let hits2 = lab.active();
    assert_eq!(hits2.len(), 1, "{}", lab.status());
    assert_eq!(hits2[0]["other_commit"], landing.as_str());

    let msg2 = told_text_for(&lab, &upwire);
    assert!(
        msg2.contains(&format!("主干的 {}", &landing[..8])),
        "{msg2}"
    );
}
