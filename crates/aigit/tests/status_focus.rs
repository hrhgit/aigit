//! Working-directory status keeps peer alarms out of the task view. Only a
//! matching tests note and actual plugin receipt justify a delivery label.
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;

fn report(lab: &Lab, name: &str, data: Value) {
    lab.plugin(name, "exit 1");
    lab.ok(&lab.repo(), &["plugin", "add", name, "--status"]);
    let folder = lab.data().join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("status.json"), data.to_string()).unwrap();
}

#[test]
fn focused_status_keeps_center_and_json_and_expands_peer_alarms_only_with_all() {
    let lab = Lab::new("status-focus");
    let here = lab.connect("here");
    let peer = lab.connect("peer");
    let main = lab.main();
    lab.git(
        &lab.repo(),
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: fail
- detail",
            &main,
        ],
    );
    let alarms = json!([
        {"dir":peer, "text":"peer issue"},
        {"dir":here, "text":"local issue"},
        {"text":"center issue"},
        {"machine":"other", "path":"other/repo", "text":"remote issue"},
        {"dir":"", "text":"unknown issue"},
    ]);
    report(
        &lab,
        "test",
        json!({"alarms": alarms, "held": [{"dir":peer,"key":"waiting"}]}),
    );
    report(
        &lab,
        "agent",
        json!({"alarms":[{"dir":peer,"text":"peer again"}]}),
    );
    for args in [&["status"][..], &["status", "--all-reverted"]] {
        let brief = lab.text(&here, args);
        assert!(
            brief.find("local issue").unwrap() < brief.find("tests: fail").unwrap(),
            "{brief}"
        );
        assert!(
            !brief.contains("peer issue") && !brief.contains("peer again"),
            "{brief}"
        );
        assert!(
            !brief.contains("已通知") && !brief.contains("- detail"),
            "{brief}"
        );
        for word in [
            "center issue",
            "remote issue",
            "unknown issue",
            "其他目录有 2 条警报",
        ] {
            assert!(brief.contains(word), "{brief}");
        }
        assert_eq!(brief.matches("aigit status --all").count(), 1, "{brief}");
    }
    let full = lab.text(&here, &["status", "--all"]);
    for word in ["local issue", "peer issue", "peer again", "- detail"] {
        assert!(full.contains(word), "{full}");
    }
    assert!(!full.contains("其他目录有"), "{full}");
    let data = lab.ok(&here, &["status"]);
    let expanded = lab.ok(&here, &["status", "--all"]);
    for key in ["plugins", "queue_alarms", "main_note"] {
        assert_eq!(data[key], expanded[key]);
    }
    assert_eq!(data["plugins"][0]["alarms"], alarms);
    assert_eq!(data["plugins"][0]["held"][0]["key"], "waiting");
    assert_eq!(
        data["main_note"]["latest"][0]["text"],
        "tests: fail
- detail"
    );
}

#[test]
fn delivery_labels_are_specific_to_the_confirmed_block_culprit_and_current_main() {
    let lab = Lab::new("status-receipts");
    let here = lab.connect("here");
    let peer = lab.connect("peer");
    let main = lab.main();
    let other = "a".repeat(40);
    let add = |note: &str| {
        lab.git(
            &lab.repo(),
            &["notes", "--ref=aigit", "append", "-m", note, &main],
        )
    };
    let receipt = |block: &str, tip: &str, culprit: &str| {
        json!({
            "dir":peer, "key":format!("test-{block}"), "block":block, "main":tip, "culprit_commit":culprit
        })
    };
    let notifications = json!([
        receipt("good", &main, &main),
        receipt("wrong", &main, &other),
        receipt("stale", &other, &main),
    ]);
    report(
        &lab,
        "test",
        json!({"notifications":notifications, "held":[{"dir":peer,"block":"pending"}]}),
    );
    add(&format!(
        "tests: fail
- all {main}"
    ));
    assert!(!lab.text(&here, &["status"]).contains("已通知"));
    add(&format!(
        "tests: fail
- all
culprit: {main}"
    ));
    let status = lab.ok(&here, &["status"]);
    assert_eq!(status["plugins"][0]["notifications"], notifications);
    let brief = lab.text(&here, &["status"]);
    assert!(
        brief.contains("已通知负责目录") && brief.contains("good") && brief.contains("peer"),
        "{brief}"
    );
    for word in ["wrong", "stale", "pending"] {
        assert!(!brief.contains(word), "{brief}");
    }
    assert!(
        !lab.text(&here, &["status", "--no-plugins"])
            .contains("已通知")
    );
    add("tests: pass");
    assert!(!lab.text(&here, &["status"]).contains("已通知"));
    add(&format!(
        "tests: fail
culprit: {main}"
    ));
    lab.set_line(&peer, "f.txt", 1, "new");
    lab.ok(&peer, &["land"]);
    lab.settle();
    let stale = lab.text(&here, &["status"]);
    assert!(
        stale.contains("之后还有 1 个提交没测") && !stale.contains("已通知"),
        "{stale}"
    );
}
