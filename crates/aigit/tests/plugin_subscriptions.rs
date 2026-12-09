//! Plugin event subscriptions (`aigit.<name>.events`), unified `legacy` status
//! discovery, bare-repo `aigit status`, and `status.json` fast path
//! (`docs/plugins/on-event.md`, `docs/plugins/status.md`, W18, followups #83).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn work(lab: &Lab, name: &str, line: usize) -> PathBuf {
    let dir = lab.connect(name);
    lab.set_line(&dir, "f.txt", line, name);
    dir
}

#[test]
fn on_event_subscription_cli_writes_and_removes_config() {
    let lab = Lab::new("sub-events-cli");
    let repo = lab.repo();
    lab.plugin("watch", "exit 0");

    // `--events` without `--on-event` is rejected as `usage`.
    let bad = lab.run(
        &repo,
        &["plugin", "add", "watch", "--status", "--events", "landed"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(bad.code, 0, "{}", bad.out);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    let add_args = [
        "plugin",
        "add",
        "watch",
        "--on-event",
        "--events",
        "landed",
        "--events",
        "conflict_found",
    ];
    let added = lab.quiet(&repo, &add_args);
    assert_eq!(added["changed"], true, "{added}");
    assert_eq!(
        added["events"],
        json!(["landed", "conflict_found"]),
        "{added}"
    );
    // Re-running with the same events is idempotent.
    let again = lab.quiet(&repo, &add_args);
    assert_eq!(again["changed"], false, "{again}");

    let (_, cfg) = lab.git_code(&repo, &["config", "--get-all", "aigit.watch.events"]);
    let cfg_lines: Vec<&str> = cfg.lines().collect();
    assert_eq!(cfg_lines, vec!["landed", "conflict_found"]);

    // `plugin remove` removes `aigit.watch.events` together with `aigit.onEvent`.
    lab.quiet(&repo, &["plugin", "remove", "watch", "--on-event"]);
    let (code, _) = lab.git_code(&repo, &["config", "--get-all", "aigit.watch.events"]);
    assert_ne!(code, 0, "aigit.watch.events must be unset on remove");
}

#[test]
fn on_event_subscription_skips_unmatched_events_and_advances_cursor() {
    let lab = Lab::new("sub-events");
    let repo = lab.repo();
    let count_file = lab.root.join("invocations");
    let ev_file = lab.root.join("received");
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\necho x >> '{}'\ncat >> '{}'",
        count_file.display(),
        ev_file.display()
    );
    lab.plugin("watch", &script);
    lab.quiet(
        &repo,
        &[
            "plugin",
            "add",
            "watch",
            "--on-event",
            "--events",
            "landed",
            "--events",
            "conflict_found",
        ],
    );

    // Publish emits `opened` + `version` (neither subscribed): runner enabled must NOT invoke watch.
    let a = work(&lab, "a", 2);
    lab.ok(&a, &["publish"]);
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(
        !count_file.exists(),
        "unsubscribed publish must not spawn plugin"
    );
    let ran = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(ran["told"]["aigit-watch"], 0, "{ran}");
    assert!(
        !count_file.exists(),
        "explicit plugin run must not spawn plugin when no subscribed event occurred"
    );

    // Cursor must have advanced past the unmatched events so they are not rescanned.
    let ls = lab.quiet(&repo, &["plugin", "ls"]);
    let row = ls["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "watch")
        .unwrap();
    assert_eq!(
        row["behind"], 0,
        "cursor must advance past unmatched events: {row}"
    );
    assert_eq!(row["events"], json!(["landed", "conflict_found"]), "{row}");

    // Land emits `landed` (subscribed): watch must be spawned and receive `landed` only.
    lab.ok(&a, &["land"]);
    lab.wait_until("watch receives landed event", || {
        fs::read_to_string(&ev_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|e| e["kind"] == "landed")
    });
    let got: Vec<Value> = fs::read_to_string(&ev_file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        got.iter()
            .all(|e| e["kind"] == "landed" || e["kind"] == "conflict_found"),
        "only subscribed kinds must be delivered: {got:?}"
    );
    assert_eq!(
        fs::read_to_string(&count_file).unwrap().lines().count(),
        1,
        "plugin should be spawned once for the landing"
    );
    lab.settle();
}

#[test]
fn legacy_plugin_status_reports_config_key_and_unified_bad_name() {
    let lab = Lab::new("legacy-status");
    let repo = lab.repo();
    // Register directly in `aigit.onEvent` with no `aigit.status` so `legacy()` is used.
    lab.git(&repo, &["config", "--add", "aigit.onEvent", "../bad"]);
    lab.git(&repo, &["config", "--add", "aigit.onEvent", "ghost"]);

    let st = lab.quiet(&repo, &["status"]);
    let plugins = st["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 2, "{st}");

    let bad = plugins.iter().find(|p| p["name"] == "../bad").unwrap();
    assert_eq!(bad["ok"], false, "{bad}");
    let bad_err = bad["error"].as_str().unwrap();
    assert!(
        bad_err.contains("aigit.onEvent") && bad_err.contains("只能是字母、数字和 - _ ."),
        "legacy bad name must go through hook::programs with config key: {bad_err}"
    );

    let ghost = plugins.iter().find(|p| p["name"] == "ghost").unwrap();
    assert_eq!(ghost["ok"], false, "{ghost}");
    let ghost_err = ghost["error"].as_str().unwrap();
    assert!(
        ghost_err.contains("aigit.onEvent"),
        "legacy missing plugin must include config key: {ghost_err}"
    );
}

#[test]
fn bare_repo_status_shows_center_and_null_workdir() {
    let lab = Lab::empty("bare-status");
    let src = lab.root.join("src");
    fs::create_dir_all(&src).unwrap();
    lab.git(&src, &["init", "-q", "-b", "main"]);
    lab.write(&src, "f.txt", common::LINES);
    lab.git(&src, &["add", "-A"]);
    lab.git(&src, &["commit", "-q", "-m", "init"]);

    let bare = lab.root.join("center.git");
    lab.git(
        &lab.root,
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    assert_eq!(
        lab.run(&bare, &["init"], &[("AIGIT_NO_RUNNER", "1")], None)
            .code,
        0
    );

    // Connect a worktree, enqueue a landing without running queue, and add a status plugin alarm.
    let w = lab.root.join("w1");
    assert_eq!(
        lab.run(
            &bare,
            &["connect", w.to_str().unwrap()],
            &[("AIGIT_NO_RUNNER", "1")],
            None
        )
        .code,
        0
    );
    lab.set_line(&w, "f.txt", 2, "from-w1");
    assert_eq!(
        lab.run(
            &w,
            &["land", "--no-wait"],
            &[("AIGIT_NO_RUNNER", "1")],
            None
        )
        .code,
        0
    );
    lab.plugin(
        "srv",
        r#"[ "$1" = status ] && echo '{"alarms":[{"text":"disk full"}]}' || exit 0"#,
    );
    assert_eq!(
        lab.run(
            &bare,
            &["plugin", "add", "srv", "--status"],
            &[("AIGIT_NO_RUNNER", "1")],
            None
        )
        .code,
        0
    );

    let res = lab.run(&bare, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(res.code, 0, "bare status failed: {} {}", res.out, res.err);
    assert!(res.json["workdir"].is_null(), "{}", res.out);
    assert!(res.json["branch"].is_null(), "{}", res.out);
    assert!(res.json["status"].is_null(), "{}", res.out);
    assert!(res.json["main"].is_string(), "{}", res.out);
    assert!(res.json["machine"].is_string(), "{}", res.out);
    assert!(res.json["merge_rules"].is_string(), "{}", res.out);
    assert_eq!(
        res.json["queue"].as_array().map(Vec::len),
        Some(1),
        "bare status must include active queue: {}",
        res.out
    );
    assert!(res.json["queue_alarms"].is_array(), "{}", res.out);
    assert_eq!(
        res.json["plugins"][0]["alarms"][0]["text"], "disk full",
        "{}",
        res.out
    );

    let text = lab.text(&bare, &["status"]);
    assert!(text.contains("裸仓库中心"), "{text}");
    assert!(text.contains("disk full"), "{text}");
    assert!(
        !text.contains("这个目录没有进行中的改动"),
        "bare status text must not show workdir section: {text}"
    );
}

#[test]
fn plugin_status_reads_status_json_without_spawning_and_remove_deletes_it() {
    let lab = Lab::new("status-file");
    let repo = lab.repo();
    let spawned = lab.root.join("spawned");
    let script = format!(
        "echo hit >> '{}'\necho '{{\"alarms\":[{{\"message\":\"from process\"}}]}}'",
        spawned.display()
    );
    lab.plugin("fast", &script);
    lab.quiet(&repo, &["plugin", "add", "fast", "--status"]);

    let status_dir = lab.data().join("fast");
    fs::create_dir_all(&status_dir).unwrap();
    let status_file = status_dir.join("status.json");
    fs::write(
        &status_file,
        r#"{"alarms":[{"message":"from file"}],"held":[{"key":"k1"}]}"#,
    )
    .unwrap();

    // Reads status.json directly without spawning `aigit-fast`.
    let st = lab.quiet(&repo, &["status"]);
    let p = &st["plugins"][0];
    assert_eq!(p["name"], "fast", "{st}");
    assert_eq!(p["ok"], true, "{st}");
    assert_eq!(p["alarm_count"], 1, "{st}");
    assert_eq!(p["alarms"][0]["message"], "from file", "{st}");
    assert_eq!(p["held_count"], 1, "{st}");
    assert!(
        !spawned.exists(),
        "plugin process must not be spawned when status.json exists"
    );

    // Corrupt status.json reports an error without swallowing or spawning.
    fs::write(&status_file, "{not valid json").unwrap();
    let bad = lab.quiet(&repo, &["status"]);
    assert_eq!(bad["plugins"][0]["ok"], false, "{bad}");
    assert!(
        !spawned.exists(),
        "corrupt status.json must report error, not spawn"
    );

    // Removing plugin from `status` deletes status.json.
    lab.quiet(&repo, &["plugin", "remove", "fast", "--status"]);
    assert!(
        !status_file.exists(),
        "status.json must be removed when plugin is removed"
    );

    // Re-adding without status.json falls back to spawning the plugin process.
    lab.quiet(&repo, &["plugin", "add", "fast", "--status"]);
    let fallback = lab.quiet(&repo, &["status"]);
    assert_eq!(fallback["plugins"][0]["ok"], true, "{fallback}");
    assert_eq!(
        fallback["plugins"][0]["alarms"][0]["message"], "from process",
        "{fallback}"
    );
    assert!(
        spawned.exists(),
        "must spawn process when status.json is absent"
    );
}
