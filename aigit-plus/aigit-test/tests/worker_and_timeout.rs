//! End-to-end tests for async `on-event`, background worker batching,
//! command timeout + child process-tree kill, dead-worker lock takeover,
//! and corrupt state DB recovery.

#[cfg(target_os = "linux")]
use crate::common;
use crate::common::Lab;
use aigit_test::platform;
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn on_event_returns_immediately_and_runs_worker_in_background() {
    let lab = Lab::new("on-event-fast");
    let gate = lab.root.join("release");
    let started = lab.root.join("started");
    // Slow test script waits until `gate` appears (with safety cap so it never hangs forever).
    let script = format!(
        "touch '{s}'; n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done",
        s = started.display(),
        g = gate.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);

    let event_json = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"abc\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, elapsed) = lab.call_on_event(&event_json);
    assert_eq!(out.code, 0, "on-event failed: {} {}", out.out, out.err);
    assert!(
        elapsed < Duration::from_secs(10),
        "on-event must return immediately, took {elapsed:?}"
    );

    // Background worker starts and marks `running` in status.
    lab.wait_until("worker to start test command", || started.exists());
    let running_st = lab.test_status();
    assert!(running_st["running"].is_object(), "{running_st}");

    // Release test command -> worker finishes and clears `running`.
    fs::write(&gate, "go").unwrap();
    lab.wait_tested(&lab.main());
    let done_st = lab.test_status();
    assert_eq!(done_st["last_passed"], lab.main());
    assert!(done_st["running"].is_null());
}

// Hold both locks at the status probe boundary, then release only after the
// real command is queued on the short guard. This fixes the lock ordering without
// relying on sleeps or scheduler timing.
#[cfg(target_os = "linux")]
#[test]
fn paused_worker_probe_does_not_consume_the_last_wakeup() {
    use aigit_plugin_kit::fsutil::lock_exclusive;
    use aigit_test_kit::{wait_child_output, write_stdin};
    use std::os::unix::fs::MetadataExt;
    use std::process::Stdio;

    for cmd in ["on-event", "_worker", "status"] {
        let lab = Lab::new("paused-probe");
        lab.config("aigit-test.cmd", "true");
        let dir = lab.test_state_dir();
        let start = lock_exclusive(&dir.join("worker.start.lock")).unwrap();
        let probe = lock_exclusive(&dir.join("worker.lock")).unwrap();
        if cmd == "status" {
            // Even recovery must wait for the probe and recheck the empty DB.
            fs::write(dir.join("state.db"), []).unwrap();
        }
        let mut child = lab
            .command(common::test_bin(), &lab.repo())
            .env("AIGIT_EXE", common::aigit_bin())
            .arg(cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        if cmd == "on-event" {
            write_stdin(child.stdin.take().unwrap(), b"{\"kind\":\"landed\"}\n");
        }
        // 等锁的可能是由 aigit-run 启动的那一个，按锁文件认。
        let locks = ["worker.start.lock", "worker.lock"]
            .map(|name| format!(":{}", dir.join(name).metadata().unwrap().ino()));
        lab.wait_until("command to wait for the paused probe", || {
            assert!(child.try_wait().unwrap().is_none(), "{cmd} exited early");
            fs::read_to_string("/proc/locks")
                .unwrap()
                .lines()
                .any(|line| {
                    let file = line.split_whitespace().nth(6).unwrap_or_default();
                    line.contains("-> FLOCK") && locks.iter().any(|lock| file.ends_with(lock))
                })
        });
        drop(probe);
        drop(start);
        let out = wait_child_output(cmd, child, common::WAIT_LIMIT);
        assert!(out.status.success(), "{cmd}: {out:?}");
        if cmd == "status" {
            assert!(dir.join("state.db").metadata().unwrap().len() > 0);
        } else {
            lab.wait_tested(&lab.main());
        }
    }
}

#[test]
fn batching_landings_arriving_while_testing() {
    let lab = Lab::new("batching");
    let gate = lab.root.join("gate");
    let started = lab.root.join("started");
    let tested_log = lab.root.join("tested.log");
    let script = format!(
        "echo \"$AIGIT_TEST_COMMIT\" >> '{t}'; \
         if [ ! -f '{s}' ]; then \
           touch '{s}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi",
        t = tested_log.display(),
        s = started.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    // Landing 1 triggers on-event -> background worker begins testing c1 and blocks on gate.
    let c1 = lab.land_file(&w1, "a/file.txt", "v1\n");
    lab.wait_until("worker starts testing c1", || started.exists());

    // While c1 is being tested, land c2 and c3!
    let c2 = lab.land_file(&w2, "b/file.txt", "v2\n");
    let c3 = lab.land_file(&w3, "other.txt", "v3\n");

    // Status shows c1 running and [c2, c3] untested.
    let mid_st = lab.test_status();
    assert_eq!(mid_st["running"]["commit"], c1, "{mid_st}");
    assert_eq!(mid_st["untested"]["count"], 2, "{mid_st}");

    // Unblock worker -> finishes c1, then batches c2+c3 and tests c3 directly!
    fs::write(&gate, "go").unwrap();
    lab.wait_tested(&c3);

    let tested = fs::read_to_string(&tested_log).unwrap();
    let commits: Vec<&str> = tested.lines().collect();
    assert_eq!(
        commits,
        vec![c1.as_str(), c3.as_str()],
        "c2 should be batched with c3 (not tested separately); c2={c2}"
    );
}

#[test]
fn timeout_marks_failure_and_kills_child_process_tree() {
    let lab = Lab::new("timeout-kill");
    let pid_file = lab.root.join("child.pid");
    // Spawn a background grandchild `sleep 60`, record its PID, and wait forever.
    let script = format!(
        "echo 'about to hang'; sleep 60 & echo $! > '{}'; wait",
        pid_file.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    lab.git(&lab.repo(), &["config", "aigit-test.timeout", "2"]);

    let start = Instant::now();
    let r = lab.test_run(false);
    let elapsed = start.elapsed();

    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(r["units"][0]["timed_out"], true, "{r}");
    assert!(
        elapsed < Duration::from_secs(15),
        "timed-out test took too long: {elapsed:?}"
    );

    let st = lab.test_status();
    assert_eq!(st["failures"][0]["timed_out"], true, "{st}");
    assert!(
        st["failures"][0]["output_tail"]
            .as_str()
            .unwrap_or("")
            .contains("超时"),
        "{st}"
    );

    // Verify grandchild `sleep 60` process was killed as part of the process tree!
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("child.pid written")
        .trim()
        .parse()
        .expect("numeric pid");
    lab.wait_until("grandchild process to exit after kill_tree", || {
        !platform::is_process_alive(pid)
    });
}

#[test]
fn dead_worker_lock_is_detected_and_taken_over() {
    let lab = Lab::new("dead-worker");
    let started = lab.root.join("started");
    let child_pid_file = lab.root.join("sleep.pid");
    // First run stalls so we can kill the worker mid-run.
    let script = format!(
        "if [ ! -f '{s}' ]; then sleep 60 & echo $! > '{p}'; touch '{s}'; wait; fi",
        s = started.display(),
        p = child_pid_file.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);

    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, _) = lab.call_on_event(&ev);
    assert_eq!(out.code, 0);

    lab.wait_until("worker starts and writes running pid", || {
        started.exists()
            && lab.test_status()["running"]["pid"]
                .as_u64()
                .is_some_and(|p| p > 0)
    });

    let worker_pid = lab.test_status()["running"]["pid"].as_u64().unwrap() as u32;
    assert!(platform::is_process_alive(worker_pid));

    // Kill the background worker abruptly (and clean up its sleep grandchild).
    platform::kill_pid(worker_pid);
    if let Ok(text) = fs::read_to_string(&child_pid_file)
        && let Ok(cpid) = text.trim().parse::<u32>()
    {
        platform::kill_pid(cpid);
    }

    // Lock is released by OS on death: status immediately recognizes worker is gone!
    lab.wait_until("status detects dead worker", || {
        lab.test_status()["running"].is_null()
    });

    // A new `on-event` immediately takes over the lock and finishes testing!
    let (out2, _) = lab.call_on_event(&ev);
    assert_eq!(out2.code, 0);
    lab.wait_tested(&lab.main());
    assert_eq!(lab.test_status()["last_passed"], lab.main());
}

#[test]
fn refresh_recovers_the_last_landing_without_another_event() {
    let lab = Lab::new("resume");
    lab.config("aigit-test.cmd", "true");
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    let out = lab.test_cmd(&["_tick"]);
    assert_eq!(out.code, 0, "{out:?}");
    lab.wait_tested(&lab.main());
    assert_eq!(lab.test_status()["last_passed"], lab.main());
    let out = lab.test_cmd(&["_tick"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(lab.test_status()["running"], serde_json::Value::Null);
}

#[test]
fn a_timed_out_round_is_retried_on_refresh_without_a_new_commit() {
    let lab = Lab::new("retry-timeout");
    let marker = lab.root.join("ran");
    lab.config("aigit-test.timeout", "1");
    lab.config(
        "aigit-test.cmd",
        &format!(
            "if [ ! -f '{0}' ]; then touch '{0}'; sleep 10; fi",
            marker.display()
        ),
    );
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    let timed_out = lab.test_cmd(&["run", "--json"]);
    assert_eq!(
        timed_out.json["units"][0]["timed_out"], true,
        "{timed_out:?}"
    );
    assert_eq!(lab.test_cmd(&["_tick"]).code, 0);
    lab.wait_until("timeout retried", || {
        lab.test_status()["last_passed"] == lab.main()
    });
}

#[test]
fn corrupted_state_db_recovers_and_recomputes() {
    let lab = Lab::new("corrupt-db");
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "exit 0"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Corrupt state.db on disk to simulate severe disk/power corruption.
    let db_path = lab.test_state_dir().join("state.db");
    fs::write(&db_path, b"not a valid sqlite database at all!!!").unwrap();

    // `status` detects corruption, quarantines it, and recovers cleanly.
    let st = lab.test_status();
    assert_eq!(st["ok"], true, "{st}");
    assert!(st["last_tested"].is_null(), "{st}");
    assert!(lab.test_state_dir().join("state.db.bad").is_file());

    // Subsequent `run` re-tests cleanly and passes.
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(lab.test_status()["last_passed"], lab.main());
}

#[test]
fn mismatched_state_db_format_errors_without_overwriting() {
    let lab = Lab::new("format-db");
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "exit 0"]);
    let state_dir = lab.test_state_dir();
    fs::create_dir_all(&state_dir).unwrap();
    let db_path = state_dir.join("state.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta(key, value) VALUES('last_tested', 'old-sha');",
    )
    .unwrap();
    drop(conn);
    let before = fs::read(&db_path).unwrap();

    for cmd in [
        &["test", "status", "--json"][..],
        &["test", "run", "--json"][..],
    ] {
        let r = lab.aigit_raw(&lab.repo(), cmd, &[], None);
        assert_ne!(r.code, 0, "{cmd:?}: {} {}", r.out, r.err);
        assert_eq!(r.json["ok"], false, "{cmd:?}: {}", r.out);
        assert_eq!(r.json["error"], "format", "{cmd:?}: {}", r.out);
        let msg = r.json["message"].as_str().unwrap_or("");
        assert!(msg.contains(&db_path.display().to_string()), "{msg}");
        assert!(msg.contains("setup --repair"), "{msg}");
        if cmd[1] == "status" {
            assert_eq!(r.json["alarms"][0]["repair"], "install");
        }
    }
    assert!(!state_dir.join("state.db.bad").exists());
    assert_eq!(fs::read(&db_path).unwrap(), before);

    let repair = || {
        lab.aigit_raw(
            &lab.repo(),
            &["test", "install", "--repair", "--json"],
            &[],
            None,
        )
    };
    let lock = aigit_test::state::WorkerLock::acquire_blocking(&state_dir).unwrap();
    let busy = repair();
    assert_eq!(busy.json["error"], "busy", "{}", busy.out);
    assert_eq!(fs::read(&db_path).unwrap(), before);
    drop(lock);
    let fixed = repair();
    assert_eq!(fixed.code, 0, "{}", fixed.out);
    let original = std::path::Path::new(fixed.json["preserved"][0].as_str().unwrap());
    assert_eq!(fs::read(original.join("state.db")).unwrap(), before);
    assert_eq!(repair().json["preserved"], serde_json::json!([]));
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(lab.test_status()["last_passed"], lab.main());
}

#[test]
fn receiver_repair_restores_both_databases_before_switching_sources() {
    let lab = Lab::new("receiver-repair");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.cmd", "exit 0"]);
    let runner = "a".repeat(32);
    lab.git(&repo, &["config", "aigit-test.runner", &runner]);
    let state = lab.test_state_dir();
    for dir in [&state, &state.join("received")] {
        fs::create_dir_all(dir).unwrap();
        rusqlite::Connection::open(dir.join("state.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                            INSERT INTO meta VALUES ('format', '3');",
            )
            .unwrap();
    }
    let repair = || lab.test_cmd(&["install", "--repair", "--json"]);
    let result = repair();
    assert_eq!(result.code, 0, "{}", result.out);
    let saved = result.json["preserved"].as_array().unwrap();
    assert_eq!(saved.len(), 2);
    for path in saved {
        let db = std::path::Path::new(path.as_str().unwrap()).join("state.db");
        let old: String = rusqlite::Connection::open(db)
            .unwrap()
            .query_row("SELECT value FROM meta WHERE key='format'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(old, "3");
    }
    let again = repair();
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(again.json["preserved"], serde_json::json!([]));
    let request = serde_json::json!({
        "op":"receive", "protocol":1, "name":"test",
        "main":lab.git(&repo, &["rev-parse", "HEAD"]), "sources":{}
    });
    let received = lab.aigit_raw(
        &repo,
        &["test", "multi-facts", "--json"],
        &[],
        Some(&request.to_string()),
    );
    assert_eq!(received.json["ok"], true, "{}", received.out);
}

#[test]
fn test_command_does_not_inherit_aigit_dir_or_aigit_exe() {
    let lab = Lab::new("strip-aigit-env");
    let script = "if [ -n \"${AIGIT_DIR+x}\" ] || [ -n \"${AIGIT_EXE+x}\" ]; then \
                  echo \"leaked AIGIT_DIR=${AIGIT_DIR:-} AIGIT_EXE=${AIGIT_EXE:-}\" >&2; exit 1; \
                  fi";
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", script]);

    // Trigger via `on-event` -> `_worker` explicitly sets `AIGIT_DIR` and `AIGIT_EXE`.
    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, _) = lab.call_on_event(&ev);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    lab.wait_tested(&lab.main());
    let st = lab.test_status();
    assert_eq!(
        st["last_passed"],
        lab.main(),
        "worker leaked AIGIT_DIR or AIGIT_EXE into test command: {st}"
    );
}

#[test]
fn foreground_run_wakes_worker_for_landing_arriving_while_locked() {
    let lab = Lab::new("fg-wakeup");
    let gate = lab.root.join("gate");
    let started = lab.root.join("started");
    let c1 = lab.main();
    let script = format!(
        "if [ ! -f '{s}' ]; then \
           touch '{s}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi",
        s = started.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);
    assert_eq!(lab.test_cmd(&["install"]).code, 0);

    let w1 = lab.connect("w1");
    let c2 = std::thread::scope(|s| {
        let fg = s.spawn(|| lab.test_run(false));
        lab.wait_until("foreground run starts testing c1", || started.exists());

        // Land c2 while `run_foreground` holds `worker.lock`, and flush on-event
        // so its wakeup runs and skips spawning `_worker` while the lock is busy.
        let c2 = lab.land_file(&w1, "a/file.txt", "v2\n");
        lab.drain_plugins();

        fs::write(&gate, "go").unwrap();
        let report = fg.join().expect("foreground run thread");
        assert_eq!(report["commit"], c1, "{report}");
        assert_eq!(report["passed"], true, "{report}");
        c2
    });

    // After releasing `worker.lock`, `run_foreground` must spawn `_worker` for c2.
    lab.wait_tested(&c2);
    let st = lab.test_status();
    assert_eq!(
        st["last_tested"], c2,
        "landing c2 arrived during run_foreground and was never tested: {st}"
    );
    assert_eq!(st["last_passed"], c2, "{st}");
    assert_eq!(st["untested"]["count"], 0, "{st}");
}

#[test]
fn timeout_under_readfs_unmounts_cleanly_via_sigterm_grace() {
    let lab = Lab::new("timeout-readfs-grace");
    if !lab.install_readfs() {
        return;
    }
    let test_dir = lab.root.join("readfs-grace-dir");
    let pid_file = lab.root.join("grandchild.pid");
    let mount_file = lab.root.join("mountpoint");
    let script = format!(
        "cat a/file.txt > /dev/null; printf '%s' \"$AIGIT_READFS_MOUNT\" > '{}'; sleep 60 & echo $! > '{}'; wait",
        mount_file.display(),
        pid_file.display()
    );
    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.dir", test_dir.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "aigit-test.readSet", "true"]);
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &script]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    lab.git(&repo, &["config", "aigit-test.timeout", "1"]);

    let run = lab.test_cmd(&["run", "--json"]);
    assert_eq!(run.code, 2, "timeout exits 2: {} {}", run.out, run.err);
    assert_eq!(run.json["units"][0]["timed_out"], true, "{}", run.out);
    assert!(
        !run.err.contains("aigit-readfs 没给出记录"),
        "SIGTERM grace should let aigit-readfs unmount and write --out cleanly:\n{}",
        run.err
    );

    let gpid: u32 = fs::read_to_string(&pid_file)
        .expect("grandchild.pid written")
        .trim()
        .parse()
        .expect("numeric pid");
    lab.wait_until("grandchild process to exit under readfs timeout", || {
        !platform::is_process_alive(gpid)
    });

    if let Ok(mountinfo) = fs::read_to_string("/proc/self/mountinfo") {
        let mountpoint = fs::read_to_string(mount_file).expect("mountpoint written");
        assert!(!mountpoint.is_empty());
        assert!(
            !mountinfo
                .lines()
                .any(|line| line.split_whitespace().nth(4) == Some(&mountpoint)),
            "stale FUSE mount left behind after timeout:\n{mountinfo}"
        );
    }
}

// Test the process boundary, including the worker launched by on-event.
// An explicit agent set *inside* a test command is checked by paths_resolve.
#[test]
fn foreground_and_worker_do_not_inherit_the_callers_session() {
    for background in [false, true] {
        let mut lab = Lab::new("test-env-isolation");
        lab.git(
            &lab.repo(),
            &[
                "config",
                "aigit-test.cmd",
                r#"
            set -eu
            test -z "${AIGIT_AGENT+x}"
            test -z "${AIGIT_AGENT_LOG+x}"
            test -z "${CLAUDE_CODE_MESSAGING_SOCKET+x}"
            test -z "${AIGIT_DIR+x}"
            test -z "${AIGIT_EXE+x}"
            test -z "${GIT_SUPER_PREFIX+x}"
            test "$AIGIT_TEST_CUSTOM" = "keep"
            test "$CARGO_BUILD_JOBS" = "3"
            test -n "$AIGIT_TEST_COMMIT"
            git rev-parse --show-toplevel
        "#,
            ],
        );
        let main = lab.main();
        lab.env.extend([
            ("AIGIT_AGENT".into(), "codex/review".into()),
            ("AIGIT_AGENT_LOG".into(), "outer-log".into()),
            ("CLAUDE_CODE_MESSAGING_SOCKET".into(), "outer-socket".into()),
            ("GIT_SUPER_PREFIX".into(), "outer/".into()),
            ("AIGIT_TEST_CUSTOM".into(), "keep".into()),
            ("CARGO_BUILD_JOBS".into(), "3".into()),
        ]);
        if background {
            let event = serde_json::json!({
                "seq":1,"time":1,"kind":"landed","change":"x","data":{"main":main}
            });
            let (out, _) = lab.call_on_event(&format!("{event}\n"));
            assert_eq!(out.code, 0, "{} {}", out.out, out.err);
            lab.wait_tested(&main);
        } else {
            lab.test_run(false);
        }
        let st = lab.test_status();
        assert_eq!(st["last_passed"], main, "background={background}: {st}");
    }
}

#[test]
fn parallel_foreground_run_reloads_config_after_lock_without_overwriting_failure() {
    let lab = Lab::new("parallel-config-reload");
    let gate = lab.root.join("gate");
    let started = lab.root.join("started");
    let slow_a = format!(
        "if [ ! -f '{s}' ]; then \
           touch '{s}'; \
           n=0; while [ ! -f '{g}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done; \
         fi",
        s = started.display(),
        g = gate.display(),
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", &slow_a]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    let main = lab.main();

    // Background worker acquires worker.lock and blocks inside slow block `a`.
    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{main}\"}}}}\n"
    );
    let (woke, _) = lab.call_on_event(&ev);
    assert_eq!(woke.code, 0, "{} {}", woke.out, woke.err);
    lab.wait_until("worker enters slow block a", || started.exists());

    // Start foreground `aigit test run` while worker holds worker.lock: it must
    // reload config after acquiring the lock rather than running stale pre-lock config.
    let fg_res = std::thread::scope(|s| {
        let fg = s.spawn(|| lab.test_cmd(&["run", "--json"]));
        // Give foreground `run` time to load initial config and block on worker.lock.
        std::thread::sleep(Duration::from_millis(250));
        // Mutate config while main stays unchanged: add failing block `b`.
        lab.git(
            &lab.repo(),
            &["config", "aigit-test.block.b.cmd", "echo bfail >&2; exit 1"],
        );
        lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);
        fs::write(&gate, "go").unwrap();
        fg.join().expect("foreground run thread")
    });

    assert_eq!(
        fg_res.code, 1,
        "must fail under new config: {} {}",
        fg_res.out, fg_res.err
    );
    assert_eq!(fg_res.json["passed"], false, "{}", fg_res.out);
    let st = lab.test_status();
    assert!(
        st["failures"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|f| f["block"] == "b"),
        "failing block b must not be pruned by stale foreground config: {st}"
    );
    let note = lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", &main]);
    assert!(
        note.trim_end().ends_with("tests: fail\n- b：失败"),
        "stale foreground worker must not overwrite tests: fail with tests: pass:\n{note}"
    );

    // Control: fixing block `b` in config on the same main turns the note back to pass.
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.cmd", "true"]);
    let fixed = lab.test_run(false);
    assert_eq!(fixed["passed"], true, "{fixed}");
    let note_after = lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", &main]);
    assert!(
        note_after.trim_end().ends_with("tests: pass (b)"),
        "{note_after}"
    );
}
