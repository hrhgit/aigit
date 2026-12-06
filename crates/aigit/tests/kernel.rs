//! The situations the kernel must handle (docs/design.md, "必须处理的情况").
mod common;

use common::{Lab, MAIN, strings};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// One change, published and queued, with no runner started.
fn queued(lab: &Lab, name: &str, line: usize, text: &str) -> (std::path::PathBuf, String, Value) {
    let w = lab.root.join(name);
    let connected = lab.run(
        &lab.repo(),
        &["connect", w.to_str().unwrap()],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(connected.code, 0, "{} {}", connected.out, connected.err);
    lab.set_line(&w, "f.txt", line, text);
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let change = entry["change"].as_str().unwrap().to_string();
    (w, change, entry)
}

// 1. 落地过程在任何一步被打断，恢复后主干和库一致，不重复落地。
// 12. 处理程序死了，下一个接着做。
#[test]
fn interrupted_landing_recovers() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(point);
        let (_w, change, entry) = queued(&lab, "w1", 2, "two");
        let before = lab.main();

        let crashed = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(
            crashed.code, 86,
            "{point}: the runner should die at the fail point"
        );
        if point == "after_land" {
            assert_ne!(lab.main(), before, "main moved before the runner died");
        } else {
            assert_eq!(lab.main(), before);
        }

        let again = lab.ok(&lab.repo(), &["queue", "run"]);
        assert_eq!(again["running"], false);
        assert_eq!(lab.commits_on_main(), 2, "{point}: landed exactly once");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(
            lab.entry(entry["entry"].as_i64().unwrap())["state"],
            "landed"
        );
        let shown = lab.ok(&lab.repo(), &["show", &change]);
        assert_eq!(shown["landed"].as_array().unwrap().len(), 1);
        assert_eq!(shown["landed"][0]["main"], lab.main());
        assert_eq!(lab.count("landed", Some(&change)), 1);

        // Nothing more happens on another run. The directory that has the
        // branch main checked out has been brought forward, whichever run
        // got as far as that.
        assert_eq!(lab.ok(&lab.repo(), &["queue", "run"])["processed"], 0);
        assert_eq!(lab.commits_on_main(), 2);
        assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
        assert_eq!(lab.branch_main(), lab.main());
        assert_eq!(lab.status(&lab.repo()), "");
        assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "two");
    }
}

#[test]
fn status_restarts_runners_left_asking_or_landing() {
    for point in ["after_candidate", "before_land"] {
        let lab = Lab::new(&format!("status-restart-{point}"));
        let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
        let id = entry["entry"].as_i64().unwrap();
        let died = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(died.code, 86, "{point}: {} {}", died.out, died.err);
        let state = lab.quiet(&lab.repo(), &["queue", "ls"]);
        let expected = if point == "after_candidate" {
            "asking"
        } else {
            "landing"
        };
        assert_eq!(state["entries"][0]["state"], expected);

        let status = lab.run(&lab.repo(), &["status"], &[], None);
        assert_eq!(status.code, 0, "{} {}", status.out, status.err);
        assert!(
            lab.data().join("queue.log").exists(),
            "{point}: no runner was started"
        );

        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.busy_timeout(Duration::from_millis(100)).unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let state: String = db
                .query_row("SELECT state FROM queue WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .unwrap();
            if state == "landed" {
                break;
            }
            assert!(
                Instant::now() < until,
                "{point}: runner did not recover entry {id}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.commits_on_main(), 2);
    }
}

#[test]
fn status_leaves_an_empty_queue_or_a_held_runner_alone() {
    let lab = Lab::new("queue-kick-guards");
    let log = lab.data().join("queue.log");
    lab.ok(&lab.repo(), &["status"]);
    assert!(!log.exists(), "an empty queue started a runner");
    queued(&lab, "w1", 2, "two");
    lab.quiet(&lab.repo(), &["status"]);
    assert!(!log.exists(), "AIGIT_NO_RUNNER was ignored");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("queue.lock"))
        .unwrap();
    lock.lock().unwrap();
    lab.ok(&lab.repo(), &["status"]);
    assert!(
        !log.exists(),
        "a runner was started while the queue lock was held"
    );
}

#[test]
fn queue_run_does_not_restart_itself_at_command_exit() {
    let lab = Lab::new("queue-no-self-kick");
    let repo = lab.repo();
    let (w, _, _) = queued(&lab, "w1", 2, "two");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    std::thread::scope(|scope| {
        let runner = scope.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !gate.join("reached").exists() {
            assert!(
                !runner.is_finished() && Instant::now() < until,
                "runner did not reach spread"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        lab.write(&w, "new.txt", "new\n");
        lab.quiet(&w, &["land", "--no-wait"]);
        std::fs::write(gate.join("go"), "").unwrap();
        let result = runner.join().unwrap();
        assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    });
    assert!(
        !lab.data().join("queue.log").exists(),
        "queue run started itself again"
    );
}

// 2. 发布和落地同时发生，落地的是请求时指定的那一版。
// 8. 一个改动落了一部分后在同一处继续改，不会自己和自己冲突。
#[test]
fn landing_pins_the_version_and_work_goes_on() {
    let lab = Lab::new("pin");
    let (w, change, entry) = queued(&lab, "w1", 2, "first");
    let pinned = entry["version"].as_str().unwrap().to_string();

    // Keep editing the same line while the request waits in the queue.
    lab.set_line(&w, "f.txt", 2, "second");
    let later = lab.quiet(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(later, pinned);

    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(
        lab.main_line("f.txt", 2),
        "first",
        "the version named in the request landed"
    );
    let landed = lab.ok(&lab.repo(), &["show", &change])["landed"].clone();
    assert_eq!(landed[0]["version"], pinned);

    // The newer version is based on the old main and touches the same line as
    // what just landed. It must not conflict with its own earlier part.
    let st = lab.ok(&w, &["status"]);
    assert_eq!(st["status"]["change"]["state"], "open");
    assert!(
        st["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{st}"
    );
    assert_eq!(lab.count("conflict_found", Some(&change)), 0);

    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "second");
    assert_eq!(lab.line(&w, "f.txt", 2), "second");
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.count("conflict_found", Some(&change)), 0);
}

// 3. 多个进程同时发布、同时请求落地，主干是一条直线，每个请求恰好处理一次。
#[test]
fn concurrent_landings_form_a_line() {
    let lab = Lab::new("concurrent");
    let dirs: Vec<_> = (0..6).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
    }
    std::thread::scope(|s| {
        for w in &dirs {
            let lab = &lab;
            s.spawn(move || {
                let r = lab.run(w, &["land"], &[], None);
                assert_eq!(r.code, 0, "{} {}", r.out, r.err);
                assert_eq!(r.json["entry"]["state"], "landed");
            });
        }
    });
    lab.settle();
    assert_eq!(lab.commits_on_main(), 7);
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--merges", "--count", MAIN]),
        "0"
    );
    for i in 0..6 {
        assert_eq!(lab.on_main(&format!("p{i}.txt")), format!("from {i}"));
    }
    let entries = lab.entries();
    assert_eq!(entries.len(), 6);
    assert!(entries.iter().all(|e| e["state"] == "landed"));
    assert_eq!(lab.count("landed", None), 6);
    let changes = lab.ok(&lab.repo(), &["ls", "--all"])["changes"].clone();
    assert!(
        changes
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["landed"] == 1 && c["state"] == "closed"),
        "{changes}"
    );
    // The directory on the branch main has all of it.
    assert_eq!(lab.branch(&lab.repo()), "refs/heads/main");
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");
    assert_eq!(lab.read(&lab.repo(), "p5.txt"), "from 5\n");
}

// 4. 同一个版本、同一个请求重发，只记一次。
#[test]
fn resending_changes_nothing() {
    let lab = Lab::new("resend");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let version = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = lab.change(&w);

    let again = lab.request(json!({"op": "publish", "change": change, "commit": version}));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["added"], false);
    assert_eq!(again.json["versions"], 1);
    assert_eq!(lab.count("version", Some(&change)), 1);

    let enqueue =
        json!({"op": "enqueue", "change": change, "version": version, "request_id": "r-1"});
    let first = lab.request(enqueue.clone()).json;
    let second = lab.request(enqueue).json;
    assert_eq!(first, second);
    let third = lab
        .request(json!({"op": "enqueue", "change": change, "version": version}))
        .json;
    assert_eq!(third["entry"], first["entry"]);
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", Some(&change)), 1);
}

#[test]
fn request_id_reuse_with_different_content_is_rejected() {
    let lab = Lab::new("request-reuse");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "first", "request_id": "reuse-me"
    }));
    assert_eq!(first.code, 0, "{}", first.out);

    // JSON key order and the transport id do not affect the request digest.
    let same = lab.run(&lab.repo(), &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&format!(
        r#"{{ "request_id":"reuse-me", "message":"first", "version":"{version}", "change":"{change}", "op":"enqueue" }}"#
    )));
    assert_eq!(same.json, first.json);

    let different = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "different", "request_id": "reuse-me"
    }));
    assert_eq!(different.code, 1, "{}", different.out);
    assert_eq!(different.json["error"], "request_reused");
    assert!(
        different.json["message"]
            .as_str()
            .unwrap()
            .contains("reuse-me")
    );

    // A read does not save an answer under its request id.
    let read = lab.request(json!({
        "op": "queue", "all": true, "request_id": "read-only"
    }));
    assert_eq!(read.code, 0, "{}", read.out);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let saved: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE id='read-only'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(saved, 0);
}

#[test]
fn a_request_without_a_saved_digest_is_refused_after_upgrade() {
    let lab = Lab::new("old-request");
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "DROP TABLE requests;
        CREATE TABLE requests(id TEXT PRIMARY KEY, response TEXT NOT NULL, time INTEGER NOT NULL);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO requests VALUES('old', '{}', ?1)",
        [aigit_core::store::now()],
    )
    .unwrap();
    drop(db);
    let refused = lab.request(json!({"op": "cancel", "entry": 1, "request_id": "old"}));
    assert_eq!(refused.json["error"], "request_unknown", "{}", refused.out);
}

#[test]
fn requests_with_same_id_serialize_before_the_operation() {
    let lab = Lab::new("request-lock");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let published = lab.quiet(&w, &["publish"]);
    let first = json!({
        "op": "enqueue", "change": published["status"]["change"]["id"],
        "version": published["published"], "request_id": "concurrent"
    });
    let gate = lab.root.join("request-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("request_checked={}", gate.display());

    std::thread::scope(|scope| {
        let first_run = scope.spawn(|| {
            lab.run(
                &lab.repo(),
                &["request"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                Some(&first.to_string()),
            )
        });
        let until = Instant::now() + Duration::from_secs(30);
        while !gate.join("reached").exists() {
            assert!(
                Instant::now() < until,
                "timed out waiting for the first request"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let competing_write = db.execute_batch("BEGIN IMMEDIATE");
        if competing_write.is_ok() {
            db.execute_batch("ROLLBACK").unwrap();
        }
        let second_run = scope.spawn(|| lab.request(first.clone()));
        std::fs::write(gate.join("go"), "").unwrap();
        let first_result = first_run.join().unwrap();
        let second_result = second_run.join().unwrap();
        assert!(
            matches!(
                competing_write,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::DatabaseBusy
            ),
            "the first request must hold a write transaction while checking the id"
        );
        assert_eq!(first_result.code, 0, "{}", first_result.out);
        assert_eq!(second_result.code, 0, "{}", second_result.out);
        assert_eq!(first_result.json, second_result.json);
    });
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", None), 1);
}

#[test]
fn request_publish_retries_when_its_answer_was_not_recorded() {
    let lab = Lab::new("request-publish-crash");
    let change = "0123456789abcdef0123456789abcdef";
    let version = helper_version(
        &lab,
        change,
        &lab.main(),
        &lab.main(),
        "request.txt",
        "published\n",
    );
    let request = json!({
        "op": "publish", "change": change, "commit": version,
        "request_id": "publish-crash"
    });
    let died = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_FAILPOINT", "request_before_record")],
        Some(&request.to_string()),
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let reference = format!("refs/aigit/v/{change}/{version}");
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", &reference]), version);

    // publish writes the git ref before its database row. Replaying safely
    // installs the missing row against that same ref.
    let replay = lab.request(request);
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_eq!(replay.json["added"], true);
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["versions"], 1);
    assert_eq!(shown["version"]["commit"], version);
    assert_eq!(lab.git(&lab.repo(), &["rev-parse", &reference]), version);
}

#[test]
fn a_request_without_an_answer_leaves_no_queue_entry() {
    let lab = Lab::new("request-rollback");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let published = lab.quiet(&w, &["publish"]);
    let request = json!({
        "op": "enqueue", "change": published["status"]["change"]["id"],
        "version": published["published"], "request_id": "enqueue-crash"
    });
    let died = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_FAILPOINT", "request_before_record")],
        Some(&request.to_string()),
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    assert!(
        lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let first = lab.request(request.clone());
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.request(request).json, first.json);
    assert_eq!(lab.entries().len(), 1);
    assert_eq!(lab.count("enqueued", None), 1);
}

#[test]
fn request_answers_older_than_seven_days_are_replaced() {
    let lab = Lab::new("request-expiry");
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "old", "request_id": "expires"
    }));
    assert_eq!(first.code, 0, "{}", first.out);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "UPDATE requests SET time=?1 WHERE id='expires'",
        [aigit_core::store::now() - 7 * 86400 - 1],
    )
    .unwrap();
    drop(db);

    let replay = lab.request(json!({
        "op": "enqueue", "change": entry["change"], "version": version,
        "message": "new", "request_id": "expires"
    }));
    assert_eq!(replay.code, 0, "{}", replay.out);
    assert_ne!(replay.json["error"], "request_reused");
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let (time, digest): (i64, String) = db
        .query_row(
            "SELECT time, digest FROM requests WHERE id='expires'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(time >= aigit_core::store::now() - 1);
    assert_eq!(digest.len(), 40);
}

// 5. hook 回答之后主干变了，这次回答不能用。
#[test]
fn hook_answer_is_void_when_main_moved() {
    let lab = Lab::new("moved");
    // The first time it is asked, the hook moves main itself, then allows.
    lab.hook(
        r#"cat > /dev/null
if [ ! -f "$AIGIT_DIR/moved" ]; then
  : > "$AIGIT_DIR/moved"
  main=$(git rev-parse refs/aigit/main)
  export GIT_INDEX_FILE="$AIGIT_DIR/hook-index"
  git read-tree "$main"
  blob=$(echo outside | git hash-object -w --stdin)
  git update-index --add --cacheinfo 100644,"$blob",outside.txt
  commit=$(echo "outside commit" | git commit-tree "$(git write-tree)" -p "$main")
  git update-ref refs/aigit/main "$commit" "$main"
  git pack-refs --all --prune
fi
exit 0"#,
    );
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    assert_eq!(
        r["entry"]["attempts"], 2,
        "the candidate was built again on the new main"
    );
    // The refs were packed away meanwhile: main is still read where it is,
    // and no candidate is left behind.
    let refs = lab.git(&lab.repo(), &["for-each-ref", "refs/aigit/cand"]);
    assert_eq!(refs, "");

    let log = lab.git(&lab.repo(), &["log", "--format=%s", MAIN]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["w1", "outside commit", "init"]
    );
    assert_eq!(lab.on_main("outside.txt"), "outside");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    let change = r["entry"]["change"].as_str().unwrap();
    assert_eq!(lab.count("candidate", Some(change)), 2);
    assert_eq!(lab.count("landed", Some(change)), 1);
    assert_eq!(lab.read(&w, "outside.txt"), "outside\n");
}

// 6. hook 超时或崩溃按不放行；没有 hook 不拦。
#[test]
fn hook_decides() {
    let lab = Lab::new("hook");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let start = lab.main();

    lab.hook("cat > /dev/null; echo '缺测试' >&2; exit 1");
    let denied = lab.run(&w, &["land", "--label", "agent=codex"], &[], None);
    assert_eq!(denied.code, 1);
    assert_eq!(denied.json["error"], "rejected");
    assert_eq!(denied.json["data"]["entry"]["reason"], "hook");
    assert!(
        denied.json["data"]["entry"]["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("缺测试")
    );
    assert_eq!(lab.main(), start);

    lab.hook("cat > /dev/null; kill -9 $$");
    assert_eq!(lab.run(&w, &["land"], &[], None).json["error"], "rejected");
    assert_eq!(lab.main(), start);

    lab.git(&lab.repo(), &["config", "aigit.hookTimeout", "1"]);
    lab.hook("cat > /dev/null; sleep 30");
    let began = Instant::now();
    let slow = lab.run(&w, &["land"], &[], None);
    assert_eq!(slow.json["error"], "rejected");
    assert!(
        slow.json["message"].as_str().unwrap().contains("超时"),
        "{}",
        slow.out
    );
    assert!(began.elapsed() < Duration::from_secs(15));
    assert_eq!(lab.main(), start);

    // What the hook is told.
    lab.hook(r#"cat > "$AIGIT_DIR/seen.json"; exit 0"#);
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed");
    let seen: Value =
        serde_json::from_str(&std::fs::read_to_string(lab.data().join("seen.json")).unwrap())
            .unwrap();
    assert_eq!(seen["stage"], "land");
    assert_eq!(seen["change"]["id"], r["entry"]["change"]);
    assert_eq!(seen["change"]["name"], "tester");
    assert_eq!(seen["change"]["labels"]["agent"], "codex");
    assert_eq!(seen["version"], r["entry"]["version"]);
    assert_eq!(seen["main"], start);
    assert_eq!(seen["candidate"], lab.main());
    assert_eq!(strings(&seen["paths"]), ["f.txt"]);

    // No hook: nothing in the way.
    std::fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    lab.set_line(&w, "f.txt", 3, "three");
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 3), "three");
}

// hook 说“还要等”：这个请求停在一边，不挡后面的；重问后放行。
#[test]
fn hook_can_say_wait() {
    let lab = Lab::new("pending");
    lab.hook(
        r#"input=$(cat)
case "$input" in
  *f.txt*) [ -f "$AIGIT_DIR/approved" ] || { echo '{"decision":"pending","reason":"等负责人批"}'; exit 0; } ;;
esac
exit 0"#,
    );
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w2, "g.txt", "g2\n");

    let held = lab.run(&w1, &["land"], &[], None);
    assert_eq!(held.code, 2, "{} {}", held.out, held.err);
    assert_eq!(held.json["entry"]["state"], "waiting");
    assert_eq!(held.json["entry"]["detail"]["message"], "等负责人批");
    let id = held.json["entry"]["entry"].as_i64().unwrap();

    assert_eq!(
        lab.ok(&w2, &["land"])["entry"]["state"],
        "landed",
        "a waiting request does not block others"
    );
    assert_eq!(lab.on_main("g.txt"), "g2");
    assert_eq!(lab.main_line("f.txt", 2), "2");

    std::fs::write(lab.data().join("approved"), "").unwrap();
    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.wait_until("the retried request to land", || {
        lab.entry(id)["state"] == "landed"
    });
    lab.settle();
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.on_main("g.txt"), "g2");
    let after = lab.ok(&w1, &["sync"]);
    assert_eq!(after["closed"], "landed");
}

// 7. 冲突出现和消失各通知一次，不重复。
#[test]
fn conflicts_are_announced_once() {
    let lab = Lab::new("conflicts");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    let (c1, c2) = (lab.change(&w1), lab.change(&w2));

    let conflicts = seen["status"]["conflicts"].as_array().unwrap().clone();
    assert_eq!(conflicts.len(), 1, "{seen}");
    assert_eq!(conflicts[0]["with"], c1);
    assert_eq!(strings(&conflicts[0]["paths"]), ["f.txt"]);
    assert_eq!(lab.count("conflict_found", Some(&c1)), 1);
    assert_eq!(lab.count("conflict_found", Some(&c2)), 1);
    // The other side reads about it the next time it looks.
    let news = lab.ok(&w1, &["sync"])["events"].clone();
    assert!(
        news.as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "conflict_found" && e["data"]["with"] == c2),
        "{news}"
    );

    // More versions with the same conflict: no new announcement.
    lab.write(&w1, "g.txt", "g1\n");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    assert_eq!(lab.count("conflict_found", None), 2);
    assert_eq!(lab.count("conflict_cleared", None), 0);

    // One side moves away: cleared, once for each.
    lab.set_line(&w2, "f.txt", 2, "2");
    lab.set_line(&w2, "f.txt", 9, "nine");
    let calm = lab.ok(&w2, &["sync"]);
    assert!(calm["status"]["conflicts"].as_array().unwrap().is_empty());
    assert_eq!(lab.count("conflict_cleared", Some(&c1)), 1);
    assert_eq!(lab.count("conflict_cleared", Some(&c2)), 1);
    assert_eq!(lab.count("conflict_found", None), 2);

    // A conflict with main: found when main moves, shown, resolved by hand.
    let w3 = lab.connect("w3");
    lab.set_line(&w3, "f.txt", 2, "from w3");
    lab.ok(&w3, &["sync"]);
    let c3 = lab.change(&w3);
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    let with_main = |c: &str| {
        lab.events()
            .iter()
            .filter(|e| {
                e["kind"] == "conflict_found" && e["change"] == c && e["data"]["with"].is_null()
            })
            .count()
    };
    assert_eq!(with_main(&c3), 1);

    let blocked = lab.ok(&w3, &["sync"]);
    assert_eq!(strings(&blocked["pending"]), ["f.txt"]);
    assert_eq!(blocked["behind"], true);
    assert_eq!(
        lab.line(&w3, "f.txt", 2),
        "from w3",
        "a conflict changes no file"
    );
    assert_eq!(lab.read(&w3, "g.txt"), "g\n");
    let refused = lab.run(&w3, &["land"], &[], None);
    assert_eq!(refused.json["error"], "conflict");

    let marked = lab.ok(&w3, &["merge"]);
    assert_eq!(strings(&marked["unresolved"]), ["f.txt"]);
    let text = lab.read(&w3, "f.txt");
    assert!(
        text.contains("<<<<<<< ") && text.contains("from w3") && text.contains("from w1"),
        "{text}"
    );
    assert_eq!(lab.read(&w3, "g.txt"), "g1\n", "the rest of main came in");
    assert_eq!(
        lab.run(&w3, &["sync"], &[], None).json["error"],
        "unresolved"
    );
    assert_eq!(
        lab.run(&w3, &["publish"], &[], None).json["error"],
        "unresolved"
    );

    lab.write(&w3, "f.txt", &common::LINES.replace("2\n", "from both\n"));
    let fixed = lab.ok(&w3, &["sync"]);
    assert_eq!(fixed["behind"], false);
    assert!(
        fixed["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{fixed}"
    );
    assert_eq!(with_main(&c3), 1);
    let cleared = lab
        .events()
        .iter()
        .filter(|e| {
            e["kind"] == "conflict_cleared"
                && e["change"] == c3.as_str()
                && e["data"]["with"].is_null()
        })
        .count();
    assert_eq!(cleared, 1);
    assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "from both");
}

// 多个目录同时发布互相冲突的版本：每一对冲突每一方恰好通知一次。
#[test]
fn concurrent_conflicts_are_counted_once() {
    let lab = Lab::new("pairs");
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.set_line(w, "f.txt", 2, &format!("from {i}"));
    }
    std::thread::scope(|s| {
        for w in &dirs {
            let lab = &lab;
            s.spawn(move || {
                lab.ok(w, &["sync"]);
            });
        }
    });
    assert_eq!(
        lab.count("conflict_found", None),
        5 * 4,
        "ten pairs, each told to both sides once"
    );
    for w in &dirs {
        assert_eq!(
            lab.ok(w, &["status"])["status"]["conflicts"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
}

// 9. 并入主干不丢工作目录里的内容；并入中途文件被改，整体放弃。
#[test]
fn merging_main_in_keeps_local_work() {
    let lab = Lab::new("keep");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.write(&w1, "notes.txt", "not added to git\n");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(r["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 9), "theirs");
    assert_eq!(lab.read(&w1, "notes.txt"), "not added to git\n");
    // What was uncommitted is still uncommitted, on top of the new main.
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&w1), " M f.txt\n?? notes.txt");

    // Main moves again; this time a file is saved in the middle of merging.
    lab.set_line(&w2, "f.txt", 5, "five");
    lab.write(&w2, "new.txt", "new\n");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    let before = lab.read(&w1, "f.txt");
    let torn = lab.run(
        &w1,
        &["sync"],
        &[("AIGIT_TEST_EDIT", "f.txt=scribble\n")],
        None,
    );
    assert_eq!(torn.code, 1);
    assert_eq!(torn.json["error"], "changed", "{}", torn.out);
    assert_eq!(
        lab.read(&w1, "f.txt"),
        "scribble\n",
        "the late edit is what is on disk"
    );
    assert!(
        !w1.join("new.txt").exists(),
        "nothing of the merge was applied"
    );
    assert_eq!(lab.read(&w1, "notes.txt"), "not added to git\n");
    // The state before merging was recorded as a version first.
    let shown = lab.ok(&lab.repo(), &["show", &lab.change(&w1)]);
    let versions = shown["all_versions"].as_array().unwrap();
    let kept = versions.iter().any(|v| {
        lab.git(
            &lab.repo(),
            &["show", &format!("{}:f.txt", v["commit"].as_str().unwrap())],
        ) == before.trim_end()
    });
    assert!(kept);

    lab.write(&w1, "f.txt", &before);
    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["behind"], false);
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    assert_eq!(lab.line(&w1, "f.txt", 5), "five");
    assert_eq!(lab.read(&w1, "new.txt"), "new\n");
}

/// A version made by someone other than the author: `edit` changes the files of `on`.
fn helper_version(
    lab: &Lab,
    change: &str,
    on: &str,
    base: &str,
    file: &str,
    content: &str,
) -> String {
    let repo = lab.repo();
    let index = lab.root.join("helper-index");
    let git = |args: &[&str], stdin: Option<&str>| -> String {
        let mut c = std::process::Command::new("git");
        c.current_dir(&repo)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"));
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = c.spawn().unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.unwrap_or("").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["read-tree", on], None);
    let blob = git(&["hash-object", "-w", "--stdin"], Some(content));
    git(
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{file}"),
        ],
        None,
    );
    let tree = git(&["write-tree"], None);
    git(
        &["commit-tree", &tree, "-p", base],
        Some(&format!("helper\n\nAigit-Change: {change}\n")),
    )
}

// 10. 发布时带的“接着哪一版”不是最新版，拒绝。
// 别人替作者发的新版本，作者下次 sync 接进文件。
#[test]
fn stale_versions_are_refused_and_helper_versions_adopted() {
    let lab = Lab::new("stale");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    let v1 = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.set_line(&w, "f.txt", 2, "two");
    let v2 = lab.ok(&w, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = lab.change(&w);
    let base = lab.main();

    // A helper worked from the first version; the author has moved on since.
    let old = helper_version(&lab, &change, &v1, &base, "g.txt", "helped\n");
    let refused =
        lab.request(json!({"op": "publish", "change": change, "commit": old, "previous": v1}));
    assert_eq!(refused.code, 1);
    assert_eq!(refused.json["error"], "stale");
    assert_eq!(refused.json["data"]["latest"], v2);
    assert_eq!(lab.ok(&lab.repo(), &["show", &change])["versions"], 2);

    // Worked from the newest version: accepted.
    let good = helper_version(&lab, &change, &v2, &base, "g.txt", "helped\n");
    let accepted =
        lab.request(json!({"op": "publish", "change": change, "commit": good, "previous": v2}));
    assert_eq!(accepted.code, 0, "{}", accepted.out);
    assert_eq!(accepted.json["version"]["seq"], 3);

    // The author meanwhile edited something else; sync brings the helper's work in.
    lab.set_line(&w, "f.txt", 9, "nine");
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(lab.read(&w, "g.txt"), "helped\n");
    assert_eq!(lab.line(&w, "f.txt", 2), "two");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine");
    assert_eq!(r["status"]["versions"], 4);
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.on_main("g.txt"), "helped");
    assert_eq!(lab.main_line("f.txt", 9), "nine");
}

// 11. 有人直接用 git 改了主干，照常工作。
#[test]
fn plain_git_commits_on_main_are_fine() {
    let lab = Lab::new("outside");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "mine");
    lab.set_line(&w2, "f.txt", 9, "w2 nine");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    let c2 = lab.change(&w2);

    // Someone commits the ordinary way on the branch main.
    lab.write(&lab.repo(), "outside.txt", "by hand\n");
    lab.set_line(&lab.repo(), "f.txt", 9, "outside nine");
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "by hand"]);

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(lab.read(&w1, "outside.txt"), "by hand\n");
    assert_eq!(lab.line(&w1, "f.txt", 2), "mine");
    let moved: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0]["data"]["external"], 1);
    // The other change now conflicts with main, and is told so.
    let told = lab
        .events()
        .iter()
        .filter(|e| {
            e["kind"] == "conflict_found"
                && e["change"] == c2.as_str()
                && e["data"]["with"].is_null()
        })
        .count();
    assert_eq!(told, 1);

    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    let log = lab.git(&lab.repo(), &["log", "--format=%s", MAIN]);
    assert_eq!(log.lines().collect::<Vec<_>>(), ["w1", "by hand", "init"]);
    // The directory that commit was made in is brought forward.
    lab.settle();
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.status(&lab.repo()), "");
    assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "mine");
}

// 12. 处理程序同一时刻只有一个。
#[test]
fn only_one_runner_works() {
    let lab = Lab::new("runner");
    lab.hook("cat > /dev/null; sleep 2; exit 0");
    let (_w, _change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();

    let first = std::process::Command::new(common::AIGIT)
        .current_dir(lab.repo())
        .args(["--json", "queue", "run"])
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Looked at without starting a runner of its own: that one could take
    // the queue before the first.
    let state = || {
        let all = lab.quiet(&lab.repo(), &["queue", "ls", "--all"]);
        let found = all["entries"]
            .as_array()
            .and_then(|all| all.iter().find(|e| e["entry"] == id).cloned());
        found.unwrap_or(Value::Null)["state"].clone()
    };
    lab.wait_until("the first runner to ask the hook", || state() == "asking");
    let second = lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(second["running"], true);
    assert_eq!(second["processed"], 0);

    let out = first.wait_with_output().unwrap();
    let done: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(done["processed"], 1);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.commits_on_main(), 2);
}

// 13. 事件序号严格递增，按序号读不丢不重。
#[test]
fn events_are_read_in_order() {
    let lab = Lab::new("events");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "a");
    lab.set_line(&w2, "f.txt", 2, "b");
    lab.ok(&w1, &["sync"]);
    lab.ok(&w2, &["sync"]);
    lab.ok(&w1, &["land"]);
    lab.settle();

    let all = lab.events();
    assert!(all.len() > 8);
    for (i, e) in all.iter().enumerate() {
        assert_eq!(e["seq"], i as i64 + 1, "no gaps, no repeats");
    }
    let mut paged = vec![];
    let mut since = 0;
    loop {
        let page = lab.ok(
            &lab.repo(),
            &["events", "--since", &since.to_string(), "--limit", "3"],
        );
        let events = page["events"].as_array().unwrap().clone();
        if events.is_empty() {
            break;
        }
        since = page["next"].as_i64().unwrap();
        paged.extend(events);
    }
    assert_eq!(paged, all);

    let c2 = lab.change(&w2);
    let mine = lab.ok(&lab.repo(), &["events", "--change", &c2])["events"].clone();
    assert!(
        mine.as_array()
            .unwrap()
            .iter()
            .all(|e| e["change"] == c2.as_str() || e["change"].is_null())
    );
    assert!(
        mine.as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "conflict_found")
    );
    // Asking for news that is not there yet returns after the wait, empty.
    let none = lab.ok(
        &lab.repo(),
        &["events", "--since", &since.to_string(), "--wait", "1"],
    );
    assert!(none["events"].as_array().unwrap().is_empty());
}

// 老版本的 git 不能直接合并三棵树：换一种做法，结果一样。
#[test]
fn merging_through_commits_gives_the_same_result() {
    let mut lab = Lab::new("synthetic");
    lab.env
        .push(("AIGIT_TEST_GIT_VERSION".into(), "2.38".into()));
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.set_line(&w1, "f.txt", 2, "a");
    lab.set_line(&w2, "f.txt", 2, "b");
    lab.set_line(&w3, "f.txt", 9, "c");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    assert_eq!(seen["status"]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(strings(&seen["status"]["conflicts"][0]["paths"]), ["f.txt"]);
    assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "a");
    assert_eq!(lab.main_line("f.txt", 9), "c");
    assert_eq!(strings(&lab.ok(&w2, &["sync"])["pending"]), ["f.txt"]);
}

// 14. 主干的历史被人改写：落地记录跟着主干走。还在主干里的落地不重复通知，
//     不在主干里的不再算落地，后面的版本不会因此丢内容。
#[test]
fn rewritten_main_is_read_again() {
    let lab = Lab::new("rewrite");
    let start = lab.main();
    let w = lab.connect("w1");
    lab.write(&w, "a.txt", "a\n");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let change = entry["change"].as_str().unwrap().to_string();
    // More work in the same change while the first part waits in the queue.
    lab.write(&w, "b.txt", "b\n");
    lab.quiet(&w, &["publish"]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.on_main("a.txt"), "a");
    assert_eq!(lab.count("landed", Some(&change)), 1);

    // The landing commit is replaced, on the branch main, by another one
    // that says the same. Main goes there with the branch.
    let old = lab.main();
    assert_eq!(lab.branch_main(), old);
    lab.git(
        &lab.repo(),
        &[
            "commit",
            "-q",
            "--amend",
            "--no-edit",
            "--date=2001-01-01T00:00:00",
        ],
    );
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_ne!(lab.main(), old);
    assert_eq!(lab.main(), lab.branch_main());
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["main"], lab.main());
    assert_eq!(lab.count("landed", Some(&change)), 1, "not announced twice");

    // Then it is taken out of main altogether.
    lab.git(&lab.repo(), &["reset", "-q", "--hard", &start]);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(lab.main(), start);
    assert!(shown["landed"].as_array().unwrap().is_empty(), "{shown}");

    // The rest of the change lands with everything in it, not only what came after the first part.
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.on_main("a.txt"), "a");
    assert_eq!(lab.on_main("b.txt"), "b");
    assert_eq!(lab.commits_on_main(), 2);
}

// 15. 处理某个请求时出了错：这个请求带着原因退回，队列接着处理后面的，
//     别的改动照常发布和落地。
#[test]
fn a_request_that_cannot_be_processed_is_returned() {
    let lab = Lab::new("error");
    let (_w1, change, first) = queued(&lab, "w1", 2, "two");
    let (w2, _, second) = queued(&lab, "w2", 4, "four");
    // The first version's objects disappear from the repository.
    let version = first["version"].as_str().unwrap();
    lab.git(
        &lab.repo(),
        &[
            "update-ref",
            "-d",
            &format!("refs/aigit/v/{change}/{version}"),
        ],
    );
    lab.git(&lab.repo(), &["prune", "--expire=now"]);

    let r = lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(r["processed"], 2, "{r}");
    let e = lab.entry(first["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["reason"], "error");
    assert!(!e["detail"]["message"].as_str().unwrap().is_empty());
    assert_eq!(lab.count("rejected", Some(&change)), 1);
    assert_eq!(
        lab.entry(second["entry"].as_i64().unwrap())["state"],
        "landed"
    );
    assert_eq!(lab.main_line("f.txt", 4), "four");
    assert_eq!(
        lab.main_line("f.txt", 2),
        "2",
        "the broken one did not land"
    );

    // The broken change is still open; others go on publishing and landing.
    lab.set_line(&w2, "f.txt", 5, "five");
    let r = lab.ok(&w2, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 18. 落地一旦开始就取消不了：这时来取消的人得到的回答是“已经在落地”，
//     不是“已取消”而主干里却有了。
#[test]
fn a_landing_that_has_begun_cannot_be_canceled() {
    for point in ["before_land", "after_land"] {
        let lab = Lab::new(&format!("late-cancel-{point}"));
        let (_w, change, entry) = queued(&lab, "w1", 2, "two");
        let id = entry["entry"].as_i64().unwrap().to_string();
        let died = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", point)],
            None,
        );
        assert_eq!(died.code, 86, "{point}");

        // The runner is gone, with the request in the middle of landing.
        let r = lab.run(
            &lab.repo(),
            &["queue", "cancel", &id],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(r.code, 1, "{point}: {}", r.out);
        assert_eq!(r.json["state"], "landing", "{point}: {}", r.out);
        lab.ok(&lab.repo(), &["queue", "run"]);
        assert_eq!(lab.entries()[0]["state"], "landed", "{point}");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.commits_on_main(), 2, "{point}: landed exactly once");
        assert_eq!(lab.count("landed", Some(&change)), 1);
        assert_eq!(lab.count("canceled", Some(&change)), 0);
    }

    // Before that, a cancel is a cancel, and nothing lands.
    let lab = Lab::new("early-cancel");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap().to_string();
    let died = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "after_candidate")],
        None,
    );
    assert_eq!(died.code, 86);
    assert_eq!(
        lab.quiet(&lab.repo(), &["queue", "ls"])["entries"][0]["state"],
        "asking"
    );
    assert_eq!(
        lab.ok(&lab.repo(), &["queue", "cancel", &id])["state"],
        "canceled"
    );
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entries()[0]["state"], "canceled");
    assert_eq!(lab.commits_on_main(), 1);
    assert_eq!(lab.count("canceled", Some(&change)), 1);
}

// 87. hook 还在跑的时候请求被取消了：没人要它的回答了，把它停下，不等它跑完。
#[test]
fn a_hook_whose_answer_is_no_longer_wanted_is_stopped() {
    let lab = Lab::new("cancel-asking");
    lab.hook("cat > /dev/null; sleep 30");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let id = entry["entry"].as_i64().unwrap();
    let began = Instant::now();
    std::thread::scope(|s| {
        let running = s.spawn(|| lab.run(&lab.repo(), &["queue", "run"], &[], None));
        lab.wait_until("the hook to be asked", || {
            lab.entry(id)["state"] == "asking" || running.is_finished()
        });
        let canceled = lab.ok(&lab.repo(), &["queue", "cancel", &id.to_string()]);
        assert_eq!(canceled["state"], "canceled", "{canceled}");
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    let took = began.elapsed();
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert_eq!(lab.entry(id)["state"], "canceled");
    assert_eq!(lab.commits_on_main(), 1);
    assert_eq!(lab.count("canceled", Some(&change)), 1);
}

// 19. 主干变了、或者有了新版本，冲突要重算。重算之前进程死了，下一个命令补上，
//     通知不丢也不重复。
#[test]
fn conflict_refresh_survives_an_interruption() {
    // Main moves under an open change.
    let lab = Lab::new("stale-main");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);
    lab.set_line(&lab.repo(), "f.txt", 2, "theirs");
    lab.git(&lab.repo(), &["commit", "-qam", "outside"]);
    let died = lab.run(
        &lab.repo(),
        &["ls"],
        &[("AIGIT_FAILPOINT", "after_main")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(
        strings(&shown["conflicts"][0]["paths"]),
        ["f.txt"],
        "{shown}"
    );
    assert_eq!(lab.count("conflict_found", Some(&change)), 1);
    lab.ok(&lab.repo(), &["ls"]);
    assert_eq!(lab.count("conflict_found", Some(&change)), 1);

    // A new version conflicts with another change.
    let lab = Lab::new("stale-version");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.quiet(&w1, &["publish"]);
    let first = lab.change(&w1);
    lab.set_line(&w2, "f.txt", 2, "two");
    let died = lab.run(
        &w2,
        &["publish"],
        &[
            ("AIGIT_FAILPOINT", "after_version"),
            ("AIGIT_NO_RUNNER", "1"),
        ],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let shown = lab.ok(&lab.repo(), &["show", &first]);
    assert_eq!(shown["conflicts"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(lab.count("conflict_found", Some(&first)), 1);
    // The directory that died picks its version up again, and nothing is said
    // twice. Not even when the clock has moved on: the same content recorded
    // in another second would be another commit, and so another version.
    std::thread::sleep(Duration::from_millis(1100));
    let again = lab.quiet(&w2, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 1, "{again}");
    let again = lab.ok(&w2, &["sync"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 1, "{again}");
    assert_eq!(lab.count("conflict_found", Some(&first)), 1);
    // What is changed after that is a second version, following the first.
    lab.write(
        &w2, "g.txt", "more
",
    );
    let more = lab.ok(&w2, &["sync"]);
    assert!(more["published"].is_string(), "{more}");
    assert_eq!(more["status"]["versions"], 2, "{more}");

    // The same, when the first command afterwards is `sync`, and when the
    // files were changed before it.
    for edit in [false, true] {
        let lab = Lab::new("died-publishing");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "two");
        let env = [
            ("AIGIT_FAILPOINT", "after_version"),
            ("AIGIT_NO_RUNNER", "1"),
        ];
        let died = lab.run(&w, &["publish"], &env, None);
        assert_eq!(died.code, 86, "{} {}", died.out, died.err);
        std::thread::sleep(Duration::from_millis(1100));
        if edit {
            lab.write(
                &w, "g.txt", "more
",
            );
        }
        let again = lab.ok(&w, &["sync"]);
        assert_eq!(again["published"].is_string(), edit, "{again}");
        assert_eq!(
            again["status"]["versions"],
            if edit { 2 } else { 1 },
            "{again}"
        );
        let r = lab.ok(&w, &["land"]);
        assert_eq!(r["entry"]["state"], "landed", "{r}");
        assert_eq!(lab.main_line("f.txt", 2), "two");
        assert_eq!(lab.on_main("g.txt"), if edit { "more" } else { "g" });
    }
}

#[test]
fn main_record_survives_a_conflict_refresh_error() {
    let lab = Lab::new("refresh-error");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "mine");
    let published = lab.ok(&w, &["publish"]);
    let change = published["status"]["change"]["id"].as_str().unwrap();
    lab.set_line(&lab.repo(), "f.txt", 2, "theirs");
    lab.git(&lab.repo(), &["commit", "-qam", "outside"]);
    let next = lab.branch_main();
    lab.git(&lab.repo(), &["update-ref", MAIN, &next]);

    let first = lab.run(
        &lab.repo(),
        &["status"],
        &[("AIGIT_TEST_ERRORPOINT", "conflict_refresh")],
        None,
    );
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    assert!(
        first.err.contains("没能重算冲突：测试用冲突重算错误"),
        "{}",
        first.err
    );
    assert_eq!(first.json["main"], next);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let recorded: String = db
        .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(recorded, next);
    let owed = || {
        db.query_row("SELECT COUNT(*) FROM stale WHERE change_id=''", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(owed(), 1);
    let conflicts: i64 = db
        .query_row("SELECT COUNT(*) FROM conflicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(conflicts, 0);

    let recovered = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(strings(&recovered["conflicts"][0]["paths"]), ["f.txt"]);
    assert_eq!(owed(), 0);
}

// hook 的输出没完没了：到上限就停掉它，按不放行算，不留文件。
#[test]
fn a_hook_that_floods_is_stopped() {
    let lab = Lab::new("flood");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    // The hook stops by itself after 64 MB and then says yes. If nothing stops
    // it earlier this test fails, but it can never fill a disk.
    lab.hook("cat > /dev/null; yes aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa | head -c 67108864; exit 0");
    let began = Instant::now();
    let r = lab.run(&w, &["land"], &[], None);
    assert_eq!(r.json["error"], "rejected", "{}", r.out);
    assert!(
        r.json["message"].as_str().unwrap().contains("输出超过"),
        "{}",
        r.out
    );
    assert!(began.elapsed() < Duration::from_secs(30));
    let left: Vec<String> = std::fs::read_dir(lab.data())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("hook-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(lab.commits_on_main(), 1);
}

// 处理程序只移动主干。队列里排着好几个请求，一口气处理完。“分支跟着主干”关掉的时候，
// 检出了 main 分支的目录一点没动（分支、HEAD、HEAD 走过的记录、文件、没提交的修改），
// 别的分支和标签也都没动。
#[test]
fn a_burst_moves_main_and_nothing_else() {
    let lab = Lab::new("burst");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.follow", "false"]);
    let start = lab.main();
    lab.write(&repo, "g.txt", "local\n");
    lab.git(&repo, &["tag", "v1"]);
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
        lab.quiet(w, &["land", "--no-wait"]);
    }
    assert_eq!(lab.commits_on_main(), 1);
    let seen = || {
        (
            lab.git(&repo, &["for-each-ref", "refs/heads", "refs/tags"]),
            lab.git(&repo, &["reflog", "show", "--format=%H %gs", "HEAD"]),
            lab.git(&repo, &["status", "--short", "--branch"]),
        )
    };
    let before = seen();
    let r = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(r["processed"], 5, "{r}");
    assert_eq!(lab.commits_on_main(), 6);
    assert!(lab.entries().iter().all(|e| e["state"] == "landed"));
    assert_eq!(seen(), before);
    assert_eq!(lab.branch_main(), start);
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    for i in 0..5 {
        assert!(!repo.join(format!("p{i}.txt")).exists());
    }
}

// 开着的时候（默认）：一批落地做完，main 分支被往前带一次，不是每落一个带一次。
// 那个目录里没提交的修改留着，别的分支和标签不动（各个工作目录自己的分支跟上主干，见 tests/spread.rs）。
#[test]
fn a_burst_brings_the_branch_forward_once() {
    let lab = Lab::new("burst-follow");
    let repo = lab.repo();
    lab.write(&repo, "g.txt", "local\n");
    lab.git(&repo, &["tag", "v1"]);
    lab.git(&repo, &["branch", "side"]);
    let dirs: Vec<_> = (0..5).map(|i| lab.connect(&format!("w{i}"))).collect();
    for (i, w) in dirs.iter().enumerate() {
        lab.write(w, &format!("p{i}.txt"), &format!("from {i}\n"));
        lab.quiet(w, &["land", "--no-wait"]);
    }
    let others = || lab.git(&repo, &["for-each-ref", "refs/heads/side", "refs/tags"]);
    let moves = || lab.git(&repo, &["reflog", "show", "--format=%gs", "HEAD"]);
    let (before, moved) = (others(), moves().lines().count());
    let r = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(r["processed"], 5, "{r}");
    assert_eq!(lab.commits_on_main(), 6);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(
        moves().lines().count(),
        moved + 1,
        "one move for five landings: {}",
        moves()
    );
    assert_eq!(others(), before);
    assert_eq!(lab.read(&repo, "g.txt"), "local\n");
    assert_eq!(lab.status(&repo), " M g.txt");
    for i in 0..5 {
        let file = format!("p{i}.txt");
        assert_eq!(lab.read(&repo, &file), format!("from {i}\n"));
    }
}

// 旧版本建的中心没有后来才加的表：打开时补上，照常工作。
#[test]
fn a_center_made_by_an_older_version_gets_the_newer_table() {
    let lab = Lab::new("older");
    let db = lab.data().join("state.db");
    let tables = || -> i64 {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='diffs'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(tables(), 1);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("DROP TABLE diffs", [])
        .unwrap();
    assert_eq!(tables(), 0);

    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(tables(), 1);
}

// 冲突重算一次只让一个进程做。占着的那个迟迟不放：等一小会儿就自己算，不一直等下去。
#[test]
fn a_refresh_that_is_held_up_does_not_hold_the_others() {
    let lab = Lab::new("held");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let c1 = lab.change(&w1);

    let held = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lab.data().join("refresh.lock"))
        .unwrap();
    held.lock().unwrap();
    let start = Instant::now();
    let seen = lab.ok(&w2, &["sync"]);
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() > Duration::from_millis(1500),
        "it did wait for the one that was at it: {:?}",
        start.elapsed()
    );
    let conflicts = seen["status"]["conflicts"].as_array().unwrap().clone();
    assert_eq!(conflicts.len(), 1, "{seen}");
    assert_eq!(conflicts[0]["with"], c1);
    assert_eq!(lab.count("conflict_found", None), 2);

    drop(held);
    // Nothing was left owing: the next look finds the same.
    let st = lab.ok(&w1, &["status"]);
    assert_eq!(
        st["status"]["conflicts"].as_array().unwrap().len(),
        1,
        "{st}"
    );
    assert_eq!(lab.count("conflict_found", None), 2);
}

// 发布记下了、这个目录没来得及记住就断了，之后别人又接着发了一版：作者再发布时，
// 不把别人那一版当成自己的，也不拿自己的旧内容盖在它上面。
#[test]
fn a_helpers_version_is_not_taken_for_ones_own() {
    let lab = Lab::new("recall");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    let died = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_FAILPOINT", "after_version")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let change = lab.change(&w);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["versions"], 1, "{shown}");
    let v1 = shown["version"]["commit"].as_str().unwrap().to_string();
    let base = lab.main();
    let helped = helper_version(&lab, &change, &v1, &base, "g.txt", "helped\n");
    let accepted =
        lab.request(json!({"op": "publish", "change": change, "commit": helped, "previous": v1}));
    assert_eq!(accepted.code, 0, "{}", accepted.out);

    // The author's files are what the first version says: nothing new to record.
    let again = lab.ok(&w, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["versions"], 2, "{shown}");
    assert_eq!(shown["version"]["commit"], helped.as_str());

    // An edit made without the helper's version is refused, as it always was.
    lab.set_line(&w, "f.txt", 9, "nine");
    let refused = lab.run(&w, &["publish"], &[], None);
    assert_eq!(refused.json["error"], "stale", "{}", refused.out);
    assert_eq!(lab.ok(&lab.repo(), &["show", &change])["versions"], 2);

    // sync takes the helper's version into the files, then records the edit on top.
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.read(&w, "g.txt"), "helped\n");
    assert_eq!(lab.line(&w, "f.txt", 2), "one");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine");
    assert_eq!(r["status"]["versions"], 3, "{r}");
}

// 后来的一版记下了、目录没来得及记住就断了：再发布一次，不报“版本旧了”，也不多出一版。
#[test]
fn a_later_publish_that_died_is_noted_by_the_next() {
    let lab = Lab::new("recall-later");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "one");
    lab.ok(&w, &["publish"]);
    lab.set_line(&w, "f.txt", 2, "two");
    let died = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_FAILPOINT", "after_version")],
        None,
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    // A commit made in another second is another commit.
    std::thread::sleep(Duration::from_millis(1100));
    let again = lab.ok(&w, &["publish"]);
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["status"]["versions"], 2, "{again}");

    lab.set_line(&w, "f.txt", 2, "three");
    let next = lab.ok(&w, &["publish"]);
    assert!(next["published"].is_string(), "{next}");
    assert_eq!(next["status"]["versions"], 3, "{next}");
}

// 有人用 git 把主干的第一父线换成了另一条（原来的主干还在历史里，成了一次合并的第二父）：
// 按改写处理，落地记录只留第一父线上的那些。
#[test]
fn a_main_whose_first_parent_line_was_swapped_is_read_again() {
    let lab = Lab::new("swapped");
    let repo = lab.repo();
    let root = lab.main();
    let (_wb, change_b, _) = queued(&lab, "wb", 9, "from b");
    lab.ok(&repo, &["queue", "run"]);
    let b = lab.main();
    lab.git(&repo, &["update-ref", MAIN, &root]);
    lab.ok(&repo, &["status"]);
    let (_wa, change_a, _) = queued(&lab, "wa", 2, "from a");
    lab.ok(&repo, &["queue", "run"]);
    let a = lab.main();
    let landed_of = |change: &str| {
        lab.ok(&repo, &["show", change])["landed"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(landed_of(&change_a).len(), 1);
    assert!(landed_of(&change_b).is_empty());

    // b's line becomes the first-parent line; a's comes in as the second parent.
    lab.git(&repo, &["switch", "-q", "--detach", &b]);
    lab.git(&repo, &["merge", "-q", "--no-ff", "-m", "swap", &a]);
    let tip = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", MAIN, &tip, &a]);
    lab.git(&repo, &["switch", "-q", "main"]);
    assert_eq!(lab.main_line("f.txt", 2), "from a");
    assert_eq!(lab.main_line("f.txt", 9), "from b");

    let of_b = landed_of(&change_b);
    assert_eq!(of_b.len(), 1, "{of_b:?}");
    assert_eq!(of_b[0]["main"], b.as_str());
    assert!(
        landed_of(&change_a).is_empty(),
        "not on the first-parent line any more"
    );
    let moves: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert_eq!(moves.last().unwrap()["data"]["rewritten"], true);

    // And work goes on from there.
    let w = lab.connect("w3");
    lab.set_line(&w, "f.txt", 5, "five");
    assert_eq!(lab.ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// 候选提交做好了、还没认领，作者又请求落更新的一版：落的是新的那一版，
// 排队记录、主干上的提交和主干的内容说的是同一版。
#[test]
fn a_candidate_made_from_a_replaced_version_is_not_landed() {
    let lab = Lab::new("claim");
    let repo = lab.repo();
    let (w, change, entry) = queued(&lab, "w1", 2, "old");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("claim={}", gate.display());
    let mut stops = 0;
    let mut newer = Value::Null;
    let r = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        while !running.is_finished() && stops < 5 {
            if std::fs::remove_file(gate.join("reached")).is_ok() {
                stops += 1;
                if stops == 1 {
                    lab.set_line(&w, "f.txt", 2, "new");
                    newer = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
                }
                std::fs::write(gate.join("go"), "").unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        running.join().unwrap()
    });
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(
        newer["entry"], entry["entry"],
        "the same request, now for the newer version"
    );
    assert_ne!(newer["version"], entry["version"]);
    assert_eq!(
        stops, 2,
        "the first candidate was dropped, a second one made"
    );
    assert_eq!(lab.main_line("f.txt", 2), "new");
    assert_eq!(lab.commits_on_main(), 2);
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(done["version"], newer["version"]);
    let said = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    assert!(said.contains(newer["version"].as_str().unwrap()), "{said}");
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["version"], newer["version"]);
}

// 读主干的时候总有别人抢先记下更新的主干：改成拿着库读，照样读得对。
#[test]
fn main_read_with_the_database_held_is_read_the_same() {
    let mut lab = Lab::new("held-main");
    lab.env.push(("AIGIT_TEST_HELD".into(), "1".into()));
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.set_line(&w2, "f.txt", 9, "nine");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.commits_on_main(), 3);
    lab.settle();

    // A commit made with plain git on the branch main, then one that rewrites it.
    lab.write(&repo, "plain.txt", "plain\n");
    lab.git(&repo, &["add", "plain.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "plain"]);
    lab.ok(&repo, &["status"]);
    assert_eq!(lab.main(), lab.branch_main());
    lab.git(
        &repo,
        &[
            "commit",
            "-q",
            "--amend",
            "-m",
            "plain, said again",
            "--date=2001-01-01T00:00:00",
        ],
    );
    let st = lab.ok(&w1, &["sync"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["main"], lab.main());
    assert_eq!(lab.read(&w1, "plain.txt"), "plain\n");
    let moves: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    assert!(moves.iter().any(|e| e["data"]["rewritten"] == true));
    assert_eq!(lab.count("landed", None), 2, "each landing announced once");

    lab.set_line(&w1, "f.txt", 5, "five");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 5), "five");
}

// git 不肯动主干那个引用（这里是有人占着它的锁）：请求带着 git 的原话退回，队列不卡住，
// 不留候选。
#[test]
fn a_request_git_refuses_is_returned_in_gits_words() {
    let lab = Lab::new("git-says-no");
    let repo = lab.repo();
    let (_w1, _, first) = queued(&lab, "w1", 2, "two");
    let before = lab.main();
    let lock = lab.data().parent().unwrap().join("refs/aigit/main.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    std::fs::remove_file(&lock).unwrap();
    let e = lab.entry(first["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["reason"], "error", "{e}");
    let why = e["detail"]["message"].as_str().unwrap_or("");
    assert!(why.contains("main.lock"), "{e}");
    assert_eq!(lab.main(), before);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.git(&repo, &["for-each-ref", "refs/aigit/cand"]), "");

    // Main is gone and cannot be started: what git said comes along.
    let (_w2, _, second) = queued(&lab, "w2", 4, "four");
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    std::fs::write(&lock, "").unwrap();
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    std::fs::remove_file(&lock).unwrap();
    let e = lab.entry(second["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "rejected", "{e}");
    assert_eq!(e["detail"]["code"], "no_main", "{e}");
    let why = e["detail"]["data"]["detail"].as_str().unwrap_or("");
    assert!(why.contains("main.lock"), "{e}");

    // With the lock gone, the next one lands.
    let (_w3, _, third) = queued(&lab, "w3", 6, "six");
    assert_eq!(lab.ok(&repo, &["queue", "run"])["processed"], 1);
    let e = lab.entry(third["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "landed", "{e}");
    assert_eq!(lab.main_line("f.txt", 6), "six");
}

// pre-land hook 里运行等落地的 aigit land：它等的是正在等这个 hook 的队列，等不到。直接拒绝，不等到 hook 超时。
// 加 --no-wait 的可以：请求排在后面，这一个落完再处理。
#[test]
fn land_run_by_the_pre_land_hook_does_not_wait_for_the_queue() {
    let lab = Lab::new("hook-land");
    // Were it to wait after all, the hook is stopped after this long.
    lab.git(&lab.repo(), &["config", "aigit.hookTimeout", "20"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "other.txt", "other\n");
    let said = lab.root.join("said.txt");
    let aigit = common::AIGIT;
    let (dir, said_in) = (w2.display(), said.display());
    lab.hook(&format!(
        "cat > /dev/null\n'{aigit}' -C '{dir}' --json land > '{said_in}' 2>&1\n'{aigit}' -C '{dir}' --json land --no-wait >> '{said_in}' 2>&1\nexit 0"
    ));
    lab.set_line(&w1, "f.txt", 2, "two");
    let started = Instant::now();
    let r = lab.ok(&w1, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    assert!(started.elapsed() < Duration::from_secs(15), "nobody waited");
    lab.settle();
    let said = std::fs::read_to_string(&said).unwrap();
    assert!(said.contains("\"error\":\"nested\""), "{said}");
    assert_eq!(lab.read(&lab.repo(), "other.txt"), "other\n", "{said}");
}

#[test]
fn a_request_written_for_a_newer_way_is_refused() {
    let lab = Lab::new("protocol");
    let (_w, change, _entry) = queued(&lab, "w1", 2, "two");

    // Any answer says which way this center reads up to.
    let main = lab.request(json!({"op": "main"}));
    assert_eq!(main.code, 0, "{}", main.out);
    assert_eq!(main.json["protocol"], 1);
    let said = lab.request(json!({"op": "main", "protocol": 1}));
    assert_eq!(said.code, 0, "{}", said.out);

    // Written for a way this center does not know: refused, nothing done.
    let newer = lab.request(json!({"op": "close", "change": change, "protocol": 2}));
    assert_eq!(newer.code, 1, "{}", newer.out);
    assert_eq!(newer.json["error"], "protocol");
    assert_eq!(newer.json["data"]["protocol"], 2);
    assert_eq!(newer.json["data"]["newest"], 1);
    let status = lab.request(json!({"op": "status", "change": change}));
    assert_eq!(status.json["change"]["state"], "open", "{}", status.out);

    let zero = lab.request(json!({"op": "main", "protocol": 0}));
    assert_eq!(zero.json["error"], "protocol", "{}", zero.out);
    let text = lab.request(json!({"op": "main", "protocol": "1"}));
    assert_eq!(text.json["error"], "usage", "{}", text.out);
}

#[test]
fn saying_the_first_way_is_the_same_request_as_not_saying() {
    let lab = Lab::new("protocol-id");
    let (_w, change, entry) = queued(&lab, "w1", 2, "two");
    let version = entry["version"].as_str().unwrap();
    let first = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "m", "request_id": "same"
    }));
    assert_eq!(first.code, 0, "{}", first.out);
    let again = lab.request(json!({
        "op": "enqueue", "change": change, "version": version,
        "message": "m", "request_id": "same", "protocol": 1
    }));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json, first.json);
}

// 请求先核对格式再做事：版本不认、JSON 坏了、protocol 大到装不下、request_id 不是字符串，都什么也
// 不做；回答（包括出错的）顶层都说这个中心认到第几版。
#[test]
fn a_refused_request_does_nothing_first() {
    let lab = Lab::new("protocol-first");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w.to_str().unwrap()],
    );

    let newer = lab.request(json!({"op": "main", "protocol": 2}));
    assert_eq!(newer.json["error"], "protocol", "{}", newer.out);
    assert_eq!(newer.json["protocol"], 1, "{}", newer.out);
    let broken = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some("{not json"),
    );
    assert_ne!(broken.code, 0);
    assert_eq!(broken.json["protocol"], 1, "{}", broken.out);
    let huge = lab.request(json!({"op": "main", "protocol": u64::MAX}));
    assert_eq!(huge.json["error"], "protocol", "{}", huge.out);
    let id = lab.request(json!({"op": "main", "request_id": 7}));
    assert_eq!(id.json["error"], "usage", "{}", id.out);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let state: String = db
        .query_row("SELECT state FROM changes WHERE id=?1", [&change], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        state, "open",
        "none of them got as far as ending the change"
    );
}

// 合并看被合进去那一边提交的 .gitattributes，不看命令是在哪个目录里跑的：同样的三棵树，结果一样。
#[test]
fn a_merge_does_not_depend_on_where_the_command_runs() {
    let lab = Lab::new("attr-cwd");
    let repo = lab.repo();
    let exclude = repo.join(".git").join("info").join("exclude");
    std::fs::write(exclude, ".gitattributes\n").unwrap();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    lab.write(&w2, ".gitattributes", "f.txt merge=union\n");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.ok(&w2, &["publish"]);
    let c1 = lab.change(&w1);
    let r = lab.request(json!({"op": "status", "change": c1}));
    let found = r.json["conflicts"].as_array().map_or(0, Vec::len);
    assert_eq!(found, 1, "{}", r.out);
}

// 读主干读到一半时别人记下了更新的主干：先读到的旧位置不能盖掉已经记好的，不制造一次并未发生的改写。
#[test]
fn an_old_look_at_main_does_not_undo_what_was_recorded_since() {
    let lab = Lab::new("old-look");
    lab.no_follow();
    let repo = lab.repo();
    let (_w, change, _entry) = queued(&lab, "w1", 2, "two");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("main_read={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                Some(r#"{"op":"main"}"#),
            )
        });
        lab.wait_until("the request to have begun to look", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        lab.quiet(&repo, &["queue", "run"]);
        while !looking.is_finished() {
            let _ = std::fs::write(gate.join("go"), "");
            std::thread::sleep(Duration::from_millis(20));
        }
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.count("landed", Some(&change)), 1);
    let rewrites = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced" && e["data"]["rewritten"] == true)
        .count();
    assert_eq!(rewrites, 0);
}

// land --no-wait 已经排上了，回答没人读（输出管道已经关了）：照样启动处理程序把它落下去。
#[test]
fn landing_without_waiting_goes_on_when_nobody_reads_the_answer() {
    let lab = Lab::new("closed-stdout");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let mut child = std::process::Command::new(common::AIGIT)
        .current_dir(&w)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--json", "land", "--no-wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(101), "{said}");
    lab.wait_until("the landing", || lab.main_line("f.txt", 2) == "two");
}
