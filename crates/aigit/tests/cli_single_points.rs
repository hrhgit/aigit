//! Section 4 single-point regression tests:
//! - `aigit queue retry` only withdraws `pending` verdicts on their own target (`about`)
//! - `hooks/pre-land` uses `by: "pre-land"` consistently across JSON while human text says `hook`
//! - `status --json` `queue_alarms` includes `enqueued`
//! - `plugin remove` deletes `hook_health:<name>`; cleared marks delete rows instead of writing `""`
//! - `aigit publish && aigit status` prints the auto-caught-up line only once
mod common;

use common::{Lab, next_second};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn cli_row(lab: &Lab, key: &str) -> Option<String> {
    let path = lab.data().join("cli/state.db");
    let db = Connection::open(path).ok()?;
    db.query_row("SELECT value FROM state WHERE key = ?1", [key], |r| {
        r.get::<_, String>(0)
    })
    .ok()
}

// A.1-1: `aigit queue retry` 只撤 `pending` 的结论，且撤在它自己说的对象上
// （`about: "candidate"` 只撤候选，`about: "version"` 只撤版本）；`pass` / `fail` 不动。
#[test]
fn queue_retry_withdraws_only_pending_on_its_own_target_preserving_pass() {
    let lab = Lab::new("retry-target-about");
    let repo = lab.repo();
    lab.plugin(
        "p1",
        "cat > /dev/null; echo '{\"decision\":\"allow\",\"about\":\"version\"}'",
    );
    lab.plugin(
        "gate",
        "cat > /dev/null; echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'",
    );
    lab.name_plugin("aigit.preLand", "p1");
    lab.name_plugin("aigit.preLand", "gate");

    let w1 = lab.connect("w1");
    lab.write(&w1, "a.txt", "hello\n");
    let enq = lab.quiet(&w1, &["land", "--no-wait"]);
    let id = enq["entry"]["entry"].as_i64().unwrap();
    let ver = enq["entry"]["version"].as_str().unwrap().to_string();

    // Runner asks p1 (`pass` on version) and gate (`pending` on candidate).
    lab.quiet(&repo, &["queue", "run"]);
    let q_before = lab.request(json!({"op": "queue", "entry": id}));
    let entry_before = &q_before.json["entries"][0];
    assert_eq!(entry_before["state"], "waiting", "{entry_before}");
    let cand = entry_before["candidate"].as_str().unwrap().to_string();
    assert_ne!(cand, ver);

    // Also record a separate verdict for `gate` on `version` (`pending` on version),
    // while `gate`'s effective verdict is still `about: "candidate"` (cand pending > ver pending).
    let v_ver = lab.request(json!({
        "op": "verdict",
        "by": "gate",
        "commit": ver,
        "decision": "pending",
        "message": "version-level hold"
    }));
    assert_eq!(v_ver.code, 0, "{}", v_ver.out);
    let q_mid = lab.request(json!({"op": "queue", "entry": id}));
    let gate_mid = q_mid.json["entries"][0]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["by"] == "gate")
        .unwrap();
    assert_eq!(gate_mid["about"], "candidate", "{gate_mid}");

    // First `queue retry`: withdraws ONLY `gate` on `candidate` (what `about` said),
    // leaving `gate`'s `version` verdict AND `p1`'s `pass` verdict intact!
    let retried1 = lab.quiet(&repo, &["queue", "retry", &id.to_string()]);
    assert_eq!(retried1["retried"], true, "{retried1}");
    let checks1 = retried1["checks"].as_array().unwrap();
    let p1_after = checks1.iter().find(|c| c["by"] == "p1").unwrap();
    assert_eq!(p1_after["decision"], "pass", "{p1_after}");
    let gate_after1 = checks1.iter().find(|c| c["by"] == "gate").unwrap();
    assert_eq!(
        gate_after1["about"], "version",
        "first retry must withdraw only candidate's pending, leaving version's verdict intact: {retried1}"
    );
    assert_eq!(gate_after1["decision"], "pending", "{gate_after1}");

    // Second `queue retry`: now `about == "version"`, so it withdraws `gate` on `version`.
    let retried2 = lab.quiet(&repo, &["queue", "retry", &id.to_string()]);
    assert_eq!(retried2["retried"], true, "{retried2}");
    let checks2 = retried2["checks"].as_array().unwrap();
    let p1_after2 = checks2.iter().find(|c| c["by"] == "p1").unwrap();
    assert_eq!(p1_after2["decision"], "pass", "{p1_after2}");
    let gate_after2 = checks2.iter().find(|c| c["by"] == "gate").unwrap();
    assert!(gate_after2["decision"].is_null(), "{gate_after2}");
    assert_eq!(retried2["state"], "queued", "{retried2}");
}

// `hooks/pre-land` 在所有命令行 JSON 里都是 `"pre-land"`，`queue_alarms` 带 `enqueued`，
// 给人看的文字写 “hook” 而不拼成 `aigit-pre-land`；清掉故障记号时删行而不是写空串。
#[test]
fn hooks_pre_land_uses_pre_land_in_json_hook_in_text_and_includes_enqueued() {
    let lab = Lab::new("preland-by-json");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.queueAlarm", "1"]);
    lab.hook(
        "cat > /dev/null; echo '{\"decision\":\"pending\",\"reason\":\"等人工\",\"auto\":true}'",
    );

    let w1 = lab.connect("w1");
    lab.write(&w1, "a.txt", "a\n");
    let land_text = lab.text(&w1, &["land"]);
    lab.settle();
    assert!(
        land_text.contains("已交给 hook，会自动收尾"),
        "auto waiting text must say hook, not aigit-pre-land:\n{land_text}"
    );
    assert!(
        !land_text.contains("aigit-pre-land"),
        "must never render aigit-pre-land:\n{land_text}"
    );

    let q = lab.quiet(&repo, &["queue", "ls"]);
    let entry = &q["entries"][0];
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["detail"]["by"], "pre-land", "{entry}");
    let enqueued = entry["enqueued"].as_i64().unwrap();
    assert!(enqueued > 0);

    next_second();
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    let alarm = st["queue_alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["entry"] == entry["entry"])
        .expect("expected queue alarm");
    assert_eq!(alarm["by"], "pre-land", "{alarm}");
    assert_eq!(alarm["enqueued"], enqueued, "{alarm}");

    let st_text = lab.text(&repo, &["status", "--no-plugins"]);
    assert!(!st_text.contains("aigit-pre-land"), "{st_text}");
    assert!(st_text.contains("在等 hook"), "{st_text}");

    // Infrastructure failure on `hooks/pre-land`: `by: "pre-land"`, key `hook_health:pre-land`,
    // and clearing deletes the row (no empty-string row left).
    lab.hook("cat > /dev/null; echo '{\"decision\":\"bogus\"}'");
    let w2 = lab.connect("w2");
    lab.write(&w2, "b.txt", "b\n");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    let st_infra = lab.quiet(&repo, &["status", "--no-plugins"]);
    let infra = st_infra["queue_alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["alarm"] == "hook_infra")
        .expect("expected hook_infra alarm");
    assert_eq!(infra["by"], "pre-land", "{infra}");
    assert!(
        cli_row(&lab, "hook_health:pre-land").is_some(),
        "expected hook_health:pre-land row"
    );
    assert!(
        cli_row(&lab, "hook_health:").is_none(),
        "must not write legacy empty-suffix hook_health:"
    );

    // Fix hook and land again -> `hook_health:pre-land` row is DELETED (not "").
    lab.hook("cat > /dev/null; exit 0");
    lab.write(&w2, "c.txt", "c\n");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(
        cli_row(&lab, "hook_health:pre-land"),
        None,
        "clearing hook_health must delete row instead of writing empty string"
    );
}

// A.3-1 / A.3-5: `aigit plugin remove` 删掉 `hook_health:<name>`；清掉 `branch_note` 和
// `event_failed:<name>` 也都是删行，不再写空串。
#[test]
fn plugin_remove_clears_hook_health_and_cleared_marks_delete_rows() {
    let lab = Lab::new("plugin-remove-health");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.queueAlarm", "0"]);
    lab.plugin("badp", "cat > /dev/null; echo '{\"decision\":\"bogus\"}'");
    lab.ok(&repo, &["plugin", "add", "badp", "--pre-land"]);

    let w1 = lab.connect("w1");
    lab.write(&w1, "a.txt", "a\n");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert!(cli_row(&lab, "hook_health:badp").is_some());

    // Remove and re-add `badp`: old infrastructure alarm MUST be gone before it runs again.
    lab.ok(&repo, &["plugin", "remove", "badp"]);
    assert_eq!(
        cli_row(&lab, "hook_health:badp"),
        None,
        "plugin remove must delete hook_health:<name>"
    );
    lab.ok(&repo, &["plugin", "add", "badp", "--pre-land"]);
    let st = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(
        st["queue_alarms"],
        json!([]),
        "re-added plugin must not report stale hook_infra alarm: {st}"
    );

    // `branch_note`: block main checkout, then clear -> row must be DELETED, not "".
    lab.set_line(&repo, "f.txt", 2, "local");
    lab.plugin("badp", "cat > /dev/null; exit 0");
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 2, "remote");
    lab.quiet(&w2, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    assert!(cli_row(&lab, "branch_note").is_some());

    lab.git(&repo, &["checkout", "--", "f.txt"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(
        cli_row(&lab, "branch_note"),
        None,
        "clearing branch_note must delete row instead of writing empty string"
    );

    // `event_failed:<name>`: fail once, then succeed -> row must be DELETED, not "".
    let flag = lab.root.join("ev-ok");
    lab.plugin(
        "evp",
        &format!("cat > /dev/null; test -f '{}'", flag.display()),
    );
    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);
    lab.ok(&repo, &["plugin", "add", "evp", "--on-event"]);
    lab.write(&w2, "ev.txt", "1\n");
    lab.quiet(&w2, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(cli_row(&lab, "event_failed:evp").is_some());

    fs::write(&flag, "").unwrap();
    lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(
        cli_row(&lab, "event_failed:evp"),
        None,
        "clearing event_failed must delete row instead of writing empty string"
    );
}

// 同一句话只说一次：`aigit publish && aigit status` 连着跑，
// “主干的新内容已经自动并进了这个目录”只在第一条说，第二条不再重复。
#[test]
fn publish_then_status_reports_auto_caught_up_only_once() {
    let lab = Lab::new("caught-up-once");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    lab.write(&w1, "from_w1.txt", "hello\n");
    lab.ok(&w1, &["land"]);
    lab.settle();

    // First command (`publish`) prints the caught-up message once.
    let pub_text = lab.text(&w2, &["publish"]);
    assert!(
        pub_text.contains("主干的新内容已经自动并进了这个目录"),
        "publish should report auto catch-up:\n{pub_text}"
    );

    // Second command (`status`) must NOT repeat the same sentence.
    let st_text = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        !st_text.contains("主干的新内容已经自动并进了这个目录"),
        "status must not repeat auto catch-up already reported by publish:\n{st_text}"
    );
}
