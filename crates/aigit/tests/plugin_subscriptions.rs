//! Plugin event subscriptions (`aigit.<name>.events`), bare-repo
//! `aigit status`, and status snapshots (`docs/plugins/on-event.md`,
//! `docs/plugins/status.md`, W18, followups #83).

use crate::common;
use crate::common::Lab;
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
    // Install a pre-land check on the bare center so `land --no-wait` stays active in the queue.
    let hooks = bare.join("aigit").join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    common::write_exec(
        &hooks.join("pre-land"),
        "#!/bin/sh\ncat >/dev/null\nexit 0\n",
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
        r#"[ "$1" = status ] && echo '{"alarms":[{"text":"disk full"},{"text":"watch directory","dir":"/home/w1"}]}' || exit 0"#,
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
    lab.wait_idle_at(&bare.join("aigit"));
    assert!(text.contains("裸仓库中心"), "{text}");
    assert!(text.contains("disk full"), "{text}");
    assert!(text.contains("watch directory"), "{text}");
    assert!(!text.contains("其他目录"), "{text}");
    assert!(
        !text.contains("这个目录没有进行中的改动"),
        "bare status text must not show workdir section: {text}"
    );
}

#[test]
fn status_uses_a_valid_snapshot_and_runs_only_on_a_miss() {
    use aigit_plugin_kit::snapshot;

    let lab = Lab::new("status-snapshot");
    let repo = lab.repo();
    let spawned = lab.root.join("spawned");
    let script = format!(
        "echo hit >> '{}'\necho '{{\"alarms\":[{{\"message\":\"from process\"}}]}}'",
        spawned.display()
    );
    lab.plugin("fast", &script);
    lab.quiet(&repo, &["plugin", "add", "fast", "--status"]);
    let dir = lab.data().join("fast");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(snapshot::FILE);
    let program = lab.root.join("bin/aigit-fast").canonicalize().unwrap();
    let meta = fs::metadata(&program).unwrap();
    let modified = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let mut data = json!({
        "format": 2, "read_at": aigit_plugin_kit::now(),
        "basis": {
            "program": [program, [modified.as_nanos() as u64, meta.len()]],
            "env": {"HOME": lab.root, "XDG_CONFIG_HOME": lab.root.join(".config"),
                "GIT_CONFIG_GLOBAL": lab.root.join("gitconfig"), "GIT_CONFIG_NOSYSTEM": "1"},
            "refs": {}, "files": {}, "locks": [{
                "path": dir.join("busy.lock"), "probe_guard": null
            }]
        },
        "answer": {"alarms":[{"message":"from snapshot"}],"held":[{"key":"k1"}]}
    });
    let ask = || lab.quiet(&repo, &["status"])["plugins"][0].clone();
    let save = |data: &serde_json::Value| fs::write(&path, data.to_string()).unwrap();
    save(&data);
    let hit = ask();
    assert_eq!(hit["alarms"][0]["message"], "from snapshot", "{hit}");
    assert_eq!(hit["held_count"], 1, "{hit}");
    assert!(!spawned.exists());

    let miss = || assert_eq!(ask()["alarms"][0]["message"], "from process");
    let lock = fs::File::create(dir.join("busy.lock")).unwrap();
    lock.lock().unwrap();
    miss();
    drop(lock);
    assert_eq!(ask(), hit);
    fs::write(&path, "{").unwrap();
    miss();
    data["read_at"] = json!(aigit_plugin_kit::now() - 61);
    save(&data);
    miss();
    data["read_at"] = json!(aigit_plugin_kit::now());
    save(&data);

    lab.plugin("replacement", &script);
    let replacement = lab.root.join("bin/aigit-replacement");
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(meta.modified().unwrap())
        .unwrap();
    lab.git(
        &repo,
        &[
            "config",
            "aigit.fast.program",
            replacement.to_str().unwrap(),
        ],
    );
    miss();
    lab.git(&repo, &["config", "--unset", "aigit.fast.program"]);
    assert_eq!(ask(), hit);

    lab.plugin("fast", &format!("{script}\n# new program"));
    miss();
    assert_eq!(fs::read_to_string(spawned).unwrap().lines().count(), 5);
}

#[test]
fn filtered_subscriber_advances_independently_while_peer_is_paused() {
    let lab = Lab::new("sub-filtered-with-busy-peer");
    let repo = lab.repo();
    let entered = lab.root.join("slow-entered");
    let go = lab.root.join("slow-go");
    let slow_script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         if [ ! -e '{entered}' ]; then\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
         fi\n\
         cat >> '{}'",
        lab.root.join("slow").display(),
        entered = entered.display(),
        go = go.display(),
    );
    lab.plugin("slow", &slow_script);
    lab.quiet(&repo, &["plugin", "add", "slow", "--on-event"]);

    let hit_file = lab.root.join("land-only-hits");
    let ev_file = lab.root.join("land-only-events");
    let filter_script = format!(
        "[ \"$1\" = on-event ] || exit 9\necho x >> '{}'\ncat >> '{}'",
        hit_file.display(),
        ev_file.display(),
    );
    lab.plugin("landonly", &filter_script);
    lab.quiet(
        &repo,
        &[
            "plugin",
            "add",
            "landonly",
            "--on-event",
            "--events",
            "landed",
        ],
    );

    // First publish pauses `slow` and emits no `landed` event.
    let a = work(&lab, "a", 2);
    lab.ok(&a, &["publish"]);
    lab.wait_until("slow enters barrier", || entered.exists());
    assert!(
        !hit_file.exists(),
        "unmatched publish must not spawn filtered plugin"
    );

    // Explicit `plugin run` while `slow` is paused advances `landonly` past unmatched events.
    // The runner that `publish` started may still have it: a busy subscriber is skipped.
    let ran = lab.wait_until_ok("landonly is free to be advanced", || {
        let ran = lab.quiet(&repo, &["plugin", "run"]);
        if ran["told"].get("aigit-landonly").is_some() {
            Ok(ran)
        } else {
            Err(ran)
        }
    });
    assert_eq!(ran["running"], true, "{ran}");
    assert_eq!(ran["told"]["aigit-landonly"], 0, "{ran}");
    assert!(!hit_file.exists());
    let ls = lab.quiet(&repo, &["plugin", "ls"]);
    let row = ls["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "landonly")
        .unwrap();
    assert_eq!(row["behind"], 0, "filtered cursor must advance: {row}");

    // Land while `slow` is STILL paused: `landonly` receives `landed` immediately.
    lab.ok(&a, &["land"]);
    lab.wait_until("landonly receives landed while slow paused", || {
        fs::read_to_string(&ev_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|e| e["kind"] == "landed")
    });
    assert_eq!(fs::read_to_string(&hit_file).unwrap().lines().count(), 1);

    // Release slow and wait for all locks to clear.
    fs::write(&go, "").unwrap();
    lab.wait_until("slow catches up with landed", || {
        fs::read_to_string(lab.root.join("slow"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|e| e["kind"] == "landed")
    });
    let locks_dir = lab.data().join("event-locks");
    lab.wait_until("event locks released", || {
        fs::read_dir(&locks_dir).map_or(true, |entries| {
            entries.flatten().all(|entry| {
                fs::File::options()
                    .write(true)
                    .open(entry.path())
                    .or_else(|_| fs::File::open(entry.path()))
                    .map_or(true, |f| f.try_lock().is_ok())
            })
        })
    });
    lab.settle();
}
