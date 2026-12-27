//! Recovery when `<data-dir>/cli/state.db` is deleted (one test per CLI key's
//! missing-value semantics), crash-halfway safety for `branch_note` /
//! `branch_seen` rewrite warnings ("多说不少说"), and `op: "events"` durability
//! across a simulated power cut.

use crate::common::{self, Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn native_event_seq(key: &[u8]) -> i64 {
    i64::from_be_bytes(key[key.len() - 8..].try_into().unwrap()) ^ i64::MIN
}

fn native_insert_test_event(lab: &Lab) -> i64 {
    use aigit_store::Durability;

    let db = common::native_db(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<i64> {
        let seq = db.next_event() as i64;
        let event = json!([seq, 0, "version", Value::Null, "{}"]);
        db.put(
            common::native_key(14, &[common::NativeKeyPart::Number(seq)]),
            serde_json::to_vec(&event).unwrap(),
        );
        for (tag, parts) in [
            (
                15,
                vec![
                    common::NativeKeyPart::Text(""),
                    common::NativeKeyPart::Number(seq),
                ],
            ),
            (
                17,
                vec![
                    common::NativeKeyPart::Text(""),
                    common::NativeKeyPart::Number(seq),
                ],
            ),
        ] {
            db.put(
                common::native_key(tag, &parts),
                serde_json::to_vec(&json!("version")).unwrap(),
            );
        }
        db.put(
            common::native_key(16, &[common::NativeKeyPart::Number(seq)]),
            serde_json::to_vec(&json!("version")).unwrap(),
        );
        Ok(seq)
    })
    .unwrap()
}

fn native_drop_events_after(lab: &Lab, durable: i64) -> usize {
    use aigit_store::Durability;

    let db = common::native_db(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<usize> {
        let mut dropped = 0;
        for (key, _) in db.scan(&[14]..&[15], false, usize::MAX)? {
            if native_event_seq(&key) <= durable {
                continue;
            }
            let seq = native_event_seq(&key);
            db.delete(key);
            for (tag, parts) in [
                (
                    15,
                    vec![
                        common::NativeKeyPart::Text(""),
                        common::NativeKeyPart::Number(seq),
                    ],
                ),
                (
                    17,
                    vec![
                        common::NativeKeyPart::Text(""),
                        common::NativeKeyPart::Number(seq),
                    ],
                ),
            ] {
                db.delete(common::native_key(tag, &parts));
            }
            db.delete(common::native_key(
                16,
                &[common::NativeKeyPart::Number(seq)],
            ));
            dropped += 1;
        }
        Ok(dropped)
    })
    .unwrap()
}

fn remove_cli_db(lab: &Lab) {
    let dir = lab.data().join("cli");
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = fs::remove_file(dir.join(name));
    }
}

fn cli_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key=?1", [key], |r| r.get(0))
        .ok()
        .filter(|s: &String| !s.is_empty())
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

// 1a. `branch_seen:<branch>` 缺失：当成没对过，按分支和主干的祖先关系重新判。
#[test]
fn deleted_cli_db_redecides_branch_seen_from_ancestry() {
    let lab = Lab::new("cli-db-branch-seen");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Case 1: main ahead of branch -> brings branch forward without rewrite warning.
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "from-w1");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_ne!(lab.branch_main(), m1);

    remove_cli_db(&lab);
    lab.git(&repo, &["config", "--unset", "aigit.follow"]);
    let r = lab.run(&repo, &["status", "--no-plugins"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(!r.err.contains("分支被退回或改写过"), "{}", r.err);
    lab.settle();
    assert_eq!(lab.branch_main(), m1);
    assert_eq!(
        cli_val(&lab, "branch_seen:main").as_deref(),
        Some(m1.as_str())
    );

    // Case 2: branch ahead of main -> advances main to branch.
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);
    lab.set_line(&repo, "f.txt", 9, "git-commit");
    lab.git(&repo, &["commit", "-q", "-am", "on-main"]);
    let b2 = lab.branch_main();
    assert_ne!(lab.main(), b2);

    remove_cli_db(&lab);
    let r2 = lab.run(
        &repo,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert!(!r2.err.contains("分支被退回或改写过"), "{}", r2.err);
    assert_eq!(lab.main(), b2);
    assert_eq!(
        cli_val(&lab, "branch_seen:main").as_deref(),
        Some(b2.as_str())
    );
}

// 1b. `branch_note` 缺失：当成没有警报，下次对齐若仍对不上再记一遍。
#[test]
fn deleted_cli_db_re_records_branch_note_on_persistent_conflict() {
    let lab = Lab::new("cli-db-branch-note");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.git(&repo, &["config", "aigit.mainHook", "false"]);

    lab.set_line(&repo, "f.txt", 5, "local-five");
    lab.set_line(&w1, "f.txt", 5, "landed-five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.git(&repo, &["commit", "-q", "-am", "conflict-commit"]);

    let st1 = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(st1["mirror"]["state"], "conflict", "{st1}");
    assert!(cli_val(&lab, "branch_note").is_some());

    remove_cli_db(&lab);
    assert!(cli_val(&lab, "branch_note").is_none());

    let st2 = lab.quiet(&w1, &["status", "--no-plugins"]);
    assert_eq!(st2["mirror"]["state"], "conflict", "{st2}");
    assert_eq!(st2["mirror"]["alarm"], true, "{st2}");
    let note: Value = serde_json::from_str(&cli_val(&lab, "branch_note").unwrap()).unwrap();
    assert_eq!(note["kind"], "conflict", "{note}");
}

// 1c. `event_seen:<plugin>` 缺失：当成刚登记的插件，从当前最新事件序号算起，不重放旧历史。
#[test]
fn deleted_cli_db_starts_event_seen_from_current_newest_without_replay() {
    let lab = Lab::new("cli-db-event-seen");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let log = lab.root.join("events.log");
    lab.plugin("watch", &format!("cat >> {}\nexit 0\n", log.display()));
    lab.quiet(&repo, &["plugin", "add", "watch", "--on-event"]);

    // First publish creates historical events and delivers them.
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    let before_seen: i64 = cli_val(&lab, "event_seen:watch")
        .expect("event_seen recorded")
        .parse()
        .unwrap();
    assert!(before_seen > 0);

    // Clear log and delete cli/state.db: next command must NOT replay historical events.
    fs::write(&log, "").unwrap();
    remove_cli_db(&lab);
    lab.quiet(&repo, &["ls"]);
    lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(
        fs::read_to_string(&log).unwrap_or_default().trim(),
        "",
        "missing event_seen must start from current newest without replaying history"
    );
    let after_seen: i64 = cli_val(&lab, "event_seen:watch")
        .expect("event_seen re-initialized")
        .parse()
        .unwrap();
    assert!(after_seen >= before_seen);

    // Subsequent new event IS delivered cleanly.
    lab.set_line(&w1, "f.txt", 3, "v2");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    let delivered = fs::read_to_string(&log).unwrap();
    assert!(
        delivered.contains("\"kind\":\"version\""),
        "new event after recovery must be delivered: {delivered}"
    );
}

// 1d. `event_failed:<plugin>` 缺失：当成没有失败，立刻照常尝试投递（不等退避）。
#[test]
fn deleted_cli_db_clears_event_failed_backoff_and_retries_immediately() {
    let lab = Lab::new("cli-db-event-failed");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let flag = lab.root.join("fail.flag");
    let log = lab.root.join("retry.log");
    fs::write(&flag, "1").unwrap();
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    lab.plugin(
        "flaky",
        &format!(
            "if [ -f \"{}\" ]; then exit 1; fi\ncat >> \"{}\"\nexit 0\n",
            flag.display(),
            log.display()
        ),
    );
    lab.quiet(&repo, &["plugin", "add", "flaky", "--on-event"]);

    // Emit an event and fail delivery -> records long backoff in `event_failed:flaky`.
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(cli_val(&lab, "event_failed:flaky").is_some());

    // Fix the plugin; while backoff stands, `plugin run` skips it.
    fs::remove_file(&flag).unwrap();
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(!log.exists(), "must still be in backoff before cli db loss");

    // Delete `cli/state.db` (loses both `event_failed` and `event_seen`), then emit a new event:
    // backoff is gone and delivery succeeds immediately.
    remove_cli_db(&lab);
    lab.quiet(&repo, &["ls"]);
    lab.set_line(&w1, "f.txt", 3, "v2");
    lab.quiet(&w1, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    let delivered = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        delivered.contains("\"kind\":\"version\""),
        "after losing event_failed, delivery must retry immediately: {delivered}"
    );
    assert!(cli_val(&lab, "event_failed:flaky").is_none());
}

// 1e. 跟随目标和目录进度缺失时，从当前主干和各目录重建。
#[test]
fn deleted_cli_db_respreads_idle_workdirs() {
    let lab = Lab::new("cli-db-follow");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let m0 = lab.main();

    lab.git(&repo, &["config", "aigit.follow", "false"]);
    lab.set_line(&w1, "f.txt", 2, "m1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), m0);

    remove_cli_db(&lab);
    lab.git(&repo, &["config", "aigit.follow", "true"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(head(&lab, &w2), m1);
    assert_eq!(lab.line(&w2, "f.txt", 2), "m1");
    lab.assert_followed(&w2, &m1);
}

// 主干没再变时，单独丢失目录表也要重新发现，保留同库里的订阅游标。
#[test]
fn lost_directory_table_rebuilds_at_the_same_main_without_resetting_event_cursors() {
    let lab = Lab::new("cli-db-follow-inventory");
    let repo = lab.repo();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.plugin("watch", "cat >/dev/null");
    lab.quiet(&repo, &["plugin", "add", "watch", "--on-event"]);
    lab.quiet(&b, &["hold", "build"]);
    lab.write(&a, "peer.txt", "published\n");
    lab.quiet(&a, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let target = lab.main();
    assert_eq!(lab.follow_reason(&b, &target).as_deref(), Some("held"));
    lab.quiet(&repo, &["plugin", "run"]);
    // Stop deliveries without asking `plugin remove` to delete its own cursor.
    lab.git(&repo, &["config", "--unset-all", "aigit.onEvent"]);
    let seen = cli_val(&lab, "event_seen:watch").unwrap();
    lab.quiet(&b, &["hold", "--release", "build"]);
    let db = rusqlite::Connection::open(lab.data().join("cli/state.db")).unwrap();
    db.execute("DROP TABLE follow_dir", []).unwrap();
    drop(db);
    assert_ne!(head(&lab, &b), target);
    lab.ok(&repo, &["ls"]);
    lab.wait_followed(&b, &target);
    assert_eq!(head(&lab, &b), target);
    assert_eq!(lab.read(&b, "peer.txt"), "published\n");
    assert_eq!(cli_val(&lab, "event_seen:watch"), Some(seen));
}

// 1f. `hook_health:<program>` 缺失：当成没有故障，下次问检查程序时仍坏会重新发现。
#[test]
fn deleted_cli_db_clears_hook_health_and_redetects_on_next_check() {
    let lab = Lab::new("cli-db-hook-health");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    // Hook that replies with an infrastructure failure -> recorded in `hook_health:pre-land`.
    lab.hook(r#"echo '{"decision":"deny","infra":true,"reason":"env broken"}'"#);

    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let st1 = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert!(
        st1["queue_alarms"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["alarm"] == "hook_infra")),
        "expected hook_infra alarm before deletion: {st1}"
    );
    assert!(cli_val(&lab, "hook_health:pre-land").is_some());

    // Delete cli/state.db -> treated as healthy (no alarm right now).
    remove_cli_db(&lab);
    let st2 = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert!(
        st2["queue_alarms"]
            .as_array()
            .is_some_and(|a| !a.iter().any(|x| x["alarm"] == "hook_infra")),
        "missing hook_health must be treated as healthy: {st2}"
    );

    // Next check re-detects the persistent infra failure.
    lab.set_line(&w1, "f.txt", 3, "v2");
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let st3 = lab.quiet(&repo, &["status", "--no-plugins"]);
    assert!(
        st3["queue_alarms"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["alarm"] == "hook_infra")),
        "persistent infra failure must be re-detected on next check: {st3}"
    );
}

// 2. `branch_note` / `branch_seen` 与改写提示在写了一半死掉后：多说一遍，不少说。
#[test]
fn branch_rewrite_warning_repeats_if_process_dies_before_writing_cli_db() {
    // 2a. Conflict amend dying before `branch_note` write (`branch_note_before_write`).
    let lab = Lab::new("cli-db-half-note");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 9, "nine");
    lab.git(&repo, &["commit", "-q", "-am", "first nine"]);
    lab.quiet(&repo, &["ls"]);
    let m_before = lab.main();

    lab.set_line(&repo, "f.txt", 9, "amended nine");
    lab.git(&repo, &["commit", "-q", "--amend", "-am", "conflict amend"]);
    let amended = lab.branch_main();

    let died = lab.run(
        &repo,
        &["status", "--no-plugins"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "branch_note_before_write"),
        ],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    assert!(
        died.err.contains("分支被退回或改写过"),
        "warning must be emitted before crash: {}",
        died.err
    );
    assert!(
        cli_val(&lab, "branch_note").is_none(),
        "branch_note must not be written before failpoint"
    );

    let next = lab.run(
        &repo,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(next.code, 0, "{} {}", next.out, next.err);
    assert!(
        next.err.contains("分支被退回或改写过"),
        "next command must repeat warning (多说不少说): {}",
        next.err
    );
    assert_eq!(next.json["mirror"]["state"], "conflict", "{}", next.out);
    assert_eq!(lab.main(), m_before);
    assert_eq!(lab.branch_main(), amended);
    assert!(cli_val(&lab, "branch_note").is_some());

    let third = lab.run(
        &repo,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(third.code, 0, "{} {}", third.out, third.err);
    assert!(
        !third.err.contains("分支被退回或改写过"),
        "once branch_note is persisted, warning must not repeat: {}",
        third.err
    );

    // 2b. Reset behind main dying before `branch_seen` write (`branch_seen_before_write`).
    let lab2 = Lab::new("cli-db-half-seen");
    let repo2 = lab2.repo();
    let m0 = lab2.main();
    lab2.set_line(&repo2, "f.txt", 2, "two");
    lab2.git(&repo2, &["commit", "-q", "-am", "second"]);
    lab2.quiet(&repo2, &["ls"]);
    let m1 = lab2.main();
    assert_ne!(m0, m1);

    lab2.git(&repo2, &["reset", "-q", "--hard", &m0]);
    let died2 = lab2.run(
        &repo2,
        &["status", "--no-plugins"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "branch_seen_before_write"),
        ],
        None,
    );
    assert_eq!(died2.code, 86, "{} {}", died2.out, died2.err);
    assert!(died2.err.contains("分支被退回或改写过"), "{}", died2.err);
    assert_eq!(
        cli_val(&lab2, "branch_seen:main").as_deref(),
        Some(m1.as_str()),
        "branch_seen must still hold old tip before failpoint"
    );

    let next2 = lab2.run(
        &repo2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(next2.code, 0, "{} {}", next2.out, next2.err);
    assert!(
        next2.err.contains("分支被退回或改写过"),
        "next command must repeat warning: {}",
        next2.err
    );
    assert_eq!(lab2.branch_main(), m1);

    let third2 = lab2.run(
        &repo2,
        &["status", "--no-plugins"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(third2.code, 0, "{} {}", third2.out, third2.err);
    assert!(!third2.err.contains("分支被退回或改写过"), "{}", third2.err);
}

// 3. `events` 请求交出去的序号在模拟断电（丢弃 `events_durable` 之后的未落盘事件）后
//    不会被收回、也不会被后面的新事件复用。
#[test]
fn events_request_handed_out_seqs_survive_power_cut() {
    let lab = Lab::new("cli-events-power");
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.quiet(&w1, &["publish"]);

    // Reset durable watermark to simulate freshly written events not yet flushed.
    common::native_clear_durable_events(&lab);

    // Ask `op: "events"` for the events; returning guarantees durability up to `next`.
    let r = lab.request(json!({"op": "events", "since": 0}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let handed_out = r.json["next"].as_i64().unwrap();
    assert!(handed_out > 0, "{}", r.out);
    let handed_events = r.json["events"].as_array().unwrap().clone();
    assert!(!handed_events.is_empty());

    // Publish v2 after `op: "events"`: every non-`on_disk` request flushes
    // `events_durable` before returning, so v2 is already durable on disk.
    lab.set_line(&w1, "f.txt", 3, "v2-durable");
    lab.quiet(&w1, &["publish"]);
    let raw_max = common::native_event_max(&lab);
    assert!(
        raw_max > handed_out,
        "expected a new event after {handed_out}"
    );

    // Simulate power cut mid-request (before `ensure_events_durable`): insert one
    // unflushed event row above `events_durable`, then drop everything above `durable`.
    let durable = common::native_db(&lab).watermarks().unwrap().1 as i64;
    assert!(
        durable >= raw_max && durable >= handed_out,
        "publish must persist events_durable >= {raw_max} (handed_out={handed_out}), got {durable}"
    );
    let dropped = {
        let inserted = native_insert_test_event(&lab);
        assert!(
            inserted > durable,
            "synthetic event must be above durable watermark"
        );
        native_drop_events_after(&lab, durable)
    };
    assert_eq!(
        dropped, 1,
        "unflushed tail above durable={durable} must be dropped"
    );

    // Every event handed out by `op: "events"` is still intact with identical seqs and content.
    let after = lab.request(json!({"op": "events", "since": 0}));
    assert_eq!(after.code, 0, "{}", after.out);
    let kept = after.json["events"].as_array().unwrap();
    for ev in &handed_events {
        assert!(
            kept.iter()
                .any(|k| k["seq"] == ev["seq"] && k["kind"] == ev["kind"]),
            "handed-out event {:?} was lost across power cut",
            ev
        );
    }

    // New event emitted after power cut gets a seq strictly greater than `handed_out` (never reused).
    lab.set_line(&w1, "f.txt", 4, "v3-after-power");
    lab.quiet(&w1, &["publish"]);
    let newer = lab.request(json!({"op": "events", "since": handed_out}));
    assert_eq!(newer.code, 0, "{}", newer.out);
    let new_events = newer.json["events"].as_array().unwrap();
    assert!(!new_events.is_empty(), "{}", newer.out);
    for ev in new_events {
        assert!(
            ev["seq"].as_i64().unwrap() > handed_out,
            "seq must never be reclaimed/reused after power cut: {ev}"
        );
    }
}
