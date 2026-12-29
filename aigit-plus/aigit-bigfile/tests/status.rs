use crate::common::{Lab, lines};
use serde_json::json;
use std::fs;

#[test]
fn summaries_recheck_held_files_without_building_the_ranking() {
    let lab = Lab::new("status-summary");
    lab.config("aigit-bigfile.maxLines", "3");
    let a = lab.connect("a");
    lab.publish(&a, "file.rs", &lines("x", 5));
    let cache = lab.data_dir().join("bigfile/scan-cache.json");
    let _ = fs::remove_file(&cache);
    let summary = || lab.aigit(&a, &["bigfile", "status", "--summary", "--json"]);
    let first = summary();
    assert_eq!(first["held"].as_array().unwrap().len(), 1, "{first}");
    assert!(first.get("files").is_none());
    let all = lab.aigit(&a, &["status", "--json"]);
    let bigfile = all["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "bigfile")
        .unwrap();
    assert_eq!(bigfile["held"], first["held"]);
    assert!(!cache.exists());
    let full = lab.status();
    assert!(cache.is_file());
    assert!(full["files"].is_array());
    for field in [
        "ok",
        "installed",
        "registration",
        "held",
        "alarms",
        "recovered",
    ] {
        assert_eq!(first[field], full[field], "{field}");
    }
    lab.write(&a, "file.rs", "ok\n");
    assert_eq!(summary()["held"], json!([]));
}

#[test]
fn batched_settings_keep_last_value_and_list_resets() {
    let lab = Lab::new("status-config");
    for (key, value) in [
        ("warnLines", "8"),
        ("warnLines", ""),
        ("warnLines", "2"),
        ("docs", "*.old"),
        ("docs", ""),
        ("docs", "*.doc"),
        ("docs", "*.txt"),
        ("exclude", "*.old"),
        ("exclude", ""),
    ] {
        lab.config(&format!("aigit-bigfile.{key}"), value);
    }
    lab.config("aigit-bigfile.docWarnLines", "1");
    let a = lab.connect("a");
    lab.write(&a, "x.txt", "a\nb\n");
    lab.write(&a, "x.doc", "a\nb\n");
    lab.publish(&a, "x.old", "a\nb\nc\n");
    lab.land(&a);
    let full = lab.status();
    let rows = full["files"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{full}");
    for row in rows {
        let doc = row["path"] != "x.old";
        assert_eq!(row["doc"], doc);
        assert_eq!(row["warn"], if doc { 1 } else { 2 });
    }
}

#[cfg(unix)]
#[test]
fn next_main_only_recounts_changes_and_matches_a_fresh_scan() {
    use crate::common::{BIGFILE, aigit_bin};
    use aigit_plugin_kit::testing::test_path;
    let lab = Lab::new("incremental-main");
    lab.config("aigit-bigfile.warnLines", "2");
    lab.config("aigit-bigfile.docWarnLines", "10");
    let a = lab.connect("a");
    lab.write(&a, "keep.rs", &lines("keep", 6));
    lab.write(&a, "gone.rs", &lines("gone", 7));
    lab.write(&a, "smaller.rs", &lines("small", 5));
    lab.publish(&a, "move.rs", &lines("move", 8));
    lab.land(&a);
    assert_eq!(lab.status()["files"].as_array().unwrap().len(), 4);
    fs::remove_file(a.join("gone.rs")).unwrap();
    fs::rename(a.join("move.rs"), a.join("move.md")).unwrap();
    lab.write(&a, "smaller.rs", "ok\n");
    lab.publish(&a, "new.rs", &lines("new", 9));
    lab.land(&a);
    let git = aigit_plugin_kit::platform::on_path("git").unwrap();
    let bin = lab.root.join("wrapper");
    let log = lab.root.join("objects");
    lab.write_exec(
        bin.join("git"),
        &format!(
            r#"#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        ls-tree) echo ls-tree >> '{log}' ;;
        cat-file) tee -a '{log}' | '{git}' "$@"; exit $? ;;
    esac
done
exec '{git}' "$@"
"#,
            log = log.display(),
            git = git.display()
        ),
    );
    let path = test_path([bin, lab.bin_dir.clone()]);
    let answer = lab.exec(
        BIGFILE,
        &lab.repo(),
        &["status", "--json"],
        &[
            ("PATH", path.to_str().unwrap()),
            ("AIGIT_EXE", aigit_bin().to_str().unwrap()),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(answer.code, 0, "{} {}", answer.err, answer.out);
    let objects = fs::read_to_string(log).unwrap();
    let oid = |file: &str| {
        lab.git(
            &lab.repo(),
            &["rev-parse", &format!("refs/aigit/main:{file}")],
        )
    };
    let new = oid("new.rs");
    assert!(objects.lines().any(|line| line == new));
    assert!(!objects.contains("ls-tree"), "{objects}");
    assert!(!objects.contains(&oid("keep.rs")), "{objects}");
    let cache = lab.data_dir().join("bigfile/scan-cache.json");
    fs::remove_file(&cache).unwrap();
    let fresh = lab.status();
    assert_eq!(answer.json, fresh);
    assert_eq!(fresh["files"].as_array().unwrap().len(), 2, "{fresh}");
    // 上次扫描的提交已经被清理时，仍按实有的主干重新扫描。
    let mut stale: serde_json::Value = serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
    stale["commit"] = json!("1".repeat(40));
    stale["big"] = json!({"gone.rs": 7});
    fs::write(&cache, stale.to_string()).unwrap();
    assert_eq!(lab.status(), fresh);
}
